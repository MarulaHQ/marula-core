---
description: "Check, renew, rotate, roll over, back up, and restore Marula's internal transport TLS certificates on a self-hosted install."
---

# Keep the transport TLS certificates healthy

> **Audience:** site — you run a self-hosted Marula box and own its certificate authority and TLS files.

Marula's own services talk to each other over TLS with one internal root CA and
one short-lived leaf per service. The leaves last 90 days. A leaf can also fall
out of date when a release adds a name to the inventory, even though the
certificate has not expired yet. This page covers the whole operator lifecycle:
checking status, scheduled renewal, manual rotation, replacing the root with a
dual-trust window, backing up and restoring the CA, and responding to a leaked
key.

Run these commands from the unpacked release directory unless a section says
otherwise. `TLS_DIR` is the path in `marula.env`:

```sh
INSTALL=/srv/marula
TLS_DIR="$(sed -n 's/^MARULA_TLS_DIR=//p' "$INSTALL/marula.env")"
TLS_DIR="${TLS_DIR:-$INSTALL/tls}"
```

An absent or blank value uses `$INSTALL/tls`.

## Commands at a glance

| Operation | Command |
|---|---|
| Certificate status and SAN drift | `marula tls status --dir "$TLS_DIR"` (add `--json` for one object) |
| Reissue leaves only | `marula tls rotate --dir "$TLS_DIR"` |
| Reissue and apply to running services | `./marula tls rotate --dir "$TLS_DIR" --apply --env-file "$INSTALL/marula.env" --compose-file deploy/docker-compose.yml --project marula` |
| Show every apply action without writing | `./marula tls rotate --dir "$TLS_DIR" --dry-run` |
| Renew only when due or drifted | `./marula tls renew --dir "$TLS_DIR" --apply --env-file "$INSTALL/marula.env" --compose-file deploy/docker-compose.yml --project marula` |
| Stage a new root with dual trust | `marula tls ca rotate --stage --dir "$TLS_DIR"` |
| Retire the old root after the overlap | `marula tls ca rotate --commit --dir "$TLS_DIR"` |
| Back up the CA pair | `MARULA_TLS_BACKUP_PASSPHRASE=... marula tls backup --dir "$TLS_DIR" --out ca-backup.json` |
| Restore the CA pair on a new host | `MARULA_TLS_BACKUP_PASSPHRASE=... marula tls restore --dir "$TLS_DIR" --input ca-backup.json` |
| Refresh the staging copy only | `marula tls sync --dir "$TLS_DIR"` |
| Create a brand new CA | `marula tls init --dir "$TLS_DIR"` |
| Rotation drill in CI | `cargo test -p core-tls lifecycle::tests` plus `deploy/postgres/check-pg-tls.sh`, `deploy/valkey/check-valkey-tls.sh` and `deploy/garage/check-garage-tls.sh` |

## Check status, expiry and drift

```sh
marula tls status --dir "$TLS_DIR"
```

The output names the active CA's SHA-256 fingerprint and expiry, every leaf's
subject, SAN list, `not_before`, `not_after`, days remaining and whether the
leaf verifies against `ca.crt`. It reports whether `bundle.crt` carries the
public roots first and the internal CA after them. Each leaf's SANs are
compared with the names the installed release expects, and missing or extra
names are printed as drift. The command exits non-zero when a leaf is missing,
unreadable or expired, when the CA is missing or does not match its key, when a
leaf fails verification or SAN comparison, or when the bundle is wrong. A leaf
inside the 30-day renewal window is a warning, not a failure.

`marula tls status --json` prints the same object for a script. Key material is
never printed.

The doctor and update plan read the same result. `marula doctor` has a
`transport TLS` row that warns inside the renewal window or when no renewal
schedule exists, and fails when a leaf is missing, expired, unverified or
drifted, naming the fix command. `marula update` prints a warning or failure
note in its plan and reissues the leaves itself when they are due, missing or
drifted.

## Renewal

`marula tls renew` checks every leaf in the inventory. It does nothing when each
leaf exists, verifies under the active CA, matches the inventory, and has more
than the renewal window's days left. Otherwise it issues new leaves from the
existing root and swaps them in as a complete generation. It never replaces the
root. An expired root is refused with a pointer to the CA rollover.

The default window is 30 days. Change it with `--within DAYS`:

