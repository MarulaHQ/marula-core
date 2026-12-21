# Changing values in a live install

`marula reconfigure` changes recorded values through a reviewed diff. It reads
`marula.env`, works out the file an install would write for the shape and values
you ask for, and prints every row that differs: added, gone, or something else.
Every changed row
carries the descriptor's consequence and one new fact: when the change takes
effect. It writes nothing until `--apply`.

```sh
marula reconfigure --dir /srv/marula --set MARULA_HTTP_PORT=8090
marula reconfigure --dir /srv/marula --set MARULA_HTTP_PORT=8090 --apply
marula reconfigure --dir /srv/marula --profile all-in-one --apply
```

## The diff

One row per value that moves. `~` is a changed value, `+` an added one and `-`
a removed one:

```text
What changes
  ~ MARULA_HTTP_PORT   8080 -> 8090  [recreate]
      The host port the API answers on. Changing it recreates core-api, frees
      the old port, and leaves every link and proxy that still names the old
      one pointing at nothing until they are moved too.
  services recreated: core-api
  note: PUBLIC_BASE_URL still names port 8080, which this plan frees. Move it
        to the new port as well, or every link Marula builds points at a
        closed port.
```

A secret row says `changed (value hidden)` and prints the mask on both sides of
the JSON. Neither the old nor the new value appears in the diff, the JSON, the
log or an error message.

Below the rows the plan names the services the change moves: restarted,
recreated, added or removed. A shape change renames the set, so the row that
matters is often `services removed: worker`.

## When a change takes effect

The class is data in the descriptor (`params.*.effect`), not a sentence a
handler writes, and `marula deploy describe --json` publishes it. The descriptor
check refuses a classification that contradicts the lever.

| Class | What it means |
|---|---|
| `restart` | The long-running services read the value when they start again. |
| `recreate` | A container's shape changes, or the profile does: Compose recreates what it has to. A published port and `MARULA_ALL_IN_ONE` are here. |
| `first boot` | Only a new volume sees it. `POSTGRES_PASSWORD` is the one value, because initdb consumes it once and never again. |
| `signs out` | Live state is invalidated. The key that signs tokens and the key that seals integration secrets are here, and so is the object store's cluster secret, which every node has to agree on. |

## What `--apply` does

1. Takes an exclusive lock on `marula.reconfigure.lock` beside the install, so
   two applies cannot race one file. The lock is the operating system's: a second
   run is refused while the first holds it, and the kernel releases it when the
   process exits, so a crash never blocks the next apply and no stale marker has
   to be removed by hand. The file itself stays, because two runs locking
   different files of the same name would not exclude each other. Then it refuses
   if `marula.env`, `install.json`, or a generated override the plan would
   rewrite (`marula.restart.yml`, `marula.images.yml`) changed since the plan was
   built: the diff you read described a file that no longer exists, so the apply
   stops before writing.

   That check covers one invocation: `--apply` builds the plan, prints it and
   writes it in one process, and an edit between the print and the write stops
   the run. A separate preview followed by a separate `--apply` builds a fresh
   diff, so read that diff before the second command. The apply prints the diff
   it is about to write before it writes anything, but it does not prompt: stop
   the process if the printed rows are not the ones you reviewed. Binding an
   apply to an earlier preview would need a stored plan file and is not what this
   verb does.
2. Rechecks the data volume when the change moves `POSTGRES_PASSWORD`, because a
   stack that started since the plan may have initialised one. The probe runs
   under the lock, after both file checks and immediately before the backup, so
   nothing this verb controls can move between the answer and the write. A direct
   `docker compose up` or a parallel `marula install --apply` takes no such lock.
   The plan says so, and that window is why the check refuses on anything but a
   confirmed absence. Then it copies
   `marula.env` to `backups/reconfigure-<stamp>/`. A shape change also
   saves `marula.restart.yml` and, on a registry install, `marula.images.yml`,
   because the new shape names a different set of services. A file the record
   does not own is not edited.
3. Writes the file. It is owner-only (`0600`) and replaced atomically, like
   every file this installer writes.
4. Stops the service a shape change would leave holding a port: the split
   `worker` before all-in-one takes 8082, the all-in-one API before the split
   worker takes it. It removes the containers the old service set started and the
   new one does not, by name: that list is the difference between the two service
   sets, so a split install whose URLs move back to direct Postgres retires
   PgBouncer without changing shape. The edge proxy is outside the list. Then it
   runs `docker compose up -d --wait` for the new service list and returns only
   when every healthcheck passes. On a pooled install that changes either
   database password, it renders the pooler's auth file and restarts PgBouncer
   before that start, because a pooled client's healthcheck dials the pooler and
   the pooler keeps the credentials it loaded at restart until then. It never passes `--remove-orphans`: an
   operator's edge overlay runs in the same Compose project, and its proxy is an
   orphan to this file set.
