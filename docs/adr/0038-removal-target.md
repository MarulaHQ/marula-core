# ADR 0038: The removal target, and what `marula uninstall` may delete

Date: 2026-12-12 · Status: Accepted · Issue: [#271]

## Context

ADR 0037 decided that removal gets its own interface and that `DeploymentTarget`
keeps its four verbs. It did not fix the interface's shape. The installer already
owns the facts removal needs, because it writes the record and the stack: the
Compose project, the compose file, the install directory and the files the record
names with a hash. What it does not own is a way to prove, resource by resource,
that a container or a volume is this install's before deleting it.

Docker gives two answers here and only one of them is safe. A project name
scopes `docker compose down` and `docker volume rm`, but a name is a string an
operator or a script can also give to another stack. Labels are the daemon's
own record of which project wrote a resource. Removal reads the labels, compares
them with the install record, and refuses whatever does not match.

## Decision

### 1. `RemovalTarget` is two verbs over observed facts

```rust
trait RemovalTarget {
    fn name(&self) -> &'static str;
    fn observe(&self, seam: &mut dyn CommandSeam) -> Result<Observed, RemovalError>;
    fn plan_removal(&self, record: &InstallRecord, request: &Request, observed: &Observed) -> Result<RemovalPlan, RemovalError>;
    fn apply_removal(&self, plan: &RemovalPlan, seam: &mut dyn CommandSeam) -> Applied;
}
```

`observe` reads the containers and volumes on the host and their labels.
`plan_removal` is a pure function of the record, the request and those facts,
so a test builds a plan from fixtures without a Docker daemon. `apply_removal`
executes the plan's steps through the same command seam. `DeploymentTarget`
keeps detect, plan, apply and status.

A target that cannot remove refuses with the owner of the act named. Helm and a
cloud release return a refusal that says the cluster or the provider owns the
release, rather than a partial removal. A record that names another target is
refused before any Docker command runs, so a Compose teardown can never reach a
project a Helm install happens to share a name with. The trait lives beside
`DeploymentTarget` in the core CLI crate.

### 2. The plan is data, and every step names its resource

`RemovalPlan` carries the reach, an ordered list of steps, and what it keeps,
leaves and needs a person for. A step is one of:

- copy a file that must outlive the run (the env copy taken before a purge),
- run a command, optionally writing its stdout to a file (the `pg_dump`),
- remove a file,
- remove a directory tree,
- remove a directory only when it is empty.

`--dry-run` prints the plan and runs none of it. `--apply` executes the same
object. The two cannot describe different work.

### 3. Ownership comes from Compose labels, never from a name

An owned container carries `com.docker.compose.project` equal to the record's
project. When it also carries `com.docker.compose.project.working_dir`, that
directory must resolve to the install directory or to the compose file's
directory: Compose records the first compose file's parent, which is
`<dir>/deploy` in a normal install, so both are accepted. A container with the
project label and no working-directory label is refused, because `down` selects
by project label and absent evidence is not evidence of ownership. An owned
volume carries the same project label, and its working-directory label is
checked the same way when it is present. Its labels are read again immediately
before it is removed.

A resource whose name looks like this install's, such as `marula_pgdata` or a
`marula-…` container, but whose label names another project or names none, is
refused. It is not deleted, and a plan that would delete it does not run.
Resources of another project are not named at all: they are not this install's
business and they are not touched.

There is no `docker system prune`, no `docker volume prune` and no
`docker compose down --volumes`. `down` passes `--remove-orphans` because an
orphan carries this project's label. It never passes `-v`.

### 4. Three reaches

The default removes the project's containers and network and keeps the volumes,
`marula.env`, the overlays, `VERSION`, the record and `backups/`. It prints
where they are and the line that starts the install again:
`marula install --dir <dir> --apply`.

`--purge` also removes the volumes whose labels match, the files the record
names, the earlier backups whose names this product writes, and `install.json`.
Files the record does not name are listed and left. The directory is removed
only when it ends up empty. A volume that holds stored objects is named as
outside the dump, because `marula.dump` does not contain it.

`--remove-images` removes only the image references the record pins, by digest.
It is off by default and independent of the reach. A build install pins none.

### 5. A purge is confirmed and backed up

An interactive `--purge` asks for the install directory's name or `delete`.
`--confirm <name>` is the scriptable form, and `--yes` remains the older one.
Without a confirmation the verb prints the plan, removes nothing and exits
non-zero. A piped run without either does not wait for input.

Before the first removal, a purge runs the documented `pg_dump` when Postgres
is running and copies `marula.env` beside the dump. The dump streams to a
private temporary file and is published only after the command exits zero. A
failed dump stops the run; `--no-backup` skips the dump and the copy. The dump is
a snapshot, so a write committed after it starts and before the services stop is
not in it. When the stack is down, the verb says no dump can be taken now and
requires `--no-backup`, unless its checkpoint names a backup an earlier run
already took, in which case it resumes from that backup. A run that can reach
Postgres always takes a fresh dump, because the checkpoint may predate writes.
The dump is written under `<dir>/backups/uninstall-<stamp>/`. The directory is
reserved exclusively before anything is written, and that one directory survives
the purge: a backup the same run deletes is not a backup. The receipt names it.

### 6. One operation at a time, and a receipt

The steps run in order and stop at the first failure, naming the step. A rerun
rebuilds the plan from what is there now, so it completes what the failed run
left. A checkpoint written beside the record lets a purge that failed after
`down` resume from the dump it already took. An install-scoped lock in the
temporary directory serializes two runs of the same install, so neither can
schedule the other's backup for deletion. The receipt lists what was removed,
what was kept and what a person must do. It goes to stdout, or to a new file
named by `--receipt`; an existing path is refused so a preview cannot replace an
install file. `--json` is one object after the outcome is known.

Exit codes follow the lifecycle verbs: `0` removed or planned, `1` a step
failed, `2` refused before removing, `3` a person is needed.

## Consequences

- The record gains no field: the project, the directory and the files are
  already there.
- A remove target that cannot act refuses rather than approximates.
- A stale volume that carries another project's label blocks a purge until a
  person resolves it, which is the intended trade.
- The pre-purge dump is the one thing a purge leaves behind. Deleting it is a
  deliberate act.
- The CLI and the app render one plan and one set of refusals.

## Alternatives

| Option | Why not |
|---|---|
| Add `remove` to `DeploymentTarget` | Every target would carry a partial implementation for a plan that is not an install. |
| Delete by project name alone | A name is not proof. Another stack can carry the same one. |
| Use `docker compose down --volumes` | It deletes every volume the file names, including one this install does not own, and it cannot prove the project. |
| Ask for the volume names | That is the Docker knowledge the installer exists to remove. |
| Take the pre-purge dump inside `backups/` and delete `backups/` | The purge would delete the backup it just took. |
| Refuse any unlabelled volume and stop the whole run | A foreign volume does not block removing the services. It blocks only the purge that would touch volumes. |

[#271]: https://github.com/MarulaHQ/marula-core/issues/271