```sh
marula tls renew --dir "$TLS_DIR" --within 14
```

`--apply` copies the new leaves into the service volumes, reloads or restarts
the services, and verifies the served certificate fingerprint. Without
`--apply`, only the host files change and running services keep the old leaves
until they load the copies.

### Scheduled renewal

The installer writes a daily runner on an install that turns transport TLS on:

| File under `$INSTALL` | Purpose |
|---|---|
| `marula-tls-renew.sh` | Runs `marula tls renew --within 30 --apply` and appends output to `tls-renew.log` |
| `marula-tls-renew-<key>.service`, `marula-tls-renew-<key>.timer` | User systemd unit and timer, daily at 03:17, `Persistent=true`; `<key>` is derived from the absolute install directory so two installs under one user do not collide |
| `marula-tls-renew.cron` | Equivalent cron line for a host without a user systemd timer |
| `$TLS_DIR/schedule.json` | The schedule and command the doctor and status read |
| `$TLS_DIR/renewal.json` | The last run's timestamp, result and summary |

On Linux, the installer links and enables the user timer only when the user
systemd manager answers and lingering is already enabled for that user
(`loginctl enable-linger <user>`). Otherwise it installs the cron line when
`crontab` is available, removing only this install's own line. If neither is
available, it writes the files and marks the schedule as manual. Install
`marula-tls-renew.cron` with `crontab` yourself. The doctor shows the schedule
and the last result, and warns when the schedule is missing.

If a renewal did not happen, check the last result and the runner log:

```sh
marula tls status --dir "$TLS_DIR"
tail -n 50 "$INSTALL/tls-renew.log"
```

Then run the renewal by hand:

```sh
./marula tls renew --dir "$TLS_DIR" --apply \
  --env-file "$INSTALL/marula.env" \
  --compose-file deploy/docker-compose.yml --project marula
```

`marula update` runs the same reissue when a leaf is inside the window, missing
or drifted, including a release that adds a SAN. The plan names the reissue, and
the rotation goes through the apply contract below.

A staged CA rollover commits automatically on a renewal run once its overlap has
elapsed and the services have been applied since staging (so they already load
the new root). Until then a renewal applies the staged generation and leaves the
manual commit available.

## Rotate and apply

A plain `marula tls rotate --dir "$TLS_DIR"` writes a new leaf set from the
existing root. The leaves are built in a staging directory, then published as a
generation and swapped in through the `current` symlink. Every leaf certificate
and key is therefore changed as one step. A new certificate is never left
beside an old key. The previous generation stays in `generations/` so a failed
apply can restore it.

Add `--apply` to copy and load the leaves on the running stack:

```sh
./marula tls rotate --dir "$TLS_DIR" --apply \
  --env-file "$INSTALL/marula.env" \
  --compose-file deploy/docker-compose.yml --project marula
```

One command performs the contract below and proves each running service serves
the new leaf. It also includes the install's generated `marula.images.yml` and
`marula.restart.yml` overrides when they sit beside the env file:

| Service | Copy | Load | Proof |
|---|---|---|---|
| Postgres | `postgres-tls` one-shot | `select pg_reload_conf()` | Served certificate fingerprint on `postgres:5432` |
| PgBouncer | `postgres-tls` one-shot | Restart `pgbouncer` | Served certificate fingerprint on `pgbouncer:6432` |
| Valkey (`redis`) | `valkey-tls` one-shot | Restart `redis` | Served certificate fingerprint on `redis:6380` |
| Garage (`s3-tls` terminator) | `garage-tls` one-shot | Restart `s3-tls` | Served certificate fingerprint on `garage:3900` |
| HTTP seams (`http-proxy`) | `http-tls` one-shot | Restart `http-proxy` (once for all four leaves) | Served certificate fingerprints on `core-api-tls:8443`, `worker-tls:8443`, `ollama-tls:8443` and `otel-collector-tls:8443` |

When Valkey TLS is on, the worker is restarted after the copies so its Valkey
client rebuilds trust from the current CA in the shared volume. When S3 or HTTP
TLS is on, core-api and the worker are restarted too, because both hold
object-store, HTTP or OTLP clients built from the CA bytes they read at start.
The shared HTTP proxy restarts once and each of its four served leaves is
verified separately.

