---
description: "Rotate the at-rest secret key without downtime: keep the old key for reads, migrate stored ciphertexts with one command, then remove the old key."
---

# Rotate the at-rest secret key

> **Audience:** admin — this page changes how every stored secret is encrypted
> at rest, and a mistake can make existing vault entries, integrations and
> webhook secrets unreadable.

Marula encrypts stored secrets with AES-256-GCM envelope encryption. Each
object gets a fresh 256-bit data key, wrapped under the active master key from
`MARULA_SECRET_KEY`. New writes always use the active key. During a rotation
the process also reads with keys listed in `MARULA_SECRET_KEY_PREVIOUS`, a
comma-separated list of 64-hex values.

`marula data rewrap-secrets` moves stored ciphertexts to the active key. It
rewraps an envelope's data key without touching the body, and re-seals legacy
ciphertexts and vault files into the current format. Plaintext stays inside
the process. The command prints counts and row coordinates, never secret
material.

## 1. Before you start

1. Back up PostgreSQL and the object store. Backups keep the ciphertext as it
   was. A backup taken before the rotation still needs the old master key to
   open secrets.
2. Keep the old key somewhere safe. Once you remove it from the environment
   and drop it from `MARULA_SECRET_KEY_PREVIOUS`, it is the only way to read
   an old backup.
3. Generate the new key:

   ```sh
   openssl rand -hex 32
   ```

4. Decide where the rotation command runs. It needs the deployment (migration)
   database role, not the RLS application role, plus the same `OBJECT_STORE`
   or `S3_*` settings core-api uses so it can read vault files.

## 2. Install the new read key, then switch the active key

Roll this out in two restarts. Every core-api instance and every worker must be
able to read the new key before any process writes with it.

### Stage 1: teach every process to read with the new key

Keep the old key as `MARULA_SECRET_KEY` and add the new key to
`MARULA_SECRET_KEY_PREVIOUS`, beside any earlier previous keys:

```sh
MARULA_SECRET_KEY=<old-64-hex>
MARULA_SECRET_KEY_PREVIOUS=<new-64-hex>,<older-64-hex>
```

The shipped Compose file forwards the optional variable to both services. If
your deployment writes an explicit environment list (for example a Helm
override), add `MARULA_SECRET_KEY_PREVIOUS` there for core-api and the worker.

Restart every core-api instance and every worker process, and wait until each
one is running this environment. During stage 1, writes still use the old key,
so an un-restarted worker cannot be handed a write it cannot open. Reads try
the active key, then each previous key.

### Stage 2: make the new key active

Once every process runs stage 1, swap the pair and restart every process again:

```sh
MARULA_SECRET_KEY=<new-64-hex>
MARULA_SECRET_KEY_PREVIOUS=<old-64-hex>,<older-64-hex>
```

Keep any earlier previous keys in both stages. If you are chaining rotations,
list several previous keys separated by commas; remove the new key from
`MARULA_SECRET_KEY_PREVIOUS` now that it is active.

A malformed `MARULA_SECRET_KEY_PREVIOUS` stops core-api at boot and names the
variable; the worker logs and skips a malformed entry without dropping the
active key. Confirm that existing vault entries, integrations and webhook
deliveries still work before migrating anything.

## 3. Rewrap stored ciphertexts

Run the plan first with the same environment as the services:

```sh
marula data rewrap-secrets --dry-run
```

The plan prints how many rows and vault files it scanned, how many are
unchanged, and how many it would rewrap or migrate. Check that the failure
count is zero before continuing.

Apply the migration with the changed count the plan printed:

```sh
marula data rewrap-secrets --confirm <changed-count>
```

The command is safe to rerun. It covers the known encrypted columns (vault
fields, password entries and history, TOTP seeds, OIDC client secrets, webhooks,
connector installations and connections, alert sources, BYOK and AI credentials)
and vault document files in the object store. Vault objects that change get a
new content-addressed key. The record pointer and the scan verdict pointer move
together, and the old object is removed when no record references it.

Run `--dry-run` again. When it reports zero objects to change and no failures,
continue.

## 4. Replace API keys and remove the previous key

API key hashes are keyed with HMAC under the active master key and the rewrap
command cannot migrate them. Before you remove the previous key, issue
replacement API keys and move every client off keys created under an older
key; otherwise those clients receive `401` once the old key is no longer
accepted. Signed export links expire on their own short TTL and verify under
both keys during the window.

After the plan reports nothing left to change and clients use replacement API
keys, remove `MARULA_SECRET_KEY_PREVIOUS` (or delete the old value from the
list) and restart core-api and the worker. Sign in and reveal a few vault
entries to confirm reads work with the active key alone.

## Rollback

While `MARULA_SECRET_KEY_PREVIOUS` is still configured, the rotation is
reversible:

1. Put the old key back in `MARULA_SECRET_KEY`.
2. Put the new key in `MARULA_SECRET_KEY_PREVIOUS` if anything was written or
   rewrapped under it.
3. Restart the services and run `marula data rewrap-secrets --dry-run` followed
   by `--confirm <count>` to migrate the new writes back to the old key.
4. Remove `MARULA_SECRET_KEY_PREVIOUS` once the plan is empty and API-key
   clients use keys under the restored active key.

After the previous key is removed, restored rows under that key refuse to
open. Restore the PostgreSQL and object-store backup taken before the rotation
and run with the old key.

## Failure modes

| Symptom | Cause | What to do |
|---|---|---|
| core-api refuses boot and names `MARULA_SECRET_KEY_PREVIOUS` | An entry is not 64 hex characters, has an empty comma segment, or contains non-hex characters. | Fix the list. The worker logs and skips a malformed entry instead of dropping the active key, but core-api rejects the boot. |
| Stored secrets fail to open after the change | `MARULA_SECRET_KEY_PREVIOUS` is missing or holds a different key than the one that wrapped the object. | Restore the correct previous key and restart. Every candidate still authenticates the ciphertext, so a wrong key fails closed and never falls back to unauthenticated data. |
| `rewrap-secrets` lists failures and exits non-zero | A row is tampered, uses a key not in the configured keyring, or a vault object is missing from the store. | Keep the previous key configured. The failed rows are left untouched. Fix the key or object and rerun. |
| Webhook delivery or org mail fails right after rotation | The worker did not receive the new key pair. | Give the worker the same `MARULA_SECRET_KEY` and `MARULA_SECRET_KEY_PREVIOUS` as core-api and restart it. |
| API clients start getting 401 after the previous key is removed | API key hashes are keyed with HMAC under the active master key and cannot be rewrapped without the raw key. | Reissue API keys or keep the old key configured until clients move to new keys. Signed export links are verified with the active key and any previous key, and expire on their own short TTL. |

## What the command does not migrate

- **Backups and object-store snapshots.** They keep the old ciphertext and
  still need the old key during the retention window.
- **API key hashes and other HMAC-derived values.** Existing API keys keep
  working while their old key is in `MARULA_SECRET_KEY_PREVIOUS`. After that
  they must be reissued. Signed export links expire quickly and verify under
  both keys during the window.
- **Legacy vault objects with no database row.** The command walks
  `secret_records`, not the whole bucket. Orphan bytes are the object-integrity
  pass's job and do not hold a live pointer.
