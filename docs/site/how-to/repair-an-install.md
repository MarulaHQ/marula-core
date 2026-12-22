---
description: "Repair a Marula install: restore generated files, start stopped services, handle drift and a missing env file, and verify with the doctor."
---

# How to repair an install

> **Audience:** site operator — you own the host and have shell access or the installer app.

`marula repair` converges a recorded install back to what `install.json`
describes. It restores generated files the record can rebuild, starts services
that are down, and runs the doctor. It prints its plan first and writes nothing
until `--apply`. The Repair screen in the app runs the same plan.

## Prerequisites

- The install directory holds `install.json` and `marula.env`.
- Docker answers on the host. If the daemon is down, `marula status` reports
  `not running`, and repair cannot start services until the daemon returns.
- For restoring a drifted file, a backup directory under `backups/` that
  matches the record.

## Read the plan, then apply

```sh
marula repair --dir /srv/marula
marula repair --dir /srv/marula --apply
```

The plan lists the generated files it will write, the containers it will start
or restart, and the reason for each step. `--plan` prints only the numbered
steps, and `--json` prints one object for scripts. A preview with nothing to fix
prints `nothing to repair` and exits zero. An apply with nothing to fix still
runs the doctor, because a previous run may have ended on a failing check.

The plan does not change a value, rotate a secret, change the version or delete
data. Check [`marula status`](../../status.md) first if you only want to know
whether anything is wrong.

## Drift and missing files

Repair rebuilds a missing `marula.restart.yml`, `marula.images.yml` or
`VERSION` when the record holds enough to reconstruct it. A file whose hash
differs from the record has drifted. Repair names it and leaves it alone,
because the edit may be yours.

To overwrite drift from a backup, choose the backup directory named by repair
and confirm the restore:

```sh
marula repair --dir /srv/marula --restore-files \
  --from /srv/marula/backups/0.9.0-20261212T000000Z --apply
```

An interactive restore asks for the directory's name. Scripts pass `--yes`.
Repair copies the current files into a new `backups/repair-<stamp>/` directory
first, and refuses a backup whose files do not match the record. A restore that
stops before the stack is verified leaves `marula.restore-pending`; the next
repair starts the stack and verifies it.

## A missing marula.env

Repair does not recreate `marula.env`. Its secrets were initialised against the
existing database volume, so a new file would hold a password the volume does
not accept. Repair refuses before writing and names the newest backup that can
restore the file. Restore that backup with `--restore-files --from <backup>`.
When no backup holds the recorded bytes, decide what to do with the volume and
reinstall; [backup and restore](../reference/backup-restore.md) explains what
to copy first.

## In the installer app

Open the installer on the host with the install. The Overview identifies the
install, and **Repair** runs the same doctor and plan:

1. The doctor result appears first, with each check's pass or fail and its
   sentence.
2. **What repair will do** lists the plan. A drifted file appears in its own
   card, with **Configure a value** and **Restore from backup** actions instead
   of a silent overwrite.
3. A missing `marula.env` is a blocking card that names the newest restorable
   backup. The Repair button is unavailable while that card is shown.
4. Press **Repair** to apply the plan. The screen disables the other actions
   while it runs, then shows the steps that ran and the doctor result. A refusal
   or failure names its message instead of reporting success.

The app sends no write until you press Repair, and the same version guard that
protects Configure refuses the action when the app is older than the install.

## When to use another verb

Use [reconfigure an install](reconfigure-an-install.md) to change a value, and
[upgrade to the latest release](upgrade.md) to change the version. Use
[remove an install](remove-an-install.md) to stop and remove the stack or delete
its data. A host below a shape's floors can pass `--allow-unfit` to repair and
the doctor; it reports the floors as waived rather than failing on them, while
failed files and services still stop the run.

## Exit codes

- `0` — repaired, or nothing to repair.
- `1` — the plan ran and a step failed, or the doctor could not be read.
- `2` — refused before writing.
- `3` — the plan ran but a person is needed, such as a doctor check that still
  fails, a stored service that is not running, or a backup that could not be
  taken.