5. Verifies the stack before publishing the record. The new record is written
   beside the pending marker as `reconfigure.pending.json`, the doctor reads the
   shape and values it names, and only a passing run renames it over
   `install.json`. The record names the install that exists, so `marula repair`
   and every other reader keep seeing the previous install until the new one is
   proved. A failed readback leaves that record untouched. The run is not
   complete until the doctor passes: the `reconfigure.pending` marker is written
   before the first file and removed only after the record is published, so a run
   that stops before verification leaves an install the next `--apply` finishes
   checking. That later run verifies the stack under the lock even when it has no
   value to write. It does not print `nothing to change` and exit zero over a
   check nobody made. A run that stopped at a container step writes the services
   that step touched into the marker. The next `--apply` runs with no value to
   write, recreates exactly those services from the values on disk, then clears
   the marker once the doctor passes, so the recovery the failure message names
   is the command it runs. A marker from a build that did not record its services
   cannot prove which containers to reconcile, so that case keeps the refusal and
   names the install convergence instead.

A failed step names itself and the copy in `backups/` stays. What happens to the
file, and what the exit code says, depends on how far the run got.

- A failure before any container step is exit `1`. The old file is back and no
  service was touched, so the install still runs the values it had.
- A failure at or after a stop or a start is exit `3`. Compose may have recreated
  a container before a healthcheck said no, so the stack can be running a mix.
  The old file is restored, the marker records the services the failed start
  touched, and the message names the commands that converge the stack: another
  `marula reconfigure --apply`, which recreates them from the values on disk, or
  `marula install --dir <dir> --compose-file <recorded> --profile <recorded>
  --apply`, which starts the recorded shape and clears the marker. It does not
  claim an undo the services may not have performed.
- A failure after `MARULA_APP_PASSWORD` or `POSTGRES_PASSWORD` reached the
  database is also exit `3`, and the new file stays. The app-role one-shot and
  initdb commit a credential no file can take back, so putting the old file there
  would leave the install holding a password the database no longer accepts.
- A run whose writes and start succeeded but whose stack read or doctor failed is
  exit `3` with the new `marula.env`, `reconfigure.pending` and
  `reconfigure.pending.json` in place, and `install.json` still naming the
  previous install. The values are the ones the install should run. What is
  missing is the check that says so, and the next `--apply` makes it and
  publishes the record.

## A profile change

`--profile <shape>` moves the install between `split`, `all-in-one` and `demo`.
The shape's presets are rebuilt from the new profile rather than carried, and the
plan names them. Split to all-in-one stops the worker. All-in-one to split stops
the API before the worker starts. No volume is touched either way: `marula_pgdata`
keeps its data and the password it was initialised with.

A shape the host cannot carry is refused with the floors it misses. `--allow-unfit`
plans it anyway, for a developer install, and the plan names what is short. That
waiver covers the doctor's host-floors check for the apply and for a later run
that resumes its verification. Service readiness and every other check still
gate the result.

`MARULA_ALL_IN_ONE` and `MARULA_DEMO_MODE` are the shape selectors, and `--set`
cannot change them: the compose files, the services and the volumes move with the
shape, so `--profile` is the only way in.

A registry install pins one digest per service it starts. A shape that adds a
service the install has no digest for is refused before anything is written,
because starting it would build an image on a host meant to run signed ones. Its
`marula.images.yml` must still match the record on any apply: a missing or
edited pin file is refused rather than letting Compose fall back to the base
build definitions, and a registry install cannot move to the demo shape, whose
seeder has no published image and is built from a source checkout.

A value the selected shape's overlay hard-codes is refused as well. The
all-in-one overlay writes its own cadence block (including `QUEUE_IDLE_MS`) and
database URLs. The demo overlay writes `CORS_ORIGIN`, the embedding tier and its
database URLs. The service environment wins over `marula.env`, so a written
value would never be read.

The demo shape is the exception to the published ports. Its overlay pins the API
and web ports with `DEMO_API_PORT` and `DEMO_WEB_PORT`, so a `--set` of
`MARULA_HTTP_PORT` or `MARULA_WEB_PORT` on a demo is refused rather than written
as a value nothing reads.

## The published ports

`MARULA_HTTP_PORT` and `MARULA_WEB_PORT` move the host side of the API and web
containers. Both keep listening on 8080 and 3000 inside. Two clients do not
follow the value on their own, and the diff says so:

- `CORS_ORIGIN` is the browser origin the API accepts. A web port on a new
  origin is a different origin, so `--set CORS_ORIGIN=http://localhost:<port>`
  belongs in the same change.
- The web client's API address is compiled into its bundle at build time
  (`NEXT_PUBLIC_API_URL`). Moving the API port needs that image rebuilt for the
  new address, or a proxy on the old one.