SMTP is a client link rather than a server in this stack, so its slot in the
apply contract remains pending and the command does not claim to reload it.
The client reads `SMTP_TLS_CA` on each send, and with
`MARULA_REQUIRE_TRANSPORT_TLS=1` `SMTP_TLS_MODE=none` is refused at boot and at
send time.
`--dry-run` names every service and action before anything is written:

```sh
./marula tls rotate --dir "$TLS_DIR" --dry-run
```

If a copy one-shot, a reload/restart, or the served-certificate check fails,
the command attempts to restore the generation the services last accepted,
re-copies it through the one-shots, reloads and re-verifies the services it
touched, and exits non-zero with the service that failed. If the rollback or
its proof also fails, the error names that failure rather than claiming the
previous generation was restored. A interrupted apply is reconciled by the
next `marula tls renew --apply`, which applies a host generation that services
never accepted even when no leaf is due.

## Root CA rollover with a dual-trust window

Replace the root in two steps instead of replacing every file at once.

1. Mint a new root and issue the leaves from it while both roots stay trusted:

   ```sh
   marula tls ca rotate --stage --dir "$TLS_DIR"
   ```

   `--overlap-days` sets the window (default 7 days). During the window
   `ca.crt` and `bundle.crt` carry the new root and the old root, so leaves
   issued from either root verify. The new root is listed first, and `ca.key`
   is the new root's key. `ca.previous.crt` and `ca.rollover.json` record the
   staged state. The pre-stage generation is kept for rollback until commit.

   Give outside clients that verify against `ca.crt` or `bundle.crt` the staged
   `ca.crt` before you apply the new leaves. That file now carries both roots,
   so those clients keep verifying old leaves and accept the new-root leaves
   during the overlap. Then apply the new leaves and roots to the running
   services:

   ```sh
   ./marula tls rotate --dir "$TLS_DIR" --apply \
     --env-file "$INSTALL/marula.env" \
     --compose-file deploy/docker-compose.yml --project marula
   ```

2. After every service loads the new leaves and a renewal run passes the
   overlap date, the old root is retired automatically. Commit immediately when
   you need the cutover sooner:

   ```sh
   marula tls ca rotate --commit --dir "$TLS_DIR"
   # before the overlap date, when the new leaves are already loaded everywhere:
   marula tls ca rotate --commit --force --dir "$TLS_DIR"
   ```

   Commit refuses if any inventory leaf does not verify under the new root or
   its SANs do not match. On success `ca.crt` and `bundle.crt` carry the new
   root alone, the dual-trust generation is kept for rollback, and
   `ca.rollover.json` records the committed state. Commit prunes the pre-stage
   generation, including the retired root's private key.

   Commit changes the host files. Run the apply command again so the service
   volumes replace their dual-trust `ca.crt` with the new-root-only file and
   reload. A scheduled renewal that commits a due rollover runs that apply step
   for you.

Confirm both states with `marula tls status`. During the window the rollover
line says `staged` with the old and new fingerprints and the commit date. After
commit it says `committed`. After commit, a host that still uses the dual-trust
`ca.crt` or an older copy stops trusting the retired root once its copy is
replaced, so update outside clients to the new-root-only `ca.crt` at cutover.

`marula tls init --force` refuses to replace a live root unless you also pass
`--replace-root`. Prefer the staged rollover. `--replace-root` is the deliberate
all-at-once replacement.

## Back up and restore the CA

The CA key exists only at `$TLS_DIR/ca.key` on the install host, mode `0600`.
Save it with a passphrase. The backup is an argon2id + AES-256-GCM envelope,
written mode `0600`, and contains the active `ca.crt` and `ca.key`:

```sh
export MARULA_TLS_BACKUP_PASSPHRASE='a long passphrase you keep elsewhere'
./marula tls backup --dir "$TLS_DIR" --out /secure-offline/ca-backup.json
unset MARULA_TLS_BACKUP_PASSPHRASE
```

Use `--passphrase-file <file>` instead of the environment variable when you do
not want the passphrase in a process environment. Keep the backup offline and
do not copy it into a service volume.

On a replacement host, restore the pair before leaves are issued:

```sh
MARULA_TLS_BACKUP_PASSPHRASE='a long passphrase you keep elsewhere' \
  ./marula tls restore --dir "$TLS_DIR" --input /secure-offline/ca-backup.json
./marula tls rotate --dir "$TLS_DIR" --apply \
  --env-file "$INSTALL/marula.env" \
  --compose-file deploy/docker-compose.yml --project marula
```

