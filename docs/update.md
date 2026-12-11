# Updating a Marula install

Six verbs, one rule: nothing is applied that was not signed, and nothing is
called done until the doctor agrees.

```sh
marula update --check --manifest marula.json --signature marula.json.sig --key release.pub
marula update --apply --manifest marula.json --signature marula.json.sig --key release.pub --dir /srv/marula
marula artifact verify --sums SHA256SUMS --signature SHA256SUMS.sig --key release.pub --root .
marula artifact checksum marula
```

## `--check` says what kind of update it is

The manifest carries releases and advisories in the same channel, so the check
can be honest about urgency:

```text
a security update is available: 0.10.0 (from 0.9.0). M-1: token leak in the worker
```

An ordinary release says "an update is available". A version below the
manifest's `revoked_below` is told it is revoked and to update now, and a
platform the manifest does not publish for says that instead of offering an
artifact that does not exist.

A manifest read without `--signature` and `--key` is printed anyway, with a
warning, because reading costs nothing. `--apply` refuses that path: an unsigned
manifest is a suggestion, not an instruction.

## The manifest

```json
{
  "schema_version": 1,
  "channel": "stable",
  "releases": [
    {
      "version": "0.10.0",
      "os": "macos",
      "arch": "arm64",
      "url": "https://…/marula-0.10.0-macos-arm64.tar.zst",
      "sha256": "…",
      "published": "2026-10-28T09:00:00Z"
    }
  ],
  "advisories": [
    {
      "id": "M-1",
      "severity": "security",
      "summary": "token leak in the worker",
      "affects": ["0.9.0"],
      "fixed_in": "0.10.0"
    }
  ],
  "revoked_below": "0.9.0"
}
```

`severity` is `normal`, `high` or `security`, and the check prints the most
urgent one that applies. `affects` empty means every release before `fixed_in`.
A `schema_version` this binary does not understand is refused rather than
half-read.

The signature is detached ed25519 over the manifest's exact bytes, hex encoded,
verified against the public keys you pass. It is the same verifier that checks
plugin artifacts, so the project has one answer to "is this signature good?".

## What an update keeps

The update reads `install.json` and `marula.env` before it plans. It keeps the
shape, the image source, the restart policy and every value the new release
still publishes: `PUBLIC_BASE_URL`, `CORS_ORIGIN`, the embedding choice, and the
rest. It never changes shape. The new release's `release.json` supplies the new
image digests, and a prefix recorded for a mirror stays the source. The bundle
must name the version the signed manifest names: a bundle that describes another
release is refused, because its digests are not evidence for this one. An
install with no record is adopted from `marula.env`, `marula.images.yml` and
`marula.restart.yml`, so its shape, values, image source and restart policy stay
too. When the env file carries no shape marker, split and a legacy demo cannot
be told apart, so the update refuses and asks for `--profile` rather than
guessing. A value the new release dropped is kept in `marula.env` and named in
the update's output, not removed.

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
marula update --apply --manifest marula.json --signature marula.json.sig \
  --key release.pub --dir /srv/marula --set CORS_ORIGIN=https://app.example
```

A registry install needs the release's `release.json` beside the update, or in
the install directory. That file names the new images' digests for every image
the shape starts, and it must name the signed release's version. Without it the
update refuses before the backup, because updating the version while keeping the
previous images is not an update, and a digest from another release is not this
one's.

## What `--apply` does, in order

1. Verifies the manifest's signature. Refuses without one.
2. Backs up the files the install owns into `<dir>/backups/<version>-<stamp>/`:
   `marula.env`, the compose files beside it, `marula.images.yml`,
   `marula.restart.yml`, the install record and the `VERSION` marker.
3. Builds the plan through the same deployment target the installer used, so an
   update and a first install cannot disagree about what a working install is.
4. Applies it.
5. Runs the doctor against the result.

If the apply fails, or the doctor disagrees, the files are restored from the
backup and the command exits non-zero with the reason:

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
