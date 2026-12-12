# The install lifecycle

Marula can install itself, update from a signed release, diagnose itself, repair a broken install and remove one in tiers. It cannot yet change one setting without walking the first-run wizard again (apart from `marula update --set NAME=value`); reconfigure is the act this page still plans. This page is the contract for the four acts, and for the record they read.

## Why the installer stops at apply

`marula install` plans and applies a stack. `marula update` verifies a signed manifest, backs the files up, applies the new release, runs the doctor and rolls the files back on failure. A rollback restores the files it backed up. If one cannot be restored, it stops, reports the error and leaves the backup in place, so a partial undo is never reported as complete. `marula doctor` says whether the result is healthy.

What none of them can do is answer "what is installed here, and what does it own". `marula.env`, `marula.restart.yml`, `marula.images.yml` and `VERSION` are written by different paths, and nothing records the set. So a deleted overlay, a stopped service, a changed URL or a volume left behind is a manual repair. Removal used to be a person reading Compose documentation and hoping they named the right volumes.

The cost is not one bad afternoon. It is that the installer is a front door with no exit, and every operator who needs to change a value or leave has to become a Docker operator first. [`uninstall.md`](uninstall.md) is the exit.

## The model

### One install record

`<dir>/install.json` records what the install is:

- `schema_version`
- profile, target and version
- image source and restart policy
- Compose project and the Compose file the install runs
- the files the install owns, each with a SHA-256

It carries no secret value, and it is owner-only (`0600` on Unix) for the same reason `marula.env` is. A hash can prove a file changed. It cannot reconstruct a deleted secret.

The record is written **after** the stack starts, as the last step of the plan, so a failed apply never leaves a record claiming a healthy install. An update writes it through the same plan and includes it in the update backup.

An install from an earlier release has no record. It is **adopted**: the CLI reads `marula.env` and `VERSION`, infers the profile and version, and writes the record as part of the next `install --apply`. It does not ask a separate confirmation question first. An env file with no shape marker cannot be told apart from a legacy demo, so the CLI refuses and asks for `--profile` rather than guessing. A demo marker and an all-in-one marker in the same file are refused for the same reason. An explicit adoption confirmation is planned for [#268](https://github.com/MarulaHQ/marula-core/issues/268).

### Four acts

**Update** reads a signed release, backs the install up, applies the new images
and version from the unpacked release directory (its compose files and its
`release.json` digests) through the same target, runs the doctor, and rolls the
files back when either step fails. It keeps the shape and every value. Changing
one value during an update is the existing exception: `marula update --set
NAME=value` changes it and keeps every other value. Changing a shape is
reconfigure, not update. A rollback restores the backed-up files. It stops at
the first file it cannot restore and reports that error, so a failed restore is
never presented as a completed undo. The backup directory is left in place.

**Repair** converges to the recorded install. It restores missing generated files, starts missing services and runs the doctor. [`repair.md`](repair.md) has the commands, the refusals and the exit codes. It does not change a value, rotate a secret, change the version or delete data. A file that drifted from the record is reported, not overwritten, unless the operator asks for that. A deleted `marula.env` is not repairable from the record: its secrets cannot be regenerated against an existing volume, so repair names the newest backup that can restore it and refuses without one.

**Reconfigure** changes recorded values through a reviewed diff. It validates against the descriptor, states what each change does and when it takes effect, backs up `marula.env`, applies, and runs the doctor. Values that only work on a new volume, and values whose rotation signs everyone out, are named before the write.

**Remove** has two reach levels. The default removes the services and network, and keeps the volumes, `marula.env`, overlays and backups. `--purge` also removes this install's volumes, owned files and backups. Images are a separate opt-in. Every resource is proved to belong to this install from its Compose labels. A broad prune is never used. [`uninstall.md`](uninstall.md) has the commands, the refusals and the receipt.

### One safety contract

Plan before act. Name every resource. Refuse when ownership is not proven. Offer a backup before a purge. Allow one operation at a time. Stop on failure and name the step. End with a receipt that lists what was removed and what was kept.

## The surfaces

### The app

The installer becomes an instance-first app. When an install exists, it opens on that install rather than the first-run wizard: version, profile, directory, health, services, **Open Marula**, and four actions.

The four acts share one review page: summary, **What changes**, **What stays**, **After this**, backup, one specific primary button. Reconfigure is a diff with effect badges (`restart`, `recreate`, `first boot`, `signs out`), not a second install. Remove is a page with two reach levels, an itemized ledger and a typed confirmation for the destructive one.

The full screen contract, states, copy and references are in [#283](https://github.com/MarulaHQ/marula-core/issues/283).

### The CLI

`marula status` becomes the first command. Every mutating verb plans by default and runs on `--apply`, and `--dry-run` is an alias. Human output uses one five-section grammar, plan and result go to stdout, progress goes to stderr, and `--json` is stable. `--purge` needs the directory typed interactively or `--confirm` in a script. Exit codes are `0` success, `1` failed, `2` refused before writing and `3` needs a person.

The full grammar and flags are in [#284](https://github.com/MarulaHQ/marula-core/issues/284).

## Signing posture

Code signing is deferred. The first desktop release ships unsigned with the warning documented in its release note and on the install page. Signing is added later without changing the install paths.
