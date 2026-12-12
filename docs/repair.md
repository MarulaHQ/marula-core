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
An upgrade is `marula update`, and a value change is `marula reconfigure`.

## What it repairs

The record names the files the install owns, each with a SHA-256. Repair reads
it and, for a file that is missing, writes it again when the record is enough to
reconstruct it:

- `marula.restart.yml`, from the recorded restart policy and the services the
  shape runs.
- `marula.images.yml`, from the recorded registry prefix and digests.
- `VERSION`, from the recorded version.
- `marula.pooler-auth`, from the two passwords already in `marula.env`.

Then it asks Compose what is running and starts the services that are not,
using the compose file and the generated overrides the record names. The apply
ends with the doctor, check by check.

A second run with nothing to fix prints `nothing to repair` and exits zero.

## What it leaves alone

A file whose hash differs from the record has drifted. Repair reports it and
does not overwrite it, because an edit may be the operator's decision:

```text
marula.env drifted from the record and was left alone. Use reconfigure for a
value you meant to change, or `marula repair --restore-files --from <backup>`
to put the recorded file back.
```

`--restore-files` is the only way repair overwrites an edit. It reads a backup
directory, backs up the current files first under `backups/repair-<stamp>/`, and
writes the backup's copies of the files the record owns:

```sh
marula repair --dir /srv/marula --restore-files \
  --from /srv/marula/backups/0.9.0-20261212T000000Z --apply
```

An interactive run asks for the install directory's name before it writes. A
script passes `--yes`. A piped run without `--yes` refuses rather than waiting
for input, and `--no-input` always refuses.

## When it refuses

Repair stops before writing, with exit code `2`, when the record is not there,
when the directory is not the one the record names, or when the compose file the
record names is missing. The message names the path it needs.

A deleted `marula.env` is not regenerated. The record holds hashes, not secrets,
and the existing `marula_pgdata` volume was initialised with a password no file
can prove. Repair names the newest backup that holds the file and refuses
without one. A `marula.env` with no `POSTGRES_PASSWORD` and an existing volume
is refused for the same reason.

## Output and exit codes

`--plan` prints the numbered steps without the surrounding prose, and `--json`
prints one stable object with `schema`, `installed`, `target`, `plan`,
`changes`, `keeps`, `manual` and `error`.

Exit codes follow the lifecycle verbs:

- `0` — repaired, or nothing to repair.
- `1` — the plan ran and a step failed, or the doctor could not be read.
- `2` — refused before writing.
- `3` — the plan ran but a person is needed, such as a doctor check that still
  fails or a backup that could not be taken.
