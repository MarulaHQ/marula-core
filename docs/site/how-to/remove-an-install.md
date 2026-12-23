---
description: "Remove a Marula install with the two reach levels: keep data and configuration for a reinstall, or purge volumes, files and backups after a typed confirmation."
---

# How to remove an install

> **Audience:** site operator — you own the host and have shell access or the installer app.

`marula uninstall` removes a recorded install without guessing which Docker
resources are yours. It prints a plan and removes nothing until `--apply`. The
Remove screen in the app shows the same ledger and asks for the same typed
confirmation before it deletes anything.

## Prerequisites

- The install directory holds `install.json`.
- Docker answers so the engine can prove which containers and volumes carry this
  install's Compose labels.
- For **Delete everything**, a current backup outside the install directory.
  See the [backup and restore runbook](../reference/backup-restore.md).

## Two reach levels

The default keeps your data so a later install can adopt it again:

```sh
marula uninstall --dir /srv/marula --apply
```

It removes the containers and network for the project the record names. It
keeps the named volumes, `marula.env`, the overlays, `VERSION`, `install.json`
and `backups/`, and tells you how to come back:

```sh
marula install --dir /srv/marula --apply
```

`--purge` deletes the volumes whose labels prove they belong to this install,
the files the record owns, earlier backups and `install.json`:

```sh
marula uninstall --dir /srv/marula --purge \
  --confirm marula --apply
```

`--remove-images` also removes the image references the record pins, by digest.
It is off by default and does nothing on a build install, which pins no images.
Add `--receipt <path>` to write the receipt to a new file. An existing path is
refused so the receipt cannot replace an install file.

A project network that another container still uses is left in place and named
in the receipt. Unknown files are listed and left where they are. The engine
removes resources one at a time after re-reading their labels. It never runs a
broad Docker prune.

## Confirmation and backup

A purge is severe. An interactive run prints the plan and asks for the install
directory's basename or `delete`. A script passes `--confirm <name>`. `--yes`
continues to work for older scripts. A non-interactive purge without either
removes nothing. The daemon is read again before the first removal, and a
changed plan stops for a fresh confirmation.

Before removing anything, a purge takes a `pg_dump` when Postgres is running and
copies `marula.env` beside it under `backups/uninstall-<stamp>/`. A failed dump
stops the run. When the stack is down, the command requires `--no-backup` to
skip the dump unless an earlier purge left its checkpoint. The purge leaves its
own backup directory in place so you can remove it later.

The dump covers the database, not the object store. If the install keeps
attachment bodies in a local volume, the plan says so. Copy that storage first
using the [backup runbook](../reference/backup-restore.md).

## In the installer app

Open the installer on the host and choose **Remove**. The screen draws two
radio cards, **Keep my data (default)** and **Delete everything**, plus an
optional control for removing pinned images.

The ledger lists every step the plan will take, what will be kept, what stays
for you, and the engine's notes. Delete everything adds a backup row and a
typed confirmation field. The destructive button stays disabled until the
typed name, full path or `delete` matches the engine's check.

Press **Remove Marula** or **Delete Marula and its data**. While the run is in
progress the controls are disabled and the planned steps are shown. After the
run the screen shows a receipt with what was removed, what was kept and what is
still yours to do, with controls to copy or save it. A failed step is named, and
the receipt lists what already ran. The keep-data receipt names the reinstall
line over the kept directory.

## What removing an install does not remove

The installer app, the desktop client and Docker remain installed. The desktop
client has its own removal path, described under [install the desktop
app](install-the-desktop-app.md). A Kubernetes or cloud release is removed by
the tool that owns it. `marula uninstall` refuses a record for another target
and names the owner.

## Remove the installer or the desktop app

Removing the installer is a separate act from removing an instance. The paths
below remove installer artifacts only; the one exception is `--purge --go` on
the release-bundle script, which first asks the engine to remove the instance
and leaves the installer files in place if that call fails. Without that flag,
none of them touches `~/marula`,
another install directory, its volumes or a running stack.

- **Linux, installer package.** `sudo apt remove marula-installer` or `sudo dnf
  remove marula-installer` removes the package, its desktop entry and its
  icons. `sudo apt purge marula-installer` also removes package configuration
  files. None of those commands removes `~/marula`, Docker volumes or the
  release bundle under `~/.local/share/marula`.
- **macOS, installer app.** `scripts/uninstall-installer.sh --app "/Applications/Marula Installer.app" --go`
  removes `Marula Installer.app` and lists and removes its installer-only
  app-support directory `~/Library/Application Support/org.marula.installer`.
  Dragging the app to the Trash removes the bundle alone and leaves that support
  directory for you to delete. Neither touches `~/marula` or Docker.
- **Windows, installer app.** Uninstall `Marula Installer` from Settings, Apps.
  Its NSIS uninstaller removes the app, its shortcuts and its registry entries.
  It does not remove `%USERPROFILE%\marula`, the release bundle under
  `%LOCALAPPDATA%\marula`, Docker Desktop or any volume. The Windows app has no
  "remove my instance" option; remove the instance with `marula uninstall`.
- **Release bundle, macOS and Linux.** `scripts/uninstall-installer.sh` prints
  its plan and removes nothing until `--go`. With `--go` it removes
  `~/.local/bin/marula` and the release bundle under `~/.local/share/marula`.
  `--purge --go` first runs `marula uninstall --dir <instance> --purge --apply`
  (default instance `~/marula`; override with `--instance`) and removes the
  installer files only if that command succeeds. The script refuses a path
  whose binary does not carry Marula's CLI marker or whose bundle does not hold
  `marula.release/1` directories, and it never calls Docker itself.
- **Desktop client.** On macOS and Linux, `scripts/uninstall-desktop.sh`
  prints its plan and removes nothing until `--go`. Its dry run lists the app
  bundle and, with `--purge`, the data-directory entries it would delete; `--go`
  removes the bundle and `--purge --go` also removes the data directory. On
  Linux a `deb` can also be removed with the package manager and an AppImage
  deleted directly; on Windows uninstall from Settings, Apps or with `msiexec
  /x <file>.msi`. [Install the desktop app](install-the-desktop-app.md#uninstall)
  lists each platform's path. The script checks `org.marula.desktop` before
  removing a bundle and never touches a server instance.

## Exit codes

- `0` — the plan was printed, or the removal completed.
- `1` — a step failed. The receipt names the step.
- `2` — refused before removing anything: no record, an unreadable record,
  ownership not proved, a missing compose file, another uninstall holding the
  lock, or a purge missing its backup or confirmation.
- `3` — a person is needed: a typed confirmation that did not match, or a plan
  that changed while it waited.

## Related

- [Repair an install](repair-an-install.md) and [change values in an
  install](reconfigure-an-install.md) cover the other maintenance acts.
- [Upgrade to the latest release](upgrade.md) covers changing the version.
