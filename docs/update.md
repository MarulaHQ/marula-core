# Updating a Marula install

Six verbs, one rule: nothing is applied that was not signed, and nothing is
called done until the doctor agrees.

```sh
marula update --check --manifest release.json --signature release.json.sig --key release-keys/allowed_signers
marula update --check --channel stable --key /srv/marula/allowed_signers
marula update --apply --manifest release.json --release ./marula-0.4.0-linux-x64 --dir /srv/marula --key release-keys/allowed_signers
marula artifact verify --sums SHA256SUMS --signature SHA256SUMS.sig --key release-keys/allowed_signers --root .
marula artifact checksum marula
```

`update --dry-run` and `update --plan` build the same update plan without writing
anything; `--plan` prints only the numbered steps. `update --json` prints one
stable object with `schema`, `installed`, `target`, `plan`, `changes`, `keeps`,
`manual` and `error`, plus the check result. A failed apply keeps its recovery
facts under `error`: `error.rolled_back`, `error.restored`,
`error.restore_error`, `error.needs_operator` and `error.backup`. A refusal
before writing exits `2`, a failed apply exits `1` when the files were
restored, and it exits `3` when restoration was incomplete and a person must
recover from the backup. Human output uses the shared
`Marula` header and `Health` line, `Update`, `What changes`, `What stays` and
`After this` in that order, and ends with the next command to run. `--quiet`
drops progress lines, `--verbose` adds each step's descriptor field and the
record path, and `--no-color` turns colour off. `--help` lists examples, the
exit codes, what the command will not do and the docs link.

## `--channel` asks the project, without a hand-copied manifest

`marula update --check --channel stable` sends one request to
`https://updates.getmarula.com/installer/stable`, carrying the platform and the
installed version and nothing else. The answer is a signed release document, or
`204` when the channel has nothing for this platform. Trust is the release key
compiled into `marula` (`release-keys/allowed_signers`); `--key` or a bundle's
own `allowed_signers` beside the install overrides it. A signature that does not
hold is a refusal.

The check installs nothing. Applying still needs an unpacked `--release`
directory, because the compose files and image digests have to be on disk.
`--channel-url` points the check at a mirror or a test endpoint. No request is
made until the command runs; nothing polls in the background. ADR 0039 records
the distinction from the installer's old "no phone home" rule.

The channel answer is a small envelope (`schema: "marula.channel/1"`) whose
`manifest` field carries the release document's bytes and whose `signature`
field signs them. The document inside is the same `release.json` the release job
publishes; `--manifest` reads that document directly from a file you downloaded.
Both paths verify the signature with the same key and then parse the same
document.

## `--check` says what kind of update it is

`release.json` is the document the release job signs, and the same one
`install` reads for its image digests. It names the version, one archive per
platform with its download address and checksum, and the advisories that
release fixes. The check can therefore be honest about urgency:

```text
a security update is available: 0.4.0 (from 0.3.0). M-1: an attachment URL could be read by a signed-out visitor
```

An ordinary release says "an update is available". A version below the
document's `revoked_below` is told it is revoked and to update now, and a
platform the release does not publish for says that instead of offering an
archive that does not exist.

The signature is read from `release.json.sig` beside the document when you do
not pass `--signature`, which is the file the release page carries. A manifest
read without a signature and a key is printed anyway, with a warning, because
reading costs nothing. `--apply` refuses that path: an unsigned manifest is a
suggestion, not an instruction.

## The release document

```json
{
  "schema": "marula.release/1",
  "version": "0.4.0",
  "channel": "stable",
  "images": {
    "core-api": "ghcr.io/marulahq/marula-core-api@sha256:…",
    "migrate": "ghcr.io/marulahq/marula-migrate@sha256:…",
    "web": "ghcr.io/marulahq/marula-web@sha256:…",
    "worker": "ghcr.io/marulahq/marula-worker@sha256:…"
  },
  "revoked_below": "0.3.0",
  "advisories": [
    {
      "id": "M-1",
      "severity": "security",
      "summary": "an attachment URL could be read by a signed-out visitor",
      "affects": ["0.3.0"],
      "fixed_in": "0.4.0"
    }
  ],
  "assets": {
    "linux-x64": {
      "archive": "marula-0.4.0-linux-x64.tar.gz",
      "sums": "SHA256SUMS-linux-x64",
      "signature": "SHA256SUMS-linux-x64.sig",
      "url": "https://github.com/MarulaHQ/marula-core/releases/download/v0.4.0/marula-0.4.0-linux-x64.tar.gz",
      "sha256": "…"
    }
  }
}
```

