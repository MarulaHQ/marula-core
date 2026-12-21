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

The start step passes `marula.restart.yml` because it is on disk **or** because
this plan writes it first, so a regenerated overlay is never left out of the
files Compose reads. It passes `marula.images.yml` only for a registry install,
and only when its bytes match the record: a file left behind by an earlier
install, or edited to pin another digest, is reported as drift and not passed,
so the stack never starts from a digest `install.json` does not name.

Then it asks Compose what is running and starts the services that are not,
using the compose file, the Compose project the record names, and every file
the profile needs. Every Compose command passes that project name explicitly, so
an inherited `COMPOSE_PROJECT_NAME` cannot point repair at another stack, and it
ignores the shell's copies of the values `marula.env` owns. A service reads as
ready only when it is running and its healthcheck (where it has one) passes; a
one-off container `compose run` left behind does not count as the service. A
service that is running but unhealthy is restarted, because a start leaves an
unchanged container as it is, and the start still has to pass every healthcheck.
The apply ends with the doctor, and with a fresh reading that every recorded
service is running: a worker that exits after the plan was built fails the run
rather than being reported as repaired.

`marula.pooler-auth` is not in that list. It records which credentials the
running PgBouncer loaded, and no file can prove that: a rotation rewrites
`marula.env` before the pooler is restarted. When the env dials the bundled
pooler and the marker is missing or does not match it, repair renders the
pooler's auth file, restarts PgBouncer, starts what is down, and only then
writes the marker. Rendering and restarting come first because a healthcheck
that dials the new password would otherwise wait on a pooler that still holds
the old one. A plan whose render, restart or start fails leaves the old marker
in place, so the next run repeats the work instead of trusting it. When the env
does not hold both passwords, repair names the marker in its notes and leaves it
for the next install or update to write. A config that does not dial the pooler
leaves the marker alone.

A preview with nothing to fix prints `nothing to repair` and exits zero. An
apply with nothing to fix still runs the doctor, because the previous run may
have ended on a failing check: it exits `3` if one still fails, and prints
`nothing to repair` when they all pass.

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

A restore that writes its files but fails before Compose applies them leaves
`marula.restore-pending` beside them. The next repair sees it, starts the stack
again rather than trusting files that match the record, and removes it once the
stack is verified.

The bytes a restore writes must be the bytes `install.json` records. A backup
that predates an update holds the previous release's files, and restoring it
against the current record would leave the install claiming a version its files
are not. Repair refuses and names the file; a full undo to the earlier release
is the update's rollback. A file the backup does not hold is rebuilt from the
record when the record can rebuild it, and refused when the rebuilt bytes are not
the recorded ones, because writing them would create the drift the next run
reports.

An interactive run asks for the install directory's name before it writes. A
script passes `--yes`; when both `--yes` and `--no-input` are given, `--yes`
wins and the restore proceeds. A piped run without `--yes` refuses rather than
waiting for input, and `--no-input` on its own refuses any restore that would
otherwise ask for confirmation.

## When it refuses

Repair stops before writing, with exit code `2`, when the record is not there,
when the directory is not the one the record names, when the Compose project it
records is not a name Compose accepts, when the compose file (or a Compose file
the recorded profile needs, such as `docker-compose.demo.yml`) is missing, or
when the record names an owned file that is not a plain name beside
`install.json` or that resolves outside the install directory through a symlink.
The message names the path it needs.

A deleted `marula.env` is not regenerated. The record holds hashes, not secrets,
and the existing `marula_pgdata` volume was initialised with a password no file
can prove. Repair names the newest backup that a restore will accept, one whose
bytes match the record, and refuses without one. The newest is decided by the
backup's timestamp, whichever of the two naming schemes wrote it. When a backup
holds a `marula.env` whose bytes are not the recorded ones, the message says so
instead of recommending a command that would refuse it. A `marula.env` with no
`POSTGRES_PASSWORD` and an existing volume is refused for the same reason, and
the file repair checks is the one the plan will leave in place: the backup's
bytes during a restore, the live file otherwise.

## Output and exit codes

Human output starts with the shared `Marula` header and `Health` line, uses the
numbered plan in `What repair will do`, and ends with the next command to run.
`--plan` prints the numbered steps without the surrounding prose. `--quiet`
drops progress lines, `--verbose` adds each step's descriptor field and the
record path, and `--no-color` turns colour off; colour is used only for a
failure or warning word and never for structure.

`--allow-unfit` reports the host floors as waived instead of failing on them.
It is the same waiver `install` and `doctor` take, for a deliberately
undersized host whose other checks should still run; it does not suppress a
failed file, service or readiness check.

`--json` prints exactly one object, after the outcome is known. It carries
`schema`, `installed`, `target`, `plan`, `changes`, `keeps`, `manual`,
`notes`, `drift`, `missing`, `backups`, `applied`, `doctor` and `error`. A refusal or a failure prints the same object
once, with `error` as `{ "kind": "refused" | "failed" | "needs-person",
"message": … }`, and progress text stays off stdout so the stream is always one
valid document.

Exit codes follow the lifecycle verbs:

- `0` — repaired, or nothing to repair.
- `1` — the plan ran and a step failed, or the doctor could not be read.
- `2` — refused before writing.
- `3` — the plan ran but a person is needed, such as a doctor check that still
  fails, a recorded service that is not running, or a backup that could not be
  taken.
