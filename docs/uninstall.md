# Removing an install

`marula uninstall` removes a recorded install without making you learn which
Docker resources are yours. It prints a plan and removes nothing until
`--apply`.

```sh
marula uninstall --dir /srv/marula
marula uninstall --dir /srv/marula --apply
```

## Two reaches

The default removes the containers and network for the Compose project the
record names. It keeps the named volumes, `marula.env`, the overlays, `VERSION`,
`install.json` and `backups/`. It prints where each one is and the line that
starts the install again:

```sh
marula install --dir /srv/marula --apply
```

That command finds the record and the volumes and adopts them, so a later
`uninstall` still knows what the install owns.

`--purge` also removes the volumes whose labels match this install, the files
the record names, the earlier backups and `install.json`. Files the record does
not name are listed and left where they are. The directory itself is removed
only when nothing else remains in it.

`--remove-images` removes the image references the record pins, by digest. It is
off by default, works with either reach, and removes nothing on a build install,
which pins no images.

A project network that another container still uses is left in place, and the
receipt names it. The container holding it is not touched; disconnect it, or
remove the network yourself once nothing needs it.

## Ownership comes from labels

A container is this install's when its `com.docker.compose.project` label equals
the project in the record. When the container also carries
`com.docker.compose.project.working_dir`, that directory must resolve to the
install directory or to the directory holding the compose file. Compose records
the first compose file's parent, which is `<dir>/deploy` in a normal install, so
both are accepted. A container with the project label and no working-directory
label is refused: `down` selects by project label, and absent evidence is not
evidence of ownership. A volume is checked the same way, and its labels are read
again at the moment it is removed.

A name is not proof. A volume called `marula_pgdata` whose label names another
project, or names none, is reported and left alone. Under `--purge` it stops the
run before anything is removed, because a purge that cannot prove the volume
should not continue. Containers and volumes of another project are not named at
all and are never touched. A volume that was replaced after the plan was built
is refused at removal time.

There is no `docker system prune`, no `docker volume prune` and no
`docker compose down --volumes`. The volumes are removed one at a time, after
their labels are read.

## Confirmation and backup

An interactive `--purge` prints the plan first: the steps, the notes and what
stays manual, including the object-store warning below. Then it asks you to type
the install directory's name or `delete`. `--confirm <name>` is the scriptable
form, and `--yes` remains the older one. Without a confirmation, the command
prints the plan, removes nothing and exits `3`; a piped run does not wait for
input, and `--no-input` refuses instead of prompting.

The daemon is read again before the first removal. If the revalidated plan has
the same backup decision and removes the same resources, it runs. If it differs,
nothing is removed, the new plan is printed and the command exits `3`. That
happens when Postgres starts while you are reading, so a dump would be taken
instead of resuming the earlier one. Run the command again to confirm the new
plan.

Before the first removal, a purge takes the documented `pg_dump` when Postgres is
running and copies `marula.env` beside the dump when the file is there:

```text
/srv/marula/backups/uninstall-20261212T101500Z/
  marula.dump
  marula.env
```

A failed dump stops the run before any removal, and the command names the step
that failed. `pg_dump` takes a snapshot, so a write that commits after it starts
and before the services stop is not in the backup; stop the application first if
you need every row. When the stack is down, a fresh dump is impossible: the
command says so and requires `--no-backup`, unless an earlier purge left its
`uninstall-pending` checkpoint and dump, in which case the same command resumes
from that backup. `--no-backup` skips the dump and the env copy, and does not
preserve an earlier purge backup.

The backup directory the purge takes survives the purge: a backup the same run
deletes is not a backup. The receipt names it, and deleting it is your decision.
The dump is streamed to a private temporary file, flushed to disk, and published
only after `pg_dump` exits zero, so a failed dump leaves no file that looks like
a backup and no checkpoint that would resume past one. The directory is reserved
exclusively, and a second run that finds it taken stops before writing. Earlier
backups under `backups/` are removed when their names match the ones this
product writes: an update's `<version>-<stamp>`, a repair's `repair-<stamp>` or
a purge's `uninstall-<stamp>`. A file there that is not one of those is named
and left, even when its name contains a timestamp.

