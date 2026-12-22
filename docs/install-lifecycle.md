# The install lifecycle

Marula can install itself, update from a signed release, change a value through a reviewed diff, diagnose itself, repair a broken install and remove one in tiers. This page is the contract for the four acts, and for the record they read.

## Why the installer stops at apply

`marula install` plans and applies a stack. `marula update` verifies a signed manifest, backs the files up, applies the new release, runs the doctor and rolls the files back on failure. A rollback restores the files it backed up. If one cannot be restored, it stops, reports the error and leaves the backup in place, so a partial undo is never reported as complete. `marula doctor` says whether the result is healthy.

What none of them could do is answer "what is installed here, and what does it own". `marula.env`, `marula.restart.yml`, `marula.images.yml` and `VERSION` were written by different paths, and nothing recorded the set. So a deleted overlay, a stopped service, a changed URL or a volume left behind was a manual repair. Removal used to be a person reading Compose documentation and hoping they named the right volumes.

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

An install from an earlier release has no record. It is **adopted**: the CLI reads `marula.env` and `VERSION`, infers the profile and version, and writes the record as part of the next `install --apply`. It does not ask a separate confirmation question first. An env file with no shape marker cannot be told apart from a legacy demo, so the CLI refuses and asks for `--profile` rather than guessing. A demo marker and an all-in-one marker in the same file are refused for the same reason. The record's schema is what a rebuild reads. The adoption detection and refusal are covered by the `install::record` tests.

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

**Reconfigure** changes recorded values through a reviewed diff. It validates against the descriptor, states what each change does and when it takes effect, backs up `marula.env`, applies, and runs the doctor. Values that only work on a new volume, and values whose rotation signs everyone out, are named before the write. [`reconfigure.md`](reconfigure.md) has the diff, the four effect classes, the refusals and the exit codes.

**Remove** has two reach levels. The default removes the services and network, and keeps the volumes, `marula.env`, overlays and backups. `--purge` also removes this install's volumes, owned files and backups. Images are a separate opt-in. Every resource is proved to belong to this install from its Compose labels. A broad prune is never used. [`uninstall.md`](uninstall.md) has the commands, the refusals and the receipt.

### One safety contract

Plan before act. Name every resource. Refuse when ownership is not proven. Offer a backup before a purge. Allow one operation at a time, across the app, the terminal and any second installer window through an install-scoped lock. An apply checks the plan the operator reviewed and refuses if the install or its inputs changed instead of running a fresh plan. Stop on failure and name the step. End with a receipt that lists what was removed, what was left as residual, what was kept and what still needs a person.

## The surfaces

### The app

The installer becomes an instance-first app. When an install exists, it opens on that install rather than the first-run wizard: version, profile, directory, health, services, **Open Marula**, and four rows.

The shell is one window with a 232px rail and a main column capped at 960px. Installed, the rail lists **Overview**, **Update**, **Configure**, **Repair** and **Remove**. With no install it lists the existing five steps. Lifecycle sections do not show step numbers. The header is the section name at 22px, one sentence of consequence, and a status pill. The footer holds the safe action on the left and the primary on the right.

**Overview** is a status board. The identity card says `Marula 0.9.0 · split · /srv/marula`, a health pill, and the services the daemon reports. **Check again** runs the doctor and shows its result. **Open Marula** opens the product's URL. Below it, four one-line rows say what each action does and what it currently knows: for Update, `0.10.0 is available` or `current`. A small **Details** disclosure holds the record source, the Compose project and the service list. The home never writes.

**Update** shows the installed version, an arrow, and the new version. Advisories come first, most urgent first, above the versions. A check happens only after **Check for updates** is pressed: it reads the signed channel once and installs nothing. **What changes**, **What stays**, **After this** and the rollback sentence are on the page before any action. **Apply an unpacked release** takes the signed release document and the directory unpacked from the archive, verifies the signature before planning, shows the same review, and applies through the engine's own backup and rollback contract, with the doctor deciding whether it held. The CLI command stays available under **Apply from the terminal**. The app never fetches an opaque archive and runs it.

**Configure** reuses the settings screen seeded from the install's values: a search field, a **Changed only** switch, the shape picker, and every changed row marked with its effect class (`restart`, `recreate`, `first boot`, `signs out`). A secret reads `set`, `changed` or `unset` and never shows its value. **Review changes** builds the engine's diff; a shape change names what stops, what starts and that data does not move. **Apply changes** writes the reviewed diff, runs the doctor, and reports the steps that ran.

**Repair** puts the doctor result first, then the plan under **What repair will do** alongside what repair never touches. A drifted file is named in a card that offers Configure or Restore from backup rather than overwriting it; a missing `marula.env` is a blocking card naming the newest restorable backup. The action applies the same plan, reuses the progress view, and ends with "nothing to repair", a named failure, or the doctor's checks.

**Remove** is a page, not a dialog: two reach levels, the optional pinned-image removal, and the ledger the engine built (`What will be removed`, `What will be kept`, notes and what stays yours to do). Delete everything adds the backup row, the typed confirmation checked by the engine, and the only destructive button on the screen. After the run the receipt lists what was removed and what was kept, with anything still left for the person and copy and save controls; the keep-data receipt names the reinstatement line.

**The version guard.** The app compares its own core version and the record schema with what the install reports. When the app is older than the install, or the record schema is newer than it understands, a blocking card names the version to get and links this page. Status stays readable, Remove stays available unless the record itself cannot be parsed, and every write row says why it refuses instead of showing a disabled button with no explanation.

The screens draw loading, no install, an install that is healthy, an install that is not running, the older-app guard, update current, update available, a security advisory, a check that did not answer, repair running and removal running. A secret is never printed, a version and a path are printed exactly, and every status has a word as well as a colour.

### The CLI

`marula status` is the first command. It reads the record, asks Compose what runs, and compares that with the services the recorded shape expects. It never writes and never calls the network. Human output starts with the shared `Marula` header and `Health` line, uses fixed section names, and ends with the next command to run; plan and result go to stdout and progress goes to stderr. `--json` is stable, and every lifecycle verb accepts `--quiet`, `--verbose` and `--no-color`. `repair`, `reconfigure` and `uninstall` plan by default and run on `--apply`, with `--dry-run` as an alias; `update` requires an explicit `--check`, `--apply`, `--dry-run` or `--plan` mode and takes `--json` for checks, previews and applies. `--purge` needs the directory's basename typed interactively or `--confirm <name>` in a script. Exit codes are `0` success, `1` failed, `2` refused before writing and `3` needs a person, and `--help` documents them.

[`status.md`](status.md), [`repair.md`](repair.md), [`reconfigure.md`](reconfigure.md), [`uninstall.md`](uninstall.md) and [`update.md`](update.md) carry each verb's commands and refusals, and its JSON object.

## Signing posture

Code signing is deferred. The first desktop release ships unsigned with the warning documented in its release note and on the install page. Signing is added later without changing the install paths.
