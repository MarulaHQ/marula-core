# Repairing an install

`marula repair` converges a recorded install back to what `install.json` says it
is. It restores generated files the record can rebuild, starts services that are
down, and runs the doctor. It prints the plan and writes nothing until
`--apply`.

```sh
marula repair --dir /srv/marula
marula repair --dir /srv/marula --apply
```

It does not change a value, rotate a secret, change the version or delete data.
An upgrade is `marula update`, and one value during an update is
`marula update --set NAME=value`. Changing the shape is a deliberate
`marula install --profile <shape>` rather than a repair.

## What it repairs

The record names the files the install owns, each with a SHA-256. Repair reads
it and, for a file that is missing, writes it again when the record is enough to
reconstruct it:

- `marula.restart.yml`, from the recorded restart policy and the services the
  shape runs.
- `marula.images.yml`, from the recorded registry prefix and digests.
- `VERSION`, from the recorded version.

The start step passes `marula.restart.yml` and `marula.images.yml` because they
are on disk **or** because this plan writes them first, so a regenerated overlay
is never left out of the files Compose reads.

Then it asks Compose what is running and starts the services that are not,
using the compose file, the Compose project the record names, and every file
the profile needs. A service reads as ready only when it is running and its
healthcheck (where it has one) passes, so a container that is running but
unhealthy is started again. The apply ends with the doctor, check by check.

`marula.pooler-auth` is not in that list. It records which credentials the
running PgBouncer loaded, and no file can prove that: a rotation rewrites
`marula.env` before the pooler is restarted. When the marker is missing or does
not match `marula.env`, and the env holds both passwords, repair starts the
stack (which re-renders the pooler's auth file), restarts PgBouncer, and only
then writes the marker. A plan whose start or restart fails leaves the old
marker in place, so the next run repeats the work instead of trusting it. When
the env does not hold both passwords, repair names the marker in its notes and
leaves it for the next install or update to write.

A second run with nothing to fix prints `nothing to repair` and exits zero.

## What it leaves alone

A file whose hash differs from the record has drifted. Repair reports it and
does not overwrite it, because an edit may be the operator's decision:

```text
marula.env drifted from the record and was left alone. A value you meant to
change is `marula update --set NAME=value`, and putting the recorded file back
is `marula repair --restore-files --from <backup>`.
```

`--restore-files` is the only way repair overwrites an edit. It reads a backup
directory, backs up the current files first under a new `backups/repair-<stamp>/`
directory, and writes the backup's copies of the files the record owns:

```sh
marula repair --dir /srv/marula --restore-files \
  --from /srv/marula/backups/0.9.0-20261212T000000Z --apply
```

Two backups taken in the same second get two directories, never one shared
leaf, so a second restore cannot replace the copy of the bytes the first one
saved.

The bytes a restore writes must be the bytes `install.json` records. A backup
that predates an update holds the previous release's files, and restoring it
against the current record would leave the install claiming a version its files
are not. Repair refuses and names the file; a full undo to the earlier release
is the update's rollback. A file the backup does not hold is rebuilt from the
record when the record can rebuild it, and the restore is refused when it
cannot.

An interactive run asks for the install directory's name before it writes. A
script passes `--yes`; when both `--yes` and `--no-input` are given, `--yes`
wins and the restore proceeds. A piped run without `--yes` refuses rather than
waiting for input, and `--no-input` on its own refuses any restore that would
otherwise ask for confirmation.

## When it refuses

Repair stops before writing, with exit code `2`, when the record is not there,
when the directory is not the one the record names, when the compose file (or a
Compose file the recorded profile needs, such as `docker-compose.demo.yml`) is
missing, or when the record names an owned file that is not a plain name beside
`install.json` or that resolves outside the install directory through a symlink.
The message names the path it needs.

A deleted `marula.env` is not regenerated. The record holds hashes, not secrets,
and the existing `marula_pgdata` volume was initialised with a password no file
can prove. Repair names the newest backup that holds the file and refuses
without one; the newest is decided by the backup's timestamp, whichever of the
two naming schemes wrote it. A `marula.env` with no `POSTGRES_PASSWORD` and an
existing volume is refused for the same reason, and the file repair checks is
the one the plan will leave in place: the backup's bytes during a restore, the
live file otherwise.

## Output and exit codes

`--plan` prints the numbered steps without the surrounding prose.

`--json` prints exactly one object, after the outcome is known. It carries
`schema`, `installed`, `target`, `plan`, `changes`, `keeps`, `manual`,
`applied`, `doctor` and `error`. A refusal or a failure prints the same object
once, with `error` as `{ "kind": "refused" | "failed" | "needs-person",
"message": … }`, and progress text stays off stdout so the stream is always one
valid document.

Exit codes follow the lifecycle verbs:

- `0` — repaired, or nothing to repair.
- `1` — the plan ran and a step failed, or the doctor could not be read.
- `2` — refused before writing.
- `3` — the plan ran but a person is needed, such as a doctor check that still
  fails or a backup that could not be taken.