The dump holds the database, not the object store. A profile that keeps
attachment bodies in `objectdata`, `garagedata` or `garagemeta` has that data in
a volume the purge removes, and the plan names it so you can copy it first with
the steps in [Backup and restore](install.md#backup-and-restore).

A purge writes `uninstall-pending` beside the record, naming its backup. If a
step fails after the stack is down, the next run reads that checkpoint and
resumes from the same dump rather than demanding `--no-backup` for a database it
can no longer reach. The checkpoint is removed when the run completes. The
checkpoint is read by its backup name, so a retry that spells `--dir`
differently, whether relative, absolute or through a symlink, finds the same
dump. When the failed run had already removed `marula.env`, the retry resolves
the Compose model from the copy the backup took.

## The receipt

Every run starts with the shared `Marula` header and `Health` line, then uses
`What will be removed` and `What will be kept`. A preview ends with the next
command to run. The output names what it could not prove and what a person must
still do. `--plan` prints the numbered list with its notes and manual items. With
`--apply` the receipt is printed instead, because the run has something to say
about what it did. `--quiet` drops progress lines, `--verbose` adds each step's
descriptor field and the record path, and `--no-color` turns colour off. An applied run ends with a
receipt listing what was removed, anything left in place as residual, what was
kept and what is manual. A backup line appears only after `marula.dump` exists;
the planned path is never presented as a verified backup. `--receipt <path>`
writes the same document to a new file; it defaults to stdout and refuses a path
that already exists, so it cannot replace one of the install's files. `--json`
prints one object after the outcome is known, carrying the plan, `kept`, `left`,
`notes`, `refused`, `manual`, `removed`, `residual`, `failed`, `backup` (present
only when the dump exists), `backup_planned` and `error`.

A step that fails stops the run and names itself. Nothing after it runs. Running
the same command again rebuilds the plan from what is left and finishes the work.

## Exit codes

- `0` — the plan was printed, or the removal completed.
- `1` — a step failed.
- `2` — refused before removing anything: no record, an unreadable record, a
  record for another target, a resource whose ownership is not proved, a missing
  compose file, another uninstall holding the lock, a purge that needs a dump
  it cannot take, or a purge that ran non-interactively without `--confirm` or
  `--yes`.
- `3` — a person is needed: a purge whose typed confirmation did not match, or
  one whose plan changed while it waited for the confirmation.

## When there is no record

An install from before `install.json` cannot be removed by this command. It
refuses, because it has no way to prove which containers and volumes are yours,
and it prints the manual path: `docker ps -a` and `docker volume ls` name the
resources. Remove only the containers whose `com.docker.compose.project` label
names the install's project and whose
`com.docker.compose.project.working_dir` label names its directory. Leave every
volume you cannot attribute to that install.

Adopt the install first and the record is written for you:

```sh
marula install --dir /srv/marula --apply
marula uninstall --dir /srv/marula --apply
```

## What it does not remove

Docker itself, the installer, the desktop client and a Kubernetes or cloud
release are outside this verb. A target that cannot remove refuses and names who
owns the act, rather than removing part of a release it does not control. The
decision behind this page is [ADR 0038](adr/0038-removal-target.md).

On macOS and Linux, `scripts/uninstall-installer.sh` removes the CLI binary and
the release bundle under `~/.local/share/marula` without touching an instance.
Its `--purge` flag hands the instance to `marula uninstall --purge` and leaves
the installer files in place if that command fails. The desktop client keeps
its own script, `scripts/uninstall-desktop.sh`. [Remove the installer or the desktop
app](site/how-to/remove-an-install.md#remove-the-installer-or-the-desktop-app)
has one paragraph per platform for the installer app, the release bundle and
the desktop client.