`severity` is `normal`, `high` or `security`, and the check prints the most
urgent one that applies. `affects` empty means every release before `fixed_in`.
A `schema_version` this binary does not understand is refused rather than
half-read, and so is a `schema` other than `marula.release/1`. A channel
document with `schema_version: 1` and a `releases` list is still accepted, so a
publisher that assembles several releases into one file keeps working.

The signature is detached ed25519 over the document's exact bytes, hex encoded
or an OpenSSH signature as the release job makes it, verified against the keys
you pass. It is the same verifier that checks plugin artifacts, so the project
has one answer to "is this signature good?".

A `release.json` inside an unpacked bundle describes that one platform and names
no archive, so it cannot say where a newer release is. Passing it to
`--manifest` is refused, and the refusal names the release-set document to use
instead.

## What an update keeps

The update reads `install.json` and `marula.env` before it plans. It keeps the
shape, the image source, the restart policy and every value the new release
still publishes: `PUBLIC_BASE_URL`, `CORS_ORIGIN`, the embedding choice, and the
rest. It never changes shape. It also reads `release.json` from the unpacked
release directory (`--release`) when one is given, otherwise from the working
directory and then from beside the install, and takes the new image digests from
it. Those digests must be the ones the signed document publishes. A prefix
recorded for a mirror stays the source. The bundle must name the version the
signed document names: a bundle that describes another release is refused,
because its digests are not evidence for this one. An
install with no record is adopted from `marula.env`, `marula.images.yml` and
`marula.restart.yml`, so its shape, values, image source and restart policy stay
too. When the env file carries no shape marker, split and a legacy demo cannot
be told apart, so the update refuses and asks for `--profile` rather than
guessing. A value the new release dropped is kept in `marula.env` and named in
the update's output, not removed.

The transport check is the other value an update can arm. When the Postgres,
Valkey, S3 and HTTP transport switches are on, the new plan writes
`MARULA_REQUIRE_TRANSPORT_TLS=1` beside them, and core-api and the worker
refuse to start when a Postgres URL would connect without TLS, a Valkey URL
uses a plaintext scheme, an S3 endpoint is not HTTPS, an internal HTTP URL is
not HTTPS, or an active SMTP transport has `SMTP_TLS_MODE=none` (or unset). The
preset URLs are rewritten in the same apply. If the install uses
`EMAIL_TRANSPORT=smtp`, set `SMTP_TLS_MODE=starttls` or `implicit` (and
`SMTP_TLS_CA` for its trust bundle) before the update; startup validation
refuses the plaintext global transport and send-time validation refuses every
send that would use plaintext. A workspace can select SMTP even when the global
`EMAIL_TRANSPORT=none`; that path starts successfully because boot validation
only sees the global transport, so configure `SMTP_TLS_MODE` and, when the
relay needs a private trust bundle, `SMTP_TLS_CA` before updating or workspace
sends will be refused at send time. A hand-set `MARULA_APP_DATABASE_URL`,
`MARULA_WORKER_APP_DATABASE_URL`, `MARULA_LISTEN_DATABASE_URL` or
`MARULA_REPORTING_DATABASE_URL` is yours whole: give it `sslmode=verify-full`
and `sslrootcert=/etc/marula/tls/ca.crt` in its query string before the
update,
replacing any `sslmode` or `sslrootcert` it already has. A URL that already has
a query takes `&`, not a second `?`. Without both parameters the API refuses
boot and names the variable.

