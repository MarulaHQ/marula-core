---
description: "Change values in a running Marula install through the engine's reviewed diff, with effect classes, secret masking and a backup before the write."
---

# How to change values in an install

> **Audience:** site operator — you own the host and have shell access or the installer app.

`marula reconfigure` changes recorded values in a live install through a
reviewed diff. It reads `marula.env`, plans the file the new values need, and
prints every added, changed or removed row with the effect of the change. It
writes nothing until `--apply`. The Configure screen in the app shows the same
diff before you apply it.

## Prerequisites

- The install directory holds `install.json` and `marula.env`.
- The compose file and any shape overlay the record names are present.
- For a shape change, take a backup of the database and `marula.env`. No volume
  is moved between shapes.

## Preview and apply

```sh
marula reconfigure --dir /srv/marula --set MARULA_HTTP_PORT=8090
marula reconfigure --dir /srv/marula --set MARULA_HTTP_PORT=8090 --apply
marula reconfigure --dir /srv/marula --profile all-in-one
marula reconfigure --dir /srv/marula --profile all-in-one --apply
```

Each changed row carries the descriptor's consequence and its effect class:

| Class | What it means |
|---|---|
| `restart` | The long-running services read the value when they start again. |
| `recreate` | A published port or the profile changes the container shape, so Compose recreates what it must. |
| `first boot` | Only a new volume sees it. `POSTGRES_PASSWORD` is the one value, because initdb consumes it once. |
| `signs out` | Live state is invalidated: sessions or a cluster secret are signed out or must restart together. |

A secret row reads `set`, `changed` or `unset`. The value never appears in the
diff, JSON output, log or error message. `POSTGRES_PASSWORD` is refused on an
install whose data volume already exists, because writing it would report a
rotation the database never applies. A required secret missing from `marula.env`
is refused rather than generated.

## Moving the shape

`--profile <shape>` moves between `split`, `all-in-one` and `demo`. A split
install stops the worker when it moves to all-in-one, and the reverse stops the
API before the worker starts. No volume is touched, so the data stays where it
is. A shape the host cannot carry is refused with the floors it misses.
`--allow-unfit` plans it anyway for a developer install and names the shortfall.

A registry install must pin a digest for every service a shape starts, and it
cannot move to the demo shape. A value the new shape's overlay hard-codes is
refused rather than written where compose would ignore it.

## Changing a published port

`MARULA_HTTP_PORT` and `MARULA_WEB_PORT` move the host side of the API and web
containers. They keep listening on 8080 and 3000 inside. Two clients
do not follow the new port: update `CORS_ORIGIN` to the new browser origin, and
remember that the web bundle's API address is compiled in at build time. Keep
a proxy on the old address or rebuild the web image for the new one. The plan's
notes name the other URL setting when the diff frees a port another value still
names.

## In the installer app

Open the installer on the host and choose **Configure**. The settings list is
seeded from the install's values, with a search field and a **Changed only**
switch. Each changed row is marked with its effect class, and secret rows show
`set`, `changed` or `unset` rather than a value.

**Review changes** builds the engine's diff. A shape change gets its own card
naming what stops, what starts and that data does not move. **Apply changes**
writes the reviewed diff, runs the doctor and reports the steps that ran.
Before writing, reconfigure copies `marula.env` to
`backups/reconfigure-<stamp>/`. A shape change also saves the overlays it
replaces. The Configure controls and the other actions are disabled while the
plan or apply is running.

## When it refuses

Reconfigure stops before writing with exit code `2` when the record or
`marula.env` is missing, the directory does not match the record, the compose
file or a shape overlay is absent, a lever name is unknown, a value is outside
its closed set or cannot be parsed, or the requested change relies on a file
that is missing. It also refuses a port lever the compose file does not read and
a URL lever the compose file does not pass to the API.

A failure after a container step exits `3` and records the services the failed
start touched, so the next `marula reconfigure --apply` or install convergence
can finish the job. `--plan` prints the numbered steps without surrounding
prose. `--json` prints one object after the outcome is known.

## Exit codes

- `0` — the diff was printed, the no-change check passed, or the apply completed.
- `1` — the apply failed before touching a container.
- `2` — refused before writing.
- `3` — the apply ran but a person is needed to converge or verify the stack.

## Related

- [Repair an install](repair-an-install.md) restores missing generated files and
  starts stopped services.
- [Upgrade to the latest release](upgrade.md) changes the version.
- [Remove an install](remove-an-install.md) stops the stack or deletes its data.
