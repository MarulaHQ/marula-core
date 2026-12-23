---
description: "How ML-DSA-65 keys, detached release sidecars, and plugin statement signatures work alongside the Ed25519 trust anchor."
---

# Release and plugin signing with ML-DSA-65

> **Audience:** site maintainer and publisher — you generate a release or
> publisher key, sign a checksum list or plugin catalog, or verify one.

Marula publishes a second, post-quantum signature using ML-DSA-65 (FIPS 204)
alongside the Ed25519/SSH signature. Ed25519 stays accepted and remains the
primary signature during migration. When both are present and both trust
anchors are configured, both must verify.

## Trust anchors

| File | Algorithm | Trusts |
| --- | --- | --- |
| `release-keys/allowed_signers` | Ed25519 / OpenSSH | Release tags, `SHA256SUMS*`, `release.json`, and the update channel envelope. |
| `release-keys/mldsa65.pub` | ML-DSA-65 | Detached `<file>.mldsa` sidecars and plugin catalogs carrying an ML-DSA-65 key. |

Public key files hold one or more lines, each either
`<identity> mldsa65:<3904 hex>` or a bare `mldsa65:<3904 hex>`; a rotation
overlap keeps the old and new anchors in the same file, and verification
accepts a signature from any configured key. Comments start with `#`. Plugin
trust stores use the same `mldsa65:<hex>` spelling in the public-key field,
beside the existing bare 64-hex Ed25519 keys.

## Wire formats

- **Detached signature:** lowercase hex, optionally prefixed `mldsa65:`. A
  ML-DSA-65 signature is 3309 bytes, or 6618 hex characters.
- **Release sidecars:** `SHA256SUMS.mldsa`, `SHA256SUMS-linux-x64.mldsa`,
  `release.json.mldsa`. Each signs the exact bytes of the file it sits beside.
- **Update channel:** the envelope carries the optional `mldsa_signature` field
  with the signature over the envelope's exact `manifest` text.
- **Plugin catalog:** `artifact.signature.mldsa_signature` holds the signature
  over the same 32-byte v2 statement message the Ed25519 signature covers. An
  optional `mldsa_key_id` names the ML-DSA-65 trust entry, and when it is absent
  the host sweeps the configured ML-DSA-65 keys. The catalog signer in
  `packages/plugin-kit/bin/sign.mjs` adds the signature when `--mldsa-key` is
  passed, with `--mldsa-key-id` for an explicit name.

## Generate and custody a key

Generate the key on the maintainer's machine, never in CI:

```sh
tmp="$(mktemp -d)"
if ! marula artifact keygen \
  --out ~/.marula-release/mldsa65.secret \
  --public-out "$tmp/mldsa65.pub"; then
  rm -rf "$tmp"
  exit 1
fi
printf 'releases@getmarula.com %s\n' "$(cat "$tmp/mldsa65.pub")" \
  >> release-keys/mldsa65.pub
rm -rf "$tmp"
```

The secret file holds one line: a 32-byte seed (64 hex characters, optionally
prefixed `mldsa65-seed:`) or the expanded private key (8064 hex characters,
optionally prefixed `mldsa65-sk:`). `keygen` writes it with mode 0600 and
refuses to overwrite an existing file. Store the seed in the password manager
and in the `release` environment's `MARULA_MLDSA_SIGNING_KEY` Actions secret.
Never commit the secret, print it, paste it into an issue, or pass it as a
command-line argument.

## Sign

Sign a release file or any other exact byte sequence:

```sh
marula artifact sign \
  --key ~/.marula-release/mldsa65.secret \
  --input SHA256SUMS-linux-x64 \
  --out SHA256SUMS-linux-x64.mldsa
```

`--out` defaults to `<input>.mldsa`. Sign a plugin catalog statement from a
catalog document, or from the two digests directly:

```sh
marula artifact sign-statement --key ~/.marula-release/mldsa65.secret \
  --catalog catalog.json --out catalog.mldsa
```

Plugin publishers normally let the kit invoke the signer:

```sh
node packages/plugin-kit/bin/sign.mjs catalog.json \
  --key publisher.pem --key-id 2026-q4 \
  --mldsa-key ~/.marula-release/mldsa65.secret \
  --mldsa-helper ./target/release/marula
```

Node has no native ML-DSA binding. `--mldsa-helper` (or `MARULA_BIN`) names the
`marula` binary when it is not on `PATH`.

The publish job in `.github/workflows/release-installer.yml` signs every
`SHA256SUMS-*`, `SHA256SUMS`, and `release.json` with ML-DSA-65 when
`MARULA_MLDSA_SIGNING_KEY` is set and `release-keys/mldsa65.pub` has a key line.
When the secret is absent it records a notice and publishes the Ed25519
signatures alone. Pull-request builds never read the secret.

## Verify

Verify a release with both trust anchors configured:

```sh
marula artifact verify \
  --sums SHA256SUMS-linux-x64 \
  --signature SHA256SUMS-linux-x64.sig \
  --key release-keys/allowed_signers \
  --mldsa-key release-keys/mldsa65.pub
```

`--mldsa-key` makes the detached ML-DSA-65 signature required. It reads
`--mldsa-signature`, or `<sums>.mldsa` when the flag is omitted. Verify one
sidecar on its own with `marula artifact verify-mldsa --key <anchor> --input
<file> --signature <file>.mldsa`.

Verify an update manifest or channel check with the same key:

```sh
marula update --check --manifest release.json \
  --key release-keys/allowed_signers \
  --mldsa-key release-keys/mldsa65.pub
```

`marula update` reads `release.json.mldsa` (or `--mldsa-signature`) beside the
manifest, and from the channel envelope when `--channel` is used. The
`plugin-host` distribution verifier accepts a trust set that includes an
`mldsa65:` public key and checks `artifact.signature.mldsa_signature` over the
same statement message.

## When a key or signature is absent or malformed

| Situation | Result |
| --- | --- |
| No ML-DSA-65 anchor configured, Ed25519 signature valid | Verification passes on the Ed25519 signature. A present `.mldsa` sidecar is noted, never reported as verified. |
| ML-DSA-65 anchor configured, sidecar present and valid | Verification passes. |
| ML-DSA-65 anchor configured, sidecar missing | Refused: the verifier will not call the artifact post-quantum verified without it. |
| Sidecar malformed hex, wrong length, or wrong algorithm prefix | Refused with a typed error code. The error never repeats key or signature bytes. |
| Sidecar well formed but does not verify | Refused with a typed error code. |
| Plugin catalog carries `mldsa_signature`, no ML-DSA-65 key configured | Ed25519 verification decides. The host logs that ML-DSA-65 was not checked. |
| Plugin catalog has no `mldsa_signature`, ML-DSA-65 key configured | Refused (`distribution_mldsa_signature_missing`). |
| Malformed ML-DSA-65 public key in a trust set | Refused (`distribution_mldsa_key_invalid`). |
| Malformed or non-verifying plugin `mldsa_signature` | Refused (`distribution_mldsa_signature_invalid`). |

The shared v2 statement fixture is
`packages/plugin-kit/test/fixtures/registry-statement-v2-mldsa.json`. Both the
Rust host tests and the plugin-kit tests assert its message and signature.