The update also turns the internal HTTP seam TLS on: the plan writes
`MARULA_HTTP_TLS=on` and the derived `https://` values for the internal HTTP
seams and the OTLP endpoint, and starts `http-proxy` beside the stack.
A hand-set `WORKER_INTERNAL_URL`, `CORE_API_URL`, `INTERNAL_API_URL`,
`OLLAMA_BASE_URL` or `OTEL_EXPORTER_OTLP_ENDPOINT` is yours whole: change it
to an `https://` alias the leaf names (or leave it unset and take the derived
value) before the update, and point `MARULA_HTTP_TLS_CA` at the CA if you moved
it from `/etc/marula/tls/ca.crt`. A leaf that is missing or missing a shipped
SAN (the new seams add `core-api`, `worker` and `ollama`, and the garage leaf
adds `localhost` for host-side restores) is reissued by the update and applied
through the verified rotation step. A stack whose `.env`
predates the switch keeps the HTTP seams on plaintext until its update runs,
and an old `.env` with `MARULA_REQUIRE_TRANSPORT_TLS=1` still boots because the
HTTP check is gated by the switch.

The update also turns Valkey TLS on: the plan writes `MARULA_REDIS_SSL=on`,
removes the derived plaintext URL and writes
`MARULA_REDIS_TLS_URL=rediss://redis:6380/0`, and the boot check now refuses a
`REDIS_URL` that uses `redis://` or `valkey://` (or a `#insecure` fragment). A
hand-set `REDIS_URL` is yours whole: change it to `rediss://` and point
`MARULA_REDIS_TLS_CA` at the CA before the update. With the switch on,
`valkey-tls` writes `port 0` beside `tls-port 6380`, so Valkey refuses
plaintext on 6379 and only the TLS listener answers; the container healthcheck
uses `valkey-cli --tls` with the internal CA. A leaf that is inside the
renewal window, missing or missing a shipped SAN is reissued by the update
itself and applied through the verified rotation step. The plan names the
reissue. You can check the result with `marula tls status --dir <install>/tls` (or the
directory in `MARULA_TLS_DIR`) or `marula doctor`.
The update also turns S3 TLS on: the plan writes `MARULA_S3_SSL=on` and
`MARULA_S3_TLS_URL=https://garage:3900`, and recreates the Caddy terminator in
front of Garage with the garage leaf. A hand-set `S3_ENDPOINT` is yours whole:
change it to `https://garage:3900` (or your own HTTPS endpoint with a
certificate the internal CA or platform roots verify) before the update, or
the boot check refuses the plaintext endpoint. The backup service passes the
same switch to WAL-G and restic, which then verify against
`/etc/marula/tls/bundle.crt`; backupd.sh rewrites the shipped
`garage:3900` endpoint between HTTP and HTTPS as the switch changes, so an
existing `wal-g.env` or `restic.env` copy that still names the shipped endpoint
follows the listener. Recreate the optional `backup` profile after the update
(`docker compose --profile backup up -d --force-recreate backup` beside the
same compose file) so its container receives the new switch and env files: a
running backup container keeps the old environment and sends plaintext until
it is recreated, and its failed passes do not advance the success stamp. A
custom destination URL is yours whole and needs its own trust settings; set
`WALG_S3_CA_CERT_FILE` or `RESTIC_CACERT` for its private CA, since the runner
keeps explicit CA paths and defaults the bundle only for the shipped Garage
destination. If you enable the WAL-G archiver override, recreate PostgreSQL
after the switch and verify `pg_stat_archiver` advances and WAL can be
replayed: the archiver normalizes a shipped `garage:3900` endpoint and keeps
explicit CA settings too, but reads its environment only at container
creation. A stack whose `.env` predates the switches keeps Valkey and S3
plaintext until its update runs. The full certificate lifecycle is in
[docs/site/how-to/tls-lifecycle.md](site/how-to/tls-lifecycle.md).