A port lever is only written when the compose file the record names reads it.
An install from an earlier release pins `8080:8080` as a literal, so the plan
refuses and says to update rather than reporting a move the file does not make.
The shipped file also passes `PUBLIC_BASE_URL` and `WEB_BASE_URL` to the API, so
a URL change reaches the container that builds links and SSO callbacks from
them. A recorded file that does not pass them is refused for the same reason.

## When it refuses

It stops before writing, with exit code `2`, in these cases.

- There is no `install.json`, or the directory is not the one the record names.
- `marula.env` is missing. A deleted file is restored, not recreated, because
  its secrets cannot be invented against a volume that already holds one.
- The compose file or a file the shape needs is not there.
- `--set` names a lever this build does not publish. It is not `NAME=value`, or
  it pastes a value with a URL delimiter into a database password.
- `--set` gives a lever with a closed vocabulary a value outside it. `OBJECT_STORE`
  takes `local` or `s3`, `EMAIL_TRANSPORT` takes `none`, `smtp`, `postmark` or
  `ses` (in any spelling, because the worker lowercases it), and the embedding and
  retrieval levers publish their own sets. A value a carried install already holds
  is kept as it is: this check is for what the operator types.
- `--set` gives a typed lever a value its process cannot parse. An integer lever
  takes a whole number, a boolean takes `1`, `0`, `true` or `false`, a URL takes a
  scheme and a host, and a port lever takes `1` to `65535`. The plan is refused
  here, before anything is written, instead of failing at a container step that
  has already touched the stack.
- `--set` names a lever the selected shape's overlay hard-codes, such as
  `QUEUE_IDLE_MS` on all-in-one or `CORS_ORIGIN` on demo. The service environment
  wins over `marula.env`, so the written value would never be read.
- The install is a registry one and the apply would rely on a `marula.images.yml`
  that is missing or no longer matches the record, or the move is to the demo
  shape, whose seeder is built from sources a release archive does not carry.
- A required secret is set to an empty value. An empty signing key or an empty
  database password is not a value this verb writes.
- The change is `POSTGRES_PASSWORD` and `marula_pgdata` already exists. Postgres
  applied the password when it initialised the volume and never applies another
  one, so writing it would report a rotation the database rejects. The owner
  password changes with a new volume, or by the rotation in `deploy/README.md`.
  Docker not answering whether the volume exists is refused for the same reason:
  silence is not an absence.
- A required secret is missing from `marula.env`. Reconfigure never generates a
  value here. A new signing key signs everyone out, and a new owner password is
  one the volume does not hold.
- `marula.env` changed between the plan and the apply, or another reconfigure
  holds the install.
- A port lever is set and the compose file the record names does not read it.
- `PUBLIC_BASE_URL` or `WEB_BASE_URL` changes and the compose file the record
  names does not pass that variable to the API. The shipped file passes both.
  An install from an older release carries a file that does not, so the edit is
  refused rather than reported as one the container applies.

## What it will not do

Migrate data between shapes, change the version (`marula update`), delete data,
or edit a file the record does not own. Values the plan does not name are kept
byte for byte.

## Output and exit codes

Human output starts with the shared `Marula` header and `Health` line, uses
`What changes`, `What stays` and `After this` in that order, and ends with the
next command to run. `--plan` prints the numbered steps and the plan's notes
without the surrounding prose. `--quiet` drops progress lines, `--verbose` adds
each step's descriptor field and the record path, and `--no-color` turns colour
off. `--json` prints exactly one object after the outcome is known, carrying
`schema`, `installed`, `target`, `profile`, `changes`, `services`, `plan`,
`keeps`, `manual`, `notes`, `applied`, `doctor` and `error`. The notes are the
same safety sentences the human preview prints. Progress text stays off stdout,
so the stream is always one valid document.

The suggested `--apply` command repeats your `--set` flags, with the directory and
every path shell-quoted so a directory with a space stays one argument. A value
that is a credential, or that carries one inside it, prints as `…`: replace that
with the value yourself, because reconfigure never puts a credential in a command
line. The same holds for a password in a URL's userinfo,
`https://alice:secret@example.com`: the preview and the JSON show `****` there, and
the suggested command prints `…`.

Exit codes follow the lifecycle verbs:

- `0` — nothing to change and no verification is pending, or the values were
  applied and the doctor passed (including a resumed check over an install that
  needed no new value).
- `1` — a file step failed before any container step ran, and the old file is
  back in place.
- `2` — refused before writing, including another reconfigure holding the lock.
- `3` — a person is needed: a doctor check still fails, a service is not running,
  a container step had run (or failed) when the run stopped and the recovery could
  not reconcile it, a credential reached the database, or the live published ports
  do not match the recorded values.