Restore refuses a certificate and key that do not match each other, refuses a
wrong passphrase or damaged backup, and refuses to overwrite a CA that already
exists in the target directory. It never prints the key. The restore step
writes the CA pair and bundle. The follow-up rotation issues the service leaves
and applies them.

## What is stored where

| Path | Contents | Who can read it |
|---|---|---|
| `$TLS_DIR/ca.crt` | Active root certificate, plus the previous root during a staged rollover | Public certificate material |
| `$TLS_DIR/ca.key` | Active root private key, mode `0600` | Host operator only. Never mounted into a container |
| `$TLS_DIR/bundle.crt` | Mozilla public roots followed by the internal root CA(s) | Public certificate material |
| `$TLS_DIR/<service>.crt`, `.key` | Service leaf pairs. Keys mode `0600` | Host operator and the one-shot that copies each leaf |
| `$TLS_DIR/current` | Symlink to the active `generations/<id>` directory | Host and containers through the mounts below |
| `$TLS_DIR/generations/` | Active and previous complete generations | Host operator |
| `$TLS_DIR/staging/` | Copies of `ca.crt`, `bundle.crt` and the leaf pairs, never `ca.key` | The `postgres-tls`, `valkey-tls`, `garage-tls` and `http-tls` one-shots, read-only at `/src` |
| `postgres-tls` volume | Postgres leaf, CA, bundle and `pg_hba.conf`, plus the PgBouncer leaf in `poolertls` | Postgres uid 70, applications and backup read the CA and bundle. `poolertls` only PgBouncer uid 65532 |
| `redistls` volume | Valkey leaf, CA and generated config, swapped by generation; the config is TLS-only (`port 0`) when `MARULA_REDIS_SSL=on` and empty when off, leaving plaintext 6379 | Valkey uid 65532 only |
| `poolertls` volume | PgBouncer leaf and CA | PgBouncer uid 65532 only |
| `garagetls` volume | Garage leaf and the generated Caddyfile, swapped by generation | The `s3-tls` terminator uid 65532 only |
| `httptls` volume | `core-api`, `worker`, `ollama` and `otel-collector` leaves, swapped by generation | The `http-proxy` terminator uid 65532 only |

The copy one-shots mount only `$TLS_DIR/staging`, never `$TLS_DIR` itself, so
`ca.key` is not reachable from a container that copies leaves. Inside each
service volume the fixed file names are symlinks through `current`, and the
one-shots swap that symlink after writing a complete generation, so a service
restart never reads a new certificate beside an old key.

Safe to copy off the host: `ca.crt`, `bundle.crt`, every leaf certificate, and
the encrypted backup file. Never copy a private key unencrypted, and never
mount `$TLS_DIR` into a container that does not need the CA key.

## Compromise runbook

A leaked leaf key is replaced by a normal rotation:

```sh
./marula tls rotate --dir "$TLS_DIR" --apply \
  --env-file "$INSTALL/marula.env" \
  --compose-file deploy/docker-compose.yml --project marula
```

A leaked or expiring root key is replaced through the staged path, not by
deleting the directory:

1. Stage a new root immediately: `marula tls ca rotate --stage --dir "$TLS_DIR"`.
2. Give outside clients that verify against `ca.crt` or `bundle.crt` the staged
   `ca.crt`, which carries both roots, so they accept the new leaves during the
   overlap.
3. Apply the new leaves and dual-trust root to the running services with
   `marula tls rotate --dir "$TLS_DIR" --apply ...` as above.
4. Commit as soon as the services serve the new leaf:
   `marula tls ca rotate --commit --force --dir "$TLS_DIR"`. Commit removes the
   old root from the host `ca.crt` and `bundle.crt` and keeps the dual-trust
   generation only for rollback.
5. Run `marula tls rotate --dir "$TLS_DIR" --apply ...` again so the service
   volumes replace their dual-trust copies with the new-root-only file and
   reload, and give outside clients the new-root-only `ca.crt`.
6. Destroy old offline backups of the compromised CA key and replace them with
   a fresh encrypted backup.
7. Revoke or reissue anything outside this host that trusted the old root for
   authentication, and reissue any leaf key you copied to another system. The
   public reverse proxy certificate in `docs/site/reference/reverse-proxy-tls.md`
   is a separate trust chain and does not change here.