`--set NAME=value` changes one value during the update and nothing else.
`POSTGRES_PASSWORD` is refused on an existing install: Postgres applies it when
the data volume is first initialised and never again, so changing it would reach
the clients but not the database. `MARULA_APP_PASSWORD` is refused too: the
apply sets the role's password, and a rollback restores the env file but not the
role. Rotate `MARULA_APP_PASSWORD` with the procedure in `deploy/README.md`. The
owner password has no one-shot: run `ALTER ROLE marula WITH PASSWORD …` on the
live server, then update `POSTGRES_PASSWORD` to the same value. If a hand-set
`MARULA_WORKER_APP_DATABASE_URL` or `MARULA_LISTEN_DATABASE_URL` carries the old
owner password, change it in the same edit, then recreate the services that read
it (for example `worker`). On a pooled install the pooler's auth file also holds
the owner entry, and PgBouncer reads it only at start, so re-render it first and
then restart the pooler:

```sh
cd /path/to/marula-<version>-linux-x64   # the unpacked release
INSTALL=/srv/marula
docker compose --env-file "$INSTALL/marula.env" -f deploy/docker-compose.yml \
  -f "$INSTALL/marula.restart.yml" --profile pooler \
  run --rm -T --no-deps pooler-auth
docker compose --env-file "$INSTALL/marula.env" -f deploy/docker-compose.yml \
  -f "$INSTALL/marula.restart.yml" --profile pooler up -d core-api worker
docker compose --env-file "$INSTALL/marula.env" -f deploy/docker-compose.yml \
  -f "$INSTALL/marula.restart.yml" --profile pooler restart pgbouncer
```

Run these from the unpacked release directory, with `INSTALL` set to the
install directory: the compose file stays with the release, and the env file and
the generated overrides live beside the install. On a registry install add
`-f "$INSTALL/marula.images.yml"` to each command, so Compose keeps the pinned
release images. On a host that runs the `edge` profile, add
`-f deploy/edge/compose.edge.yml --profile edge` too: recreating `core-api` or
`worker` without that overlay restores the base port mappings, and 8080 and
8082 become reachable from outside the proxy. The edge settings have to survive
the recreate as well: keep `MARULA_DOMAIN`, `MARULA_MAX_UPLOAD_MB` and
`MARULA_TRUSTED_PROXIES` in `marula.env`, not only in the shell that started
the edge. A missing `MARULA_MAX_UPLOAD_MB` recreates `core-api` at 25 MB while
the proxy keeps the limit it was built with, so larger uploads fail. The
renderer is run to completion
before the restart, because `up -d` returns once the one-shot starts, and a
pooler that restarts before the userlist is written keeps the old passwords.

A hand-managed pooled install from before the unpooled statement-cache default
may carry `MARULA_APP_DATABASE_URL` or `MARULA_WORKER_APP_DATABASE_URL` naming
`pgbouncer:6432` without any `MARULA_DB_STATEMENT_CACHE` line. The old default
was `0`; the new default is `64`, which a transaction pooler cannot use across
transactions. `marula update --apply` detects that split shape and writes
`MARULA_DB_STATEMENT_CACHE=0` when it rewrites `marula.env`; if you update
compose by hand instead, add the line (or pass `--set
MARULA_DB_STATEMENT_CACHE=0`) before recreating `core-api` and `worker`.
Installer-generated installs already carry the explicit value.

The next `marula update --apply` re-renders the auth file and restarts the
pooler itself, so once the live role and `marula.env` carry the new password the
pooled steps above need not be run by hand. The default URLs need no edit
because they expand `POSTGRES_PASSWORD`. A split
install keeps its pooler: when the database URLs name `pgbouncer:6432`, the plan
starts the `pooler` profile with the stack, and a rotated password adds a
PgBouncer restart so the pooler reads the new auth file. On `all-in-one` and
`demo` the overlay sets direct database URLs, so a pooled value is named as not
dialed rather than starting a pooler nothing reaches.

For example:

```sh
marula update --apply --manifest release.json --signature release.json.sig \
  --key release-keys/allowed_signers --release ./marula-0.4.0-linux-x64 \
  --dir /srv/marula --set CORS_ORIGIN=https://app.example
```

A registry install applies the release directory you unpacked. That directory
supplies the compose files the plan runs, and its `release.json` supplies the
image digests, so the plan pins the new images and no service builds. The
document is the authority on what those digests are: a directory that names the
signed version but pins a different digest for a service is refused before the
backup, because a version string is not an identity. Without `--release`, the
update looks for `release.json` in the working directory and then beside the
install, which is the older two-file flow.

A build install keeps building. `--release` is refused for it and the refusal
says to run the update from the new checkout, because a directory of prebuilt
images is not a source tree. An air-gapped site updates the same way: unpack
the offline bundle and point `--release` at the inner
`marula-<version>-<os>-<arch>` directory it holds, then keep the mirror prefix
the install already records. The CLI makes no network request of its own, so with
the images loaded into the local registry and the daemon pointed there, the
apply runs with the network off.

## In the installer app

The installer's Update screen calls the same channel check and verifier only
after you press **Check for updates**. The answer names the installed and new
versions, the applicable advisories, what changes, what stays and what comes
after. Applying takes the signed release document and the directory you
unpacked from the release archive, builds the same plan, and runs the engine's
own backup and rollback path, with the doctor confirming the result. A failed apply or a failed doctor shows
the rollback and the restored files. The app never fetches an archive to run and
does not update itself; see [install with the app](site/how-to/install-with-the-app.md#managing-an-existing-install)
and [upgrade to the latest release](site/how-to/upgrade.md).

## What `--apply` does, in order

1. Verifies the document's signature. Refuses without one.
2. Reads `install.json` and `marula.env`, and resolves the release directory:
   its `release.json` must name the signed version, and every digest the signed
   document publishes must match.
3. Builds the plan through the same deployment target the installer used, so an
   update and a first install cannot disagree about what a working install is.
   On a host below the shape's floors, `--allow-unfit` reports the host-floors
   check as waived for the plan and the doctor after the apply. Every other
   check still gates the result.
4. Backs up the files the install owns into `<dir>/backups/<version>-<stamp>/`:
   `marula.env`, the compose files beside it, `marula.images.yml`,
   `marula.restart.yml`, the install record and the `VERSION` marker. The backup
   reads the plan, because the files it has to remove on a rollback are the ones
   the plan creates.
5. Applies it.
6. Runs the doctor against the result, writes the new version to `VERSION`, and
   the install record already names it from the plan.

If the apply fails, or the doctor disagrees, the command attempts to restore
the files from the backup and exits non-zero with the reason. If it cannot
restore every file, it reports that failure and names the retained backup
instead of claiming a rollback:

```text
update rolled back: the doctor reports the install is not healthy after the update (1 checks failed)
the files were restored from /srv/marula/backups/0.9.0-20261028T091500Z: /srv/marula/marula.env
```

**Rollback restores files, not data.** It puts the install's configuration,
compose files, generated image and restart overrides, and install record back.
On a pooled install it also clears the pooler credential fingerprint, because
the failed update may already have restarted PgBouncer with the new password;
the next plan then finds no fingerprint and restarts the pooler instead of
trusting a marker the rollback cannot vouch for. It does not restore the
database or the object store, and it says so rather than
implying otherwise. A release that changes the schema needs a
database backup taken before the update, and the plan's "still yours to do" line
keeps naming the backup destination for exactly that reason.

## Verifying a bundle before anything runs

`marula artifact verify` is the command a release bootstrap runs first. It
verifies the detached signature over `SHA256SUMS`, then every file the sums
name, and refuses a file that does not match by name. A sums file that lists an
absolute path or one that leaves the bundle directory is refused, and a line it
cannot parse refuses the whole file rather than being skipped: a skipped line is
an unverified file.

Without `--signature` it verifies checksums only and says so. A checksum proves
the bytes arrived intact. It does not prove who published them.

## What this does not do

It does not fetch. The manifest and the artifact come from the release pipeline
in `docs/release.md`, and the bootstrap there downloads and verifies them before
executing anything. It does not schedule itself, and it does not install a
security update without being asked: the sentence is the prompt.
