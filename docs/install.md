# Install Marula on a machine

This page takes a release bundle to a running stack on a server. The short way
is one line; the rest of the page is the same install by hand, then the eight
secrets, the shapes, upgrades and backups.

## One line

On Linux or Apple silicon:

```sh
curl -fsSL https://getmarula.com/install/latest/linux | sh
```

That is `scripts/release/bootstrap-install.sh`, attached to releases from 0.6.1.
It works out your platform, downloads that archive, verifies the signature over
its checksum list, verifies the archive, unpacks it, and runs the bundle's
`./install.sh`. With no arguments that means the wizard, into `~/marula`.

Downloading it to a file first is safer, and it is the form to use whenever you
want to pass anything through:

```sh
T=$(mktemp)
curl -fsSL https://getmarula.com/install/latest/linux -o "$T" && sh "$T"
```

A pipe cannot report a failed download. On a 404, `curl -f` exits non-zero, `sh`
receives nothing, and the pipeline still exits 0, so the command says it worked
having done nothing. Writing to a file first makes the failed download stop the
command instead. Why `mktemp` and not a fixed name: on a shared machine a
predictable path is a file somebody else can leave behind.

```sh
# a server: print the plan, then apply
sh "$T" --dir /srv/marula
sh "$T" --dir /srv/marula --apply
# a specific version, or the air-gapped bundle
sh "$T" --version 0.6.2
sh "$T" --offline
```

The arguments go straight through to the bundle's installer (`--dir`, `--apply`,
anything else; a `--` before them also works).

### Pin a version

`https://getmarula.com/install/v0.6.2/linux` installs 0.6.2: the script installs
the release it was served from. `--version X.Y.Z` overrides it (`-Version` on
PowerShell, or `MARULA_VERSION` for either).

0.6.1 carries a script that still installs the newest release, so a pinned URL
for that tag does not pin.

**Where trust comes from.** The script has no signature of its own: it arrives
over HTTPS, from `getmarula.com` and then from GitHub. `getmarula.com` is ours,
and it redirects rather than verifies, so both hops count: either could change
what arrives. What the script then does is different: it checks the *archive*
against a signature from the release key, and that key is pinned inside the
script. Replacing the script would also replace the key, which is why the honest
statement is "trusted as a download from this repository, and it verifies what it
fetches". Read it before you run it:
[`scripts/release/bootstrap-install.sh`](../scripts/release/bootstrap-install.sh).

It needs `curl`, `tar` and `ssh-keygen`, plus `zstd` for an air-gapped bundle.
It refuses to install when it cannot check the signature, because a missing tool
is not a reason to trust a download. The bundle it unpacks stays on the machine
under `~/.local/share/marula` (`MARULA_BUNDLE_DIR` overrides the parent), and the
script prints two paths: where the bundle was kept, and the release directory
inside it. The release directory is the one this page means by "the unpacked
release directory" — it holds `marula`, `deploy/` and `release.json`. An
air-gapped bundle nests it one level deeper, which is why the script prints it
rather than leaving you to guess.

### Windows

```powershell
irm https://getmarula.com/install/latest/windows | iex
```

That is `scripts/release/bootstrap-install.ps1`, attached to releases beside
`install.sh`, and it does the same work in the same order: resolve the newest
release, download `marula-<version>-windows-x64.tar.gz` with its signed checksum
list, verify the signature against the same pinned key, verify the archive,
unpack it, and hand over to the bundle's installer. With no arguments it opens
the wizard and installs into `%USERPROFILE%\marula`.

`iex` cannot carry arguments, so anything beyond the one-liner is the scriptblock
form, and the flags are the installer's own:

```powershell
$url = 'https://getmarula.com/install/latest/windows'
& ([scriptblock]::Create((irm $url))) -Version 0.6.2 -Dir C:\srv\marula -Apply
```

`-Version` takes `0.6.2` or `v0.6.2`. `-Offline` is refused, because the
air-gapped bundle is published for Linux only. `-Dir` names the install
directory, and every other flag goes to `marula.exe install`: it can be written
the PowerShell way (`-Apply`, `-NoOpen`) or the way the CLI documents it
(`--apply`, `--no-open`), and both arrive as the flag the CLI knows.

It is run with PowerShell 7. `ssh-keygen` comes from the OpenSSH client that
Windows 10 1809 and later ship, but that client is **7.7p1, which is too old**:
signing verification arrived with `-Y verify` in OpenSSH 8.1. The script probes for
the option before it downloads anything and tells you to upgrade rather than
reporting a signature mismatch. `tar.exe` comes from Windows 10 1803 and later.
Without either it stops rather than installing something it could not check. The
bundle stays under `%LOCALAPPDATA%\marula` (`MARULA_BUNDLE_DIR` overrides the
parent), and it prints the bundle path and the release directory, as the shell
script does.

The bundle's `install.sh` is POSIX and cannot run here, so the script makes its
checks itself: every file in the unpacked tree is recomputed against the tree's
own `SHA256SUMS`, `docker` and `docker compose` have to answer, and then it runs
`marula.exe install` with the bundle's compose file and wizard front end, adding
`--images registry` because an archive carries published digests and no sources.

**What is tested, and what is not.** The script was run under PowerShell 7 on
Linux against a release fixture served locally over HTTP. That covered the
newest-release resolution, a pinned version, a `v`-prefixed version, a relative
`-Dir`, a tampered archive, a signed list that does not name the asset, a tree
that disagrees with its own `SHA256SUMS`, and refusals for a missing
`ssh-keygen`, a missing `tar`, missing Docker and a non-zero installer exit. The
shipped file, with the real pinned key, refused a fixture signed by a different
key. **The install has not been run on Windows.** Docker Desktop, the
`docker compose` check and `marula.exe install` were exercised only through a
stand-in CLI and a fake `marula.exe`, and PowerShell 5.1, which ships with
Windows, has not been run at all.

### By hand

Prefer the archive? Each online platform build has one, with its own signed
checksum list. The air-gapped bundles are listed in the combined `SHA256SUMS`.

| Platform | Archive | Install |
|---|---|---|
| Linux x86_64 | `marula-<version>-linux-x64.tar.gz` | `./install.sh` |
| Linux arm64 | `marula-<version>-linux-arm64.tar.gz` | `./install.sh` |
| macOS, Apple silicon | `marula-<version>-macos-arm64.tar.gz` | `./install.sh` |
| Windows x86_64 | `marula-<version>-windows-x64.tar.gz` | `.\marula.exe install --compose-file deploy\docker-compose.yml --ui-dir apps\installer\dist --images registry` |
| Linux x86_64, no network | `marula-<version>-offline-linux-x64.tar.zst` | `./install-offline.sh` |
| Linux arm64, no network | `marula-<version>-offline-linux-arm64.tar.zst` | `./install-offline.sh` |

Unpack with `tar -xzf` (`tar --zstd -xf` for an air-gapped bundle), enter the
directory it makes, and run the command. Check the download first, naming the
list for your platform: `sha256sum -c SHA256SUMS-linux-x64` (or
`SHA256SUMS-linux-arm64`), `shasum -a 256 -c SHA256SUMS-macos-arm64` on macOS.
An air-gapped archive is listed in the combined `SHA256SUMS`, next to archives you
may not have downloaded, so check its one line rather than the whole list:

```sh
grep 'offline-linux-x64' SHA256SUMS | sha256sum -c -
```

The air-gapped path is exercised on every release, not just documented. The
`offline` job in `.github/workflows/install-e2e.yml` downloads the Linux x64
archive, checks its one line in the combined `SHA256SUMS`, verifies the
signature over that list, unpacks it and runs `install-offline.sh` on a runner.
Run it by hand from the Actions tab (Install E2E, then `workflow_dispatch` with
the version) to check any published release. The runner keeps its network, so
the job does not claim the host was disconnected. It asserts what belongs to the
bundle: after the load, every image `images.list` names is in the local store;
the stack that starts resolves only to those images; and the daemon's own image
events, watched from before the install to a marker emitted just after `/readyz`
answered, contain no pull. A bundle that left an image out fails the job and
names the image. A host with no route at all is the one case the job cannot
stage, and the bundle carries nothing that would behave differently there.

An archive names the images it carries by tag, not by digest. A digest does not
survive the trip through a tar: `docker load` restores a tag and drops the repo
digest on the overlay2 driver, which is what most hosts and CI use, and an image
saved under a digest reference comes back with no name at all. The tag is the one
name that survives, so that is what the archive's compose file and `images.list`
carry. A service the archive does not carry keeps the digest the release wrote,
so turning on a profile the archive was not built for still runs pinned bytes.

Two lists are involved, and they are not the same check. The release key signs the
release's `SHA256SUMS`, which names the compressed archive; that is the signature
to verify before you trust anything inside it (`ssh-keygen -Y verify … -s
SHA256SUMS.sig < SHA256SUMS`). The archive then carries its own `SHA256SUMS`, over
`images.tar` and the compose file, and `install-offline.sh` checks it. That inner
list is not itself signed. It is covered because it travels inside the archive the
key signed, and verifying the signature against it would be verifying the wrong
file.

The archive carries the images its build selected, which is the base file and the
pooler profile, so turning on a compose profile whose image is not among them
needs a registry.

The Windows archive carries no front door it can run: the bundle's `install.sh`
is POSIX, and neither WSL nor Git Bash is a supported path to it. Two ways in,
and neither is `./install.sh`:

- `install.ps1`, from the release page, which does the download checks itself.
  [Windows](#windows) above is that path.
- Or the CLI's installer directly, from the unpacked directory:

  ```powershell
  .\marula.exe install --compose-file deploy\docker-compose.yml `
    --ui-dir apps\installer\dist --dir C:\srv\marula --images registry
  ```

  That skips the two checks `install.ps1` makes before it: the tree against its
  own `SHA256SUMS`, and the `docker compose` plugin answering. `--images
  registry` is not optional for a bundle, which carries published digests and no
  sources. `Get-FileHash -Algorithm SHA256` is the download check on Windows;
  compare it with the line in `SHA256SUMS-windows-x64` that names the archive.

## What you need

- A Linux host, x86_64 or arm64. macOS on Apple silicon runs the stack too, and
  the release publishes a `macos-arm64` bundle for it. Windows x64 is the newest
  of the three: the front door is `install.ps1`, and the install behind it has
  not been measured on Docker Desktop yet.
- Docker with Compose 2.24 or newer. `docker compose version` prints what you
  have. The installer checks that the Compose plugin answers, not which version
  it is. The registry override uses Compose's `!reset` key to remove the base
  file's build instructions, and Compose older than 2.24 refuses the file with
  an unknown-tag error rather than building. The troubleshooting table at the
  end names it.
- A budget for the whole box, not one process: four cores, 8 GB of memory and
  40 GB of free disk for the default shape, or 30 GB of disk on `all-in-one`.
  The largest line in that budget is the shipped embedding model, which the
  `ai` compose profile runs, plus room for Postgres and the object store. Leave
  `ai` off and the install has headroom to spare.
- These ports free on the host. The base compose file publishes every one of
  them, and the interface depends on the port: 3000, 8080, 8082 and 15432 on
  every interface, 16379 on loopback only.
  - `3000`: the workspace and the client portal. `MARULA_WEB_PORT` moves the
    host side.
  - `8080`: the API and its `/docs` reference. `MARULA_HTTP_PORT` moves the
    host side.
  - `8082`: the worker's health endpoint. `split` and `demo` serve it from the
    worker container, and `all-in-one` serves it from the API process.
  - `15432`: Postgres, published for local tooling. The application reaches
    Postgres by service name on the internal network and does not need this
    port. Because the base file maps it on every interface, it is a database
    reachable from anywhere that can reach the host. The `edge` profile is the
    supported way to remove that mapping.
  - `16379`: Valkey, mapped to `127.0.0.1`, so only the host can reach it. It is
    there to inspect the cache, not to serve anything.
- No account, licence key or hosted service. Docker Hardened Images are free
  and pull without a login. If a pull ever asks for credentials, `docker login
  dhi.io` with a free Docker account is all it takes.

## Install

### 1. Download the archive and its checksum list

Both files come from the [Releases
page](https://github.com/MarulaHQ/marula-core/releases). Pick the pair that
matches the machine:

| Platform | Archive | Checksum list |
|---|---|---|
| Linux x86_64 | `marula-<version>-linux-x64.tar.gz` | `SHA256SUMS-linux-x64` |
| Linux arm64 | `marula-<version>-linux-arm64.tar.gz` | `SHA256SUMS-linux-arm64` |
| macOS arm64 | `marula-<version>-macos-arm64.tar.gz` | `SHA256SUMS-macos-arm64` |

Check the archive before you unpack it. The command differs by platform:

```sh
# Linux
sha256sum -c SHA256SUMS-linux-x64

# macOS
shasum -a 256 -c SHA256SUMS-macos-arm64
```

An `OK` line for the archive is the pass. This check proves the download arrived
intact. It does not prove who published it: the `.sig` file published beside the
list is the release key's signature, and [`docs/release.md`](release.md) gives
the `ssh-keygen -Y verify` command, the identity to expect, and what each
failure means.

Unpack it and step inside:

```sh
tar -xzf marula-<version>-linux-x64.tar.gz
cd marula-<version>-linux-x64
```

The directory holds the `marula` binary, `install.sh`, the compose files, the
wizard front end and a `SHA256SUMS` over all of it. The binary is not installed
on `PATH`, so commands on this page that call `marula` are run as `./marula`
from this directory.

### 2. Choose an entry point

`./install.sh` checks the tree against its own `SHA256SUMS`, then runs the
bundled `./marula install` with the bundle's compose file and wizard front end.
It has two behaviours, and they are not the same command:

- **No arguments: the wizard.** `./install.sh` adds `--ui`. The wizard serves a
  page on `127.0.0.1`, plans and applies on its own, and targets `~/marula`.
  There is no separate `--apply` step. To point it elsewhere, pass
  `--ui --dir <path>`.
- **With arguments: they go to `./marula install`.** Passing `--ui` yourself is
  how you run the wizard on a chosen port. Without `--ui`, the command prints
  the plan and writes nothing; `--apply` is what writes the environment file
  and starts the stack on that path. `--ui` refuses `--apply`, `--set` and
  `--profile`, because the wizard asks for those itself.

The wizard prints a URL with a one-time token. On a headless host, pick a port,
skip the browser and forward it over SSH:

```sh
./install.sh --ui --port 8899 --no-open
# then, from your workstation:
ssh -L 8899:127.0.0.1:8899 you@server
```

On a server, skip the wizard and read the plan as text:

```sh
./install.sh --dir /srv/marula --images registry
```

The script fixes the compose file and the wizard front end to the bundle's own
copies, so `--compose-file` and `--ui-dir` are refused. Run it from the unpacked
directory.

### 3. Choose where the images come from

The CLI takes `--images build|registry`, and its default is `build`, which
compiles the four application images from a source checkout. A release bundle
carries no sources, so for a bundle the answer is always `registry`.
`deploy/install.sh` adds that flag itself when its `release.json` sits beside
it, so a script install needs nothing.

That matters only if you call `./marula install` directly: omit the flag there
and the plan still prints, because nothing looks for sources at plan time, and
`--apply` fails when Compose tries to build from the workspace root the bundle
does not carry. The wizard asks the same question and offers the published
images.

Registry mode pulls these four images by digest instead of building them:

- `marula-core-api`
- `marula-worker`
- `marula-migrate`
- `marula-web`

The digests come from the bundle's `release.json`, which the installer finds on
its own, so nothing is copied by hand. A digest is what the release signed, and
a tag can move.

### 4. Apply and check the result

`/srv/marula` does not need to exist. The installer creates it, and any missing
parent, when it writes the environment file. What has to be true is that the
user running it can create a directory under `/srv`. If not, run the install
with `sudo`: `marula.env` and the override files are then owned by root, and
every later `doctor`, Compose or backup command has to run as root or with
`sudo`.

```sh
./install.sh --dir /srv/marula --images registry --apply
```

`--apply` writes `marula.env`, starts the stack, and returns when `docker compose
up --wait` sees it started. Only Postgres, Valkey, Garage and the S3
terminator define a healthcheck: the application images carry no shell for one
to run in, so core-api, the worker and the web app have none on purpose. A zero exit therefore means the
containers started, not that the API is serving. `marula doctor` is the check for
that, and it names the line that failed. `--apply` also does not mean TLS, mail,
backups or alerting are configured; the plan's "still yours to do" list stays
yours.

If you used the wizard, it has already applied and the install is in
`~/marula`. The doctor takes the directory, so give it the one you have:

```sh
./marula doctor --dir "$HOME/marula"     # wizard install
./marula doctor --dir /srv/marula        # plan-path install
```

The doctor reads `install.json` for the shape, `marula.env` for the values, and
checks the host, Docker, the required values, the ports and the embedding model.
It exits non-zero when a check fails. On a
box you know is undersized, `--allow-unfit` waives the host-floors check and
prints `waived by --allow-unfit` with the floors it missed, and the summary
counts it as waived rather than passed. Every other check still fails on its
own.

## What you get

| URL | What it is |
|---|---|
| http://<host>:3000 | The workspace: tickets, dispatch, projects, billing |
| http://<host>:3000/portal | The client portal |
| http://<host>:8080 | `core-api`, the only writer to the database |
| http://<host>:8080/docs | The API reference, generated from the OpenAPI document |
| http://<host>:8082/healthz | The worker's health endpoint. `all-in-one` serves it from the API process |

Open `/login`, choose **Setting up the first organization?** at the bottom of the
sign-in card, and submit **Create organization** to make your organisation and
the first owner account. [Bootstrap your first
organisation](site/how-to/admin-org-bootstrap.md) walks that screen and the
settings worth changing before your team logs in.

Nothing here terminates TLS, and the base compose file publishes 3000, 8080,
8082 and 15432 on every interface. The installer does not change that, so after
`--apply` anyone who can reach the host can reach the workspace and the API. Put
a proxy in front before you open the host to the internet: the `edge` compose
profile removes those four mappings and serves 80 and 443 through Caddy with one
of three certificate modes, and
[`docs/site/reference/reverse-proxy-tls.md`](site/reference/reverse-proxy-tls.md)
covers the one you pick.

## Running commands against the install

Keep the unpacked release directory. The compose file and the commands below run
from it. The installer writes an override file beside the env file for restart
policies, `marula.restart.yml`, and a second one for images,
`marula.images.yml`, when the install used `--images registry`. A compose
command that leaves them out describes a different stack, and in registry mode
it tries to build images the bundle cannot build.

Set `INSTALL` to the directory you installed into and define this once in the
shell you use. This is the registry form, which is what a bundle install uses:

```sh
cd /path/to/marula-<version>-linux-x64
INSTALL=/srv/marula          # or $HOME/marula after a wizard install
marula_compose() {
  docker compose --env-file "$INSTALL/marula.env" \
    -f deploy/docker-compose.yml \
    -f "$INSTALL/marula.restart.yml" \
    -f "$INSTALL/marula.images.yml" "$@"
}
marula_compose ps
```

An install that built from a source checkout has no `marula.images.yml`, so
with the same `cd` and `INSTALL`, use this form instead:

```sh
marula_compose() {
  docker compose --env-file "$INSTALL/marula.env" \
    -f deploy/docker-compose.yml \
    -f "$INSTALL/marula.restart.yml" "$@"
}
```

For an `all-in-one` or `demo` install, add the shape's overlay as another `-f`
line inside the function, before the final `"$@"`:
`-f deploy/docker-compose.all-in-one.yml` or
`-f deploy/docker-compose.demo.yml`. A `demo` install also needs
`--profile demo` there, because the demo seeder and its two setup one-shots are
behind that profile and Compose refuses the project without it. The `-f` and
`--profile` flags have to come before the subcommand, which is why they live in
the function rather than on each call.

The compose file sets the project name to `marula`, so the containers are
`marula-core-api-1` and so on. Run this as the user that ran the install. If the
install used `sudo`, put `sudo` before `docker` inside the function
(`sudo docker compose …`); `sudo marula_compose` cannot work, because sudo runs
a command and a shell function is not one.

On `all-in-one`, always name the services. A bare `marula_compose up -d` starts
the base file's separate worker too, and it fights core-api for port 8082.
`marula_compose up -d core-api web` starts the stack itself, and a profile
command names the services that profile adds, as the examples below do.

## The eight secrets

The stack refuses to render without eight values. The installer generates any
that are missing when it applies, using 32 random bytes rendered as hex, and
writes them resolved into `marula.env`. The wizard does the same when you
finish it.

| Value | What it protects |
|---|---|
| `JWT_SECRET` | Signs access and refresh tokens. Changing it signs everyone out. |
| `MARULA_SECRET_KEY` | Encrypts sealed integration secrets at rest. core-api and the worker must hold the same value, or sealed secrets become unreadable. |
| `MARULA_INTERNAL_TOKEN` | The bearer half of the worker-to-API seam. |
| `EMAIL_INTERNAL_TOKEN` | The email half of the same seam. |
| `POSTGRES_PASSWORD` | The `marula` owner role's password. Postgres applies it when it first creates the data volume, so a later change to the file does not change the role. |
| `MARULA_APP_PASSWORD` | The `marula_app` role's password, which the `app-role-password` one-shot applies on every start. Safe to rotate. |
| `GARAGE_RPC_SECRET` | Garage's inter-node RPC secret, used by the `stage2` object store. |
| `GLITCHTIP_SECRET_KEY` | GlitchTip's Django signing key, used by the `observability` profile. |

Two rules keep the file useful. A re-run reads what `marula.env` already holds
before it generates anything, so applying twice does not rotate a signing key or
a database password. And the file holds resolved values rather than templates,
because Compose does not expand variables inside an env file.

`deploy/dev.env` in the repository is not an install: its values are published,
so anyone who has read the repository can mint an owner token against a stack
running on them. The stack warns at boot while they are in use.

To set a value yourself, pass it once:

```sh
./install.sh --dir /srv/marula --images registry --apply --set MARULA_DB_POOL_MAX=40
```

`MARULA_DB_POOL_MAX` is one instance's database pool ceiling, and 40 is an
example. Run `./marula deploy describe --json` from the release directory to
print the catalogue of application levers. `--set` also accepts infrastructure
values the installer generates itself, which do not appear there: both database
passwords, the object store secret and the error tracker key, plus the transport
TLS values below — `MARULA_TLS_DIR`, `MARULA_POSTGRES_SSL`, `MARULA_REDIS_SSL`,
`MARULA_REDIS_TLS_CA`, `MARULA_S3_SSL`, `MARULA_S3_TLS_CA`,
`MARULA_HTTP_TLS` and `MARULA_HTTP_TLS_CA`. Anything
outside those sets is refused before anything is written, so a typo is an
argument error rather than a setting that does nothing.

## Transport TLS between the stack's own services

On an install, Postgres serves TLS 1.3 on 5432 and Valkey serves TLS 1.3 on
6380, and the S3 terminator serves TLS 1.3 on 3900, all with the hybrid
`X25519MLKEM768` key exchange first. Every Postgres, Valkey and object-store client the
stack ships verifies the server against the internal CA before it sends a row,
a password, a cache value or an object. A new install turns this on and keeps
the CA outside the unpacked release, so updating the release cannot replace the
trust anchor with it. `MARULA_TLS_DIR` in `marula.env` names that directory; a
new install sets it to `$INSTALL/tls`, the paths below.

| What | Where |
|---|---|
| Root CA and its key | `$INSTALL/tls/ca.crt`, `ca.key` (mode `0600`) |
| Public staging copy for the copy one-shots | `$INSTALL/tls/staging/` (leaves, CA certificate and public bundle, never `ca.key`) |
| Renewal schedule and last result | `$INSTALL/marula-tls-renew.*`, `$INSTALL/tls/schedule.json`, `renewal.json` |
| Postgres leaf | `$INSTALL/tls/postgres.crt`, `postgres.key` |
| PgBouncer leaf | `$INSTALL/tls/pgbouncer.crt`, `pgbouncer.key` |
| Valkey leaf | `$INSTALL/tls/redis.crt`, `redis.key` |
| Garage leaf | `$INSTALL/tls/garage.crt`, `garage.key` |
| Internal HTTP seam leaves | `$INSTALL/tls/core-api.*`, `worker.*`, `ollama.*`, `otel-collector.*` |
| Trust bundle for the other links | `$INSTALL/tls/bundle.crt` |
| Postgres switch | `MARULA_POSTGRES_SSL=on` in `marula.env` |
| Postgres client parameters | `MARULA_POSTGRES_TLS_PARAMS` in `marula.env` |
| Valkey switch | `MARULA_REDIS_SSL=on` in `marula.env` |
| Valkey client URL | `MARULA_REDIS_TLS_URL=rediss://redis:6380/0` in `marula.env` |
| Valkey trust anchor | `MARULA_REDIS_TLS_CA=/etc/marula/tls/ca.crt` |
| GlitchTip cache URL (optional observability profile) | `MARULA_GLITCHTIP_REDIS_URL=rediss://redis:6380/1` in `marula.env` |
| S3 switch | `MARULA_S3_SSL=on` in `marula.env` |
| S3 endpoint URL | `MARULA_S3_TLS_URL=https://garage:3900` in `marula.env` |
| S3 trust anchor | `MARULA_S3_TLS_CA=/etc/marula/tls/ca.crt` |
| SMTP TLS mode | `SMTP_TLS_MODE=none` in `marula.env` by default; `starttls` or `implicit` when the relay serves a certificate |
| SMTP trust anchor | `SMTP_TLS_CA=/etc/marula/tls/ca.crt` in `marula.env` |
| HTTP seam switch | `MARULA_HTTP_TLS=on` in `marula.env` |
| HTTP seam trust anchor | `MARULA_HTTP_TLS_CA=/etc/marula/tls/ca.crt` |
| HTTP seam URL values | `MARULA_CORE_API_TLS_URL`, `MARULA_WORKER_INTERNAL_TLS_URL`, `MARULA_OLLAMA_TLS_URL`, `MARULA_OTEL_TLS_ENDPOINT` |
| Boot-time check | `MARULA_REQUIRE_TRANSPORT_TLS=1` in `marula.env` |

The host keys stay `0600` and owned by the installing user. The `postgres-tls`
one-shot copies the CA, the bundle and each leaf into the volumes their readers
mount, with the owner and mode each reader needs. It mounts only
`$INSTALL/tls/staging`, so the CA private key beside it is not reachable from
the container. The Postgres key is `0600` owned by uid
70, because PostgreSQL refuses a key that group or others can read. The
pooler's key and the Valkey key are `0600` owned by uid 65532 and sit in
volumes of their own, since core-api and the worker run as that same uid: a key
in a volume they mount is a key they can read. The `valkey-tls` one-shot copies
the Valkey leaf into `redistls` and writes the TLS-only config the server
starts with: `port 0` closes plaintext 6379 and `tls-port 6380` is the only
listener. With the switch off it writes an empty config, so a checkout and the
test stack keep running without a CA. The `garage-tls` one-shot copies the
garage leaf into `garagetls`, mounted only by the Caddy terminator `s3-tls`;
it writes an HTTPS Caddyfile with the switch on and the plaintext proxy
Caddyfile when the switch is off. The CA key never leaves the host.

`MARULA_POSTGRES_TLS_PARAMS` is derived from the switch, not edited by hand. It
holds `?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt`, and the
compose defaults append it to `DATABASE_URL`, `MARULA_LISTEN_DATABASE_URL`, the
worker's two URLs, the migrate job and the demo seeder. `verify-full` rather
than `require`: the certificate has to name `postgres`, so a plaintext listener
or an impostor with another name is refused instead of encrypted to. A URL you
set yourself, `MARULA_APP_DATABASE_URL`, `MARULA_WORKER_APP_DATABASE_URL` or
`MARULA_REPORTING_DATABASE_URL`, is yours whole: carry the same parameters in
its query string, replacing any `sslmode`/`sslrootcert` it already has. With
the switch on, a URL without them
still negotiates TLS (libpq and sqlx default to `prefer`) but does not verify
the server; with `MARULA_REQUIRE_TRANSPORT_TLS=1` the process refuses to start
until it does. A connection that sets `sslmode=disable` is refused by the
server itself.

The server refuses plaintext. `pg_hba.conf` is the shipped policy
(`deploy/postgres/pg_hba.conf.template`), which the `postgres-tls` one-shot
generates with `hostssl` when the switch is on and `host` when it is off. A TCP
connection that does not negotiate TLS has no matching rule and fails with `no
pg_hba.conf entry ... no encryption`. PgBouncer takes the same posture when the
`pooler` profile is on: `client_tls_sslmode = require` on the application hop
and `verify-full` on the server hop, so neither one can fall back.

The processes carry the same claim. `MARULA_REQUIRE_TRANSPORT_TLS=1` in
`marula.env` (written by the installer beside the switches) makes core-api and
the worker refuse to start when one of their Postgres URLs would connect
without TLS, their Valkey URL uses a plaintext scheme, their S3 endpoint is
not HTTPS while `MARULA_S3_SSL=on`, or an internal HTTP URL uses `http://`
while `MARULA_HTTP_TLS=on`. For Postgres that is no `sslmode`, or `disable`,
`allow` or `prefer`; for Valkey it is `redis://` or `valkey://` instead of
`rediss://` or `valkeys://`, or a `#insecure` fragment that skips certificate
verification; for S3 it is an `http://` endpoint or an unreadable one. The HTTP
seams are `WORKER_INTERNAL_URL`, `OLLAMA_BASE_URL` and
`OTEL_EXPORTER_OTLP_ENDPOINT` on core-api, and `CORE_API_URL`,
`INTERNAL_API_URL` and `OTEL_EXPORTER_OTLP_ENDPOINT` on the worker. An omitted
`OLLAMA_BASE_URL` resolves to Ollama's plaintext loopback default and is refused
under the switch, because chat and transcription can select Ollama per org even
when embeddings use another provider; set it to the HTTPS alias. The refusal
names the variable and the host, never the credential. `verify-full` and
`verify-ca` also need `sslrootcert`, because sqlx verifies against its
compiled-in public roots and cannot see the internal CA otherwise. An install
that predates the S3 or HTTP switch keeps booting through the additive phase:
with the switch absent that link remains plaintext until the update turns it
on. SMTP TLS is opt-in in this release (`SMTP_TLS_MODE`); only an unrecognised
mode is refused at startup, while plaintext enforcement is staged for a later
release.

`MARULA_S3_TLS_URL` is derived from `MARULA_S3_SSL`, not edited by hand. When
the switch is on it holds `https://garage:3900`, which the compose defaults use
for `S3_ENDPOINT` unless you set `S3_ENDPOINT` yourself. The hostname is
`garage`, which the garage leaf names beside `marula-garage` and `localhost`; the terminator
answers to those aliases on the compose network and on the published host
port, while the Garage backend sits only on the private `garage-internal`
network and does not publish 3900. A hand-set
`S3_ENDPOINT` is yours whole: it must use `https://` when the boot check is on,
and its certificate must verify against `MARULA_S3_TLS_CA` (default
`/etc/marula/tls/ca.crt`). core-store passes that file to `object_store` as an
additional root next to the platform trust store, so public S3 endpoints keep
verifying. The backup service passes the same switch to WAL-G and restic;
backupd.sh rewrites the shipped `garage:3900` endpoint to HTTPS (and back when
the switch is off) and, for the shipped Garage destination with the switch on,
defaults an unset CA to `/etc/marula/tls/bundle.crt`, which carries the public
roots before the internal CA. An explicit `WALG_S3_CA_CERT_FILE` or
`RESTIC_CACERT` is kept, and a custom destination keeps its URL and trust
settings; set those variables in the env file for its private CA, or leave
them unset to use the tool's default trust. Recreate the optional backup
container after changing the switch so it reads the new environment.

## SMTP TLS

The SMTP client reads two settings from `marula.env`: `SMTP_TLS_MODE` and
`SMTP_TLS_CA`. `SMTP_TLS_MODE` accepts `none`, `starttls` and `implicit`. The
mode `starttls` requires the server to advertise `STARTTLS` after `EHLO`,
upgrades the connection, and sends `EHLO` again before any `AUTH` or mail
command. `implicit` performs the TLS handshake before the server greeting, as
a port 465 listener expects. In both TLS modes the client verifies the server
certificate and the configured relay hostname (`SMTP_HOST` for the environment
transport, or the workspace's SMTP host from Settings) against the PEM bundle
at `SMTP_TLS_CA` and sends credentials only over the verified connection. A
server without `STARTTLS`, a certificate from an unknown CA, a hostname the
certificate does not carry, an unrecognised `SMTP_TLS_MODE`, or a bundle that
cannot be read fails the send. A transient refusal or network failure stays
queued with the reason on the delivery log and is retried up to the usual
eight attempts; a relay's 5xx refusal of `STARTTLS` is permanent, so the ledger
marks that message `dead` on the first attempt and you must resend it after
fixing the relay. Verification is never disabled, and an unrecognised
`SMTP_TLS_MODE` is refused at service startup.

A new install writes `SMTP_TLS_MODE=none` because the bundled Mailpit sink on
port 1025 serves plaintext, and the dev stack and test stack keep working
without a CA. The internal `smtp` leaf names `smtp`, `mailpit` and
`marula-mailpit`, so an internal relay that serves that leaf verifies against
the default `SMTP_TLS_CA=/etc/marula/tls/ca.crt`. A public submission relay
needs its public roots: mount a PEM bundle (the installer's
`$INSTALL/tls/bundle.crt` holds the Mozilla roots plus the internal CA) into
core-api and the worker and set `SMTP_TLS_CA` to the mounted path. The two
settings also apply to SMTP relays configured per workspace in Settings, since
the settings page has no TLS field of its own.

Plaintext SMTP enforcement is staged for a later release: in this release
`SMTP_TLS_MODE=none` remains allowed even when `MARULA_REQUIRE_TRANSPORT_TLS=1`,
so an existing Mailpit-backed SMTP install keeps booting and sending until the
operator selects `starttls` or `implicit`. The client itself still refuses
plaintext whenever the selected mode requires TLS. Mailpit remains a
development sink with no TLS listener in the shipped compose file; the SMTP
client TLS path is covered by the in-process tests in
`crates/core-mail/tests/smtp_tls.rs` and by `marula tls probe --starttls smtp`
against a TLS relay.

`MARULA_REDIS_TLS_URL` is derived from `MARULA_REDIS_SSL`, not edited by hand.
When the switch is on it holds `rediss://redis:6380/0`, which the compose
defaults use for `REDIS_URL` unless you set `REDIS_URL` yourself. A hand-set
`REDIS_URL` is yours whole: it must use `rediss://` when the boot check is on,
and its server certificate must verify against `MARULA_REDIS_TLS_CA` (default
`/etc/marula/tls/ca.crt`, the CA the application volume mounts). The published
host port `127.0.0.1:16379` targets the TLS listener when the installer
switches Valkey TLS on (`MARULA_REDIS_PUBLISH_PORT=6380`, set by the installer)
and plaintext 6379 when it is off; a direct Compose invocation sets
`MARULA_REDIS_PUBLISH_PORT=6380` itself. With the switch on Valkey refuses plaintext:
`port 0` closes 6379, TLS 6380 is the only listener, and the container
healthcheck dials 6380 with `valkey-cli --tls` and the internal CA. The shipped
clients all use `rediss://`.

The optional observability profile's GlitchTip cache follows the same switch:
`MARULA_GLITCHTIP_REDIS_URL` holds `rediss://redis:6380/1`, its
`VALKEY_SSL_CA_CERTS` names the mounted CA, and its Postgres URL carries
`MARULA_POSTGRES_TLS_PARAMS`. `GLITCHTIP_REDIS_URL` and
`GLITCHTIP_DATABASE_URL` are yours whole when set; set
`GLITCHTIP_VALKEY_SSL_CA_CERTS` to an empty value when an overridden cache URL
uses the platform roots or no TLS. A direct Compose invocation sets
`MARULA_REDIS_TLS_URL=rediss://redis:6380/0`,
`MARULA_GLITCHTIP_REDIS_URL=rediss://redis:6380/1` and
`MARULA_REDIS_PUBLISH_PORT=6380` beside `MARULA_REDIS_SSL=on`; the installer
writes all three. Without `MARULA_REDIS_PUBLISH_PORT=6380`, the published host
port still targets plaintext 6379 even when the switch is on.

Verify the client path, not only the listener:

```sh
marula_compose exec postgres psql -U marula -d marula -tAc 'show ssl'
marula_compose exec postgres sh -c 'PGPASSWORD="$POSTGRES_PASSWORD" psql \
  "host=postgres sslmode=verify-full sslrootcert=/etc/marula/tls/ca.crt" \
  -U marula -d marula -tAc \
  "select ssl, version from pg_stat_ssl where pid = pg_backend_pid()"'
marula_compose exec postgres openssl s_client -starttls postgres \
  -connect 127.0.0.1:5432 -brief
```

The first prints `on`. The second prints `t | TLSv1.3` for the connection it
made, which verifies the same trust root the API uses. The third prints
`Negotiated TLS1.3 group: X25519MLKEM768`; adding `-groups X25519` proves the
classical fallback still connects.

A connection that asks for no TLS is refused, which is the enforcement:

```sh
marula_compose exec postgres sh -c 'psql "host=postgres sslmode=disable" \
  -U marula -d marula -c "select 1"'
# FATAL: no pg_hba.conf entry for host ..., no encryption
```

From a host with `psql`, the published port is reached as `localhost` and
verified against the host copy of the CA:

```sh
psql "host=localhost port=15432 dbname=marula user=marula \
  sslmode=verify-full sslrootcert=$INSTALL/tls/ca.crt" -c 'select 1'
```

The Postgres, PgBouncer and Valkey leaves name `localhost` for this.

Verify the Valkey path as well:

```sh
marula_compose exec redis valkey-cli --tls --cacert /etc/marula/tls/ca.crt \
  -h redis -p 6380 ping
openssl s_client -connect localhost:16379 -servername localhost \
  -CAfile "$INSTALL/tls/ca.crt" -brief
```

The first prints `PONG` only after the server cert verifies against the
internal CA. The second, run on the host, prints `Negotiated TLS1.3 group:
X25519MLKEM768`; `valkey-cli` inside the container checks the same handshake.
A plaintext client is refused:

```sh
marula_compose exec redis valkey-cli -p 6379 ping
# Could not connect to Valkey at 127.0.0.1:6379: Connection refused
```

The plaintext listener is gone when the switch is on, and a plaintext client
that dials 6380 instead is refused by the TLS listener.

Verify the S3 path as well:

```sh
marula_compose --profile stage2 exec postgres openssl s_client \
  -connect garage:3900 -servername garage \
  -CAfile /etc/marula/tls/ca.crt -verify_hostname garage -brief
```

The handshake reports `Protocol version: TLSv1.3` and `Negotiated TLS1.3 group:
X25519MLKEM768`. A plaintext `http://garage:3900` request on the same port is
refused by the terminator, and the Garage backend cannot be reached from the
compose network except through it.

The internal HTTP seams share the same CA. With `MARULA_HTTP_TLS=on`, the
`http-proxy` service terminates TLS 1.3 for four names on 8443
(`core-api-tls`, `worker-tls`, `ollama-tls` and `otel-collector-tls`) and
presents each service's leaf, copied from `staging/` by the `http-tls`
one-shot into a volume only the proxy mounts. No CA private key is mounted there. The compose
defaults dial those HTTPS aliases from `MARULA_CORE_API_TLS_URL`,
`MARULA_WORKER_INTERNAL_TLS_URL`, `MARULA_OLLAMA_TLS_URL` and
`MARULA_OTEL_TLS_ENDPOINT`; a URL you set yourself (`WORKER_INTERNAL_URL`,
`CORE_API_URL`, `INTERNAL_API_URL`, `OLLAMA_BASE_URL`,
`OTEL_EXPORTER_OTLP_ENDPOINT`) stays whole and must use `https://` and a name
in the leaf. The all-in-one shape serves its embedded worker health endpoint on
`https://core-api-tls:8444` through the same proxy.

The API and worker HTTP clients add the internal CA to their compiled public
roots instead of setting `SSL_CERT_FILE`, so outbound HTTPS to public
providers keeps its normal trust store. The installer writes
`MARULA_HTTP_TLS_CA=/etc/marula/tls/ca.crt` when `MARULA_HTTP_TLS=on` and
leaves it empty when the switch is off; the processes also treat an unset path
as that default when the switch is on and as public roots alone when it is off,
so a public HTTPS collector needs no private CA file. A CA path you set
explicitly wins with either switch position and is read and named if it is
missing. The OTLP exporter keeps
OTLP/HTTP and uses a blocking reqwest client built with the public roots and,
when configured, the internal CA, preferring TLS 1.3 with the hybrid group and
permitting a TLS 1.2 collector, through the exporter's
`with_http_client` hook; no `SSL_CERT_FILE` is required, each signal keeps its
own `OTEL_EXPORTER_OTLP_<SIGNAL>_TIMEOUT` (falling back to
`OTEL_EXPORTER_OTLP_TIMEOUT`), and a configured-but-missing CA names the path.
The collector's own receiver stays on plaintext 4318 inside the compose
network behind the proxy, so the application path is
`https://otel-collector-tls:8443`.

Probe one seam from the compose network:

```sh
marula_compose exec postgres openssl s_client -connect core-api-tls:8443 \
  -servername core-api-tls -CAfile /etc/marula/tls/ca.crt \
  -verify_hostname core-api-tls -brief
```

The line reports `Protocol version: TLSv1.3` and
`Negotiated TLS1.3 group: X25519MLKEM768`. `-groups X25519` proves the
classical fallback. A checkout and the test stack leave `MARULA_HTTP_TLS` off
and need no CA; `--set MARULA_HTTP_TLS=off` on an install keeps the plaintext
defaults and does not write the derived HTTPS URLs. A switch on with a missing
leaf fails in `http-tls` before the proxy starts and names `marula tls init`.

The pooler is a client of Postgres and a server to the applications. With the
switch on, its own hop to Postgres is `verify-full` against the same CA, and its
application hop requires TLS, so neither side can fall back. A pooled URL that
asks for no TLS is refused the same way the direct one is.

Check the certificates and renew them without a manual copy and restart:

```sh
TLS_DIR="$(sed -n 's/^MARULA_TLS_DIR=//p' "$INSTALL/marula.env")"
TLS_DIR="${TLS_DIR:-$INSTALL/tls}"
./marula tls status --dir "$TLS_DIR"
./marula tls renew --dir "$TLS_DIR" --apply \
  --env-file "$INSTALL/marula.env" \
  --compose-file deploy/docker-compose.yml --project marula
```

A rotation replaces only the leaves. The root stays, so every client keeps its
trust anchor. The leaves are staged as a complete generation and swapped in
atomically, copied into the service volumes through the one-shots, and applied
by reloading Postgres and restarting PgBouncer and Valkey as before, then
restarting the S3 terminator. The command proves each service serves the new
certificate fingerprint and rolls the previous generation back if any service
fails; with S3 TLS on it
restarts core-api and the worker so their object-store clients rebuild trust from the
refreshed CA.
`./marula tls rotate --dir "$TLS_DIR" --dry-run` names every service and action
first. A new install writes a daily renewal timer or cron entry, and
`marula update` reissues leaves that are inside the renewal window or whose SAN
inventory changed. Root rollover, CA backup and restore, status fields and the
compromise runbook are in
[the transport TLS lifecycle guide](site/how-to/tls-lifecycle.md).

To keep the Postgres link plaintext, pass `--set MARULA_POSTGRES_SSL=off` to an
install, `marula update`, or `marula reconfigure --apply`. That rewrites the
switch, removes the client parameters and `MARULA_REQUIRE_TRANSPORT_TLS` when
Valkey TLS is also off, and strips the parameters back out of the direct URL
the shape writes, so the apply recreates Postgres and the application services
against a plaintext server, with the generated policy reading `host` instead of
`hostssl`. A pooled install restarts the pooler too, because its generated
config carries the switch. The Valkey switch is independent:
`--set MARULA_REDIS_SSL=off` removes `MARULA_REDIS_TLS_URL` and the published
port override, recreates Valkey against the empty config and keeps a hand-set
`REDIS_URL` whole. The S3 switch is independent in the same way:
`--set MARULA_S3_SSL=off` removes `MARULA_S3_TLS_URL`, recreates the terminator
with the plaintext proxy Caddyfile and keeps a hand-set `S3_ENDPOINT` whole.
`--set MARULA_HTTP_TLS=off` removes the derived HTTPS URL values and leaves the
internal seams on plaintext; with any switch off the shared boot check is not
written. Editing only a switch in `marula.env` is not the same thing: the
clients keep the parameters or URL that were written with it and refuse to
connect to a server that no longer serves TLS. A stack with a switch on and no
leaf refuses to start and names `marula tls init`.

A pooled install that set `MARULA_APP_DATABASE_URL` and
`MARULA_WORKER_APP_DATABASE_URL` by hand needs one step first. Those two are
yours whole, so the plan does not edit them: remove their `sslmode` and
`sslrootcert` parameters before the switch-off apply, or the applications keep
verifying a pooler that now serves plaintext and every connection fails.
`deploy/pooler/README.md` has the two lines to edit.

## Shapes

A shape is a promise about processes. The installer scores the host against
each shape's floors and takes one that fits, preferring `split`. The floors are
a budget for the whole box, not one process's requirement: the shipped
embedding model (which only the `ai` profile runs) is the largest line, plus
room for Postgres and the object store. An install with `ai` off has headroom
to spare.

The three shapes differ in how many processes share the box: `split` and `demo`
run the API and the worker separately, while `all-in-one` folds the worker loops
into the API process and asks for 10 GB less disk.

| Shape | What runs | Cores | Memory | Free disk |
|---|---|---|---|---|
| `split` | core-api and the worker as separate containers | 4 | 8192 MB | 40 GB |
| `all-in-one` | one core-api process, with the worker loops inside | 4 | 8192 MB | 30 GB |
| `demo` | `split` plus a seeded organisation, loopback only | 4 | 8192 MB | 30 GB |

`split` is the shipped topology: a stalled worker restarts without interrupting
the API, and the two processes scale apart. `all-in-one` trades that for one
container on a small box. `demo` is never chosen for you, because it carries a
published password and an unauthenticated reset surface, and the installer pins
its API to loopback.

`demo` also builds its seeder from a source checkout: `demo-seed` has a `build:`
and no published image, so a release bundle cannot run this shape. On a bundle,
use `split` or `all-in-one` until a seed image is published.

Name a shape when you want it:

```sh
./install.sh --dir /srv/marula --images registry --apply --profile all-in-one
```

That `--profile` flag belongs to the installer and selects a shape. Compose has
its own `--profile` flag, which selects optional services, and the next section
is about that one. Where this page says "shape", it means the installer's flag.

A host the shape cannot carry is refused with the floor it missed. On a
platform that publishes no memory reading, declare it with `--memory-mb 16384`
or `MARULA_HOST_MEMORY_MB`, and the same host is scored again. `--allow-unfit`
plans a shape the host misses anyway. That decides whether the plan runs on a
smaller box; it does not change the flooring rules and does not promise that a
stack below them will boot.

## Compose profiles

Compose profiles add moving parts an install does not need on day one. They
stay off until you name them with `--profile <name>` on a compose command. This
is the second `--profile`, and it is unrelated to the installer's shape flag.

| Compose profile | What it adds | When to turn it on |
|---|---|---|
| `pooler` | PgBouncer in transaction mode, plus its auth renderer | Several API instances, or many clients against a Postgres that caps connections |
| `stage2` | Garage object storage with its S3 TLS terminator, a Mailpit mail sink and the ClamAV scanner | Attachments on the host, mail captured locally instead of sent, or uploaded files scanned |
| `observability` | OTel collector, Tempo, Loki, Prometheus with the alert pack, Grafana, GlitchTip, Uptime Kuma | You want traces, logs, metrics and a status page on the box |
| `ai` | A local Ollama runtime, and a one-shot that pulls the embedding model | You want embeddings and transcription on your own hardware |
| `backup` | WAL-G point-in-time recovery and restic snapshots | You want scheduled backups instead of a nightly dump |
| `edge` | Caddy terminating TLS | The host faces the internet |

Start one by naming the services it adds, with the shell function from
[Running commands against the
install](#running-commands-against-the-install):

```sh
marula_compose --profile stage2 up -d garage mailpit
```

Naming them is what keeps the command safe on `all-in-one`, where starting the
whole file would bring up the separate worker as well.

The `edge` profile is the exception: it also needs its overlay and the domain
settings, so use the command in [`deploy/edge/README.md`](../deploy/edge/README.md)
rather than the one above. Every other profile works with the function as it
stands.

The pooler is opt-in because a single-node install does not need it. core-api
and the worker dial Postgres directly, and one instance's connections fit
inside the 100 a stock Postgres allows. Turn the profile on when you add a
second API instance, and in the env file point the host inside
`MARULA_APP_DATABASE_URL` and `MARULA_WORKER_APP_DATABASE_URL` at
`pgbouncer:6432`, with `MARULA_DB_STATEMENT_CACHE=0`, at the same time. Once
those URLs name the pooler, the installer's plan starts the profile and both
pooler services with the stack, so a later upgrade keeps them. This is a
`split` setting. Both overlays set the database URLs themselves and point them
at Postgres, and a service-level value wins over the env file. The installer's
plan does not start the pooler on those shapes, because nothing would dial it;
if you start the profile yourself there, it runs a pooler nothing uses until
you override those values too. The `all-in-one` overlay pins `DATABASE_URL` and
`MARULA_WORKER_DATABASE_URL`; the `demo` overlay pins `DATABASE_URL` and
`MARULA_LISTEN_DATABASE_URL` on `core-api` and on the separate `worker`.
[`deploy/README.md`](../deploy/README.md) has the connection arithmetic and
[`docs/reference/connection-pooling.md`](reference/connection-pooling.md) has
the measurements.

### The embedding model is optional

The default embedding provider is a local Ollama model,
`embeddinggemma-2:270m-q8_0-text`, and it runs only when the `ai` compose
profile is on. A default install does not start it.

The API still boots without it. Until a model answers, the vector leg stays
dark and search falls back to full text, which the AI reference page describes
in [Local AI](site/reference/self-host-local-ai.md). Two ways to turn it on:

```sh
# Local model, no account, runs on the host.
marula_compose --profile ai up -d ollama ollama-model
```

```sh
# Cloud provider instead.
./install.sh --dir /srv/marula --images registry --apply \
  --set MARULA_EMBEDDING_PROVIDER=openai --set MARULA_EMBEDDING_API_KEY=<key>
```

The API refuses to start if the local model you configured needs more cores or
memory than the host has. The shipped default fits inside every
shape's budget, and an install that leaves `ai` off runs no model at all, so a
default install does not meet that refusal. If you raise
`MARULA_EMBEDDING_TIER` or pin a larger model on a small box, the error names
the model, the tier, both numbers and the two levers that fix it.

## Maintain an install

Once an install exists, the same CLI and installer app manage it without
walking the first-run wizard again. `marula status --dir /srv/marula` reports
what is installed and whether it is healthy; add `--json` for scripts. `repair`,
`reconfigure` and `uninstall` print their plan and write nothing until
`--apply`; `update` requires an explicit `--check`, `--apply`, `--dry-run` or
`--plan` mode:

```sh
marula status --dir /srv/marula
marula repair --dir /srv/marula --apply
marula reconfigure --dir /srv/marula --set MARULA_HTTP_PORT=8090 --apply
marula uninstall --dir /srv/marula --apply
```

[Repair an install](site/how-to/repair-an-install.md) covers missing generated
files and stopped services, and explains drift or a missing `marula.env`.
[Change values in an install](site/how-to/reconfigure-an-install.md) covers the
reviewed diff, effect classes, shape changes and secret rotation.
[Remove an install](site/how-to/remove-an-install.md) covers the default
keep-data reach and the purge path, including the typed confirmation and backup.
`docs/status.md`, `docs/repair.md`, `docs/reconfigure.md` and `docs/uninstall.md`
carry each verb's full flags, refusals, JSON object and exit codes.

The installer app offers the same acts on its lifecycle screen; see
[install with the app](site/how-to/install-with-the-app.md#managing-an-existing-install).

## Upgrade

Upgrades move one release at a time, and Marula supports jumps from either of
the two previous tagged releases. Read the release notes before you start: they
carry a **Breaking & deprecated** section even when it is empty.

Two things about the install you already run are settled before step 3.

**The installer keeps what the install is.** It reads `install.json` and
`marula.env` before it plans, so the shape, the restart policy and every value
in `marula.env` stay put. The image source stays put too, unless you pass
`--images`, and the bundle script adds `--images registry` when the archive
carries `release.json`. The new release's `release.json` supplies the new image
digests; the record's digests are the fallback when no bundle is beside the
installer. A registry prefix recorded for a mirror stays the source. An install
that predates `install.json` is adopted from `marula.env`, `marula.images.yml`
and `marula.restart.yml`, so its shape, values, image source and restart policy
survive too. A value the new release's catalogue does not describe is kept in
the file and named in the plan's notes instead of being dropped. Pass
`--profile` only when you mean to change the shape: a shape change rebuilds the
old shape's tuned values from the new profile, and the plan names every value it
rebuilt.

**A pooled install stays pooled.** When `MARULA_APP_DATABASE_URL` or
`MARULA_WORKER_APP_DATABASE_URL` names `pgbouncer:6432`, the plan includes the
`pooler` compose profile and starts `pgbouncer` and `pooler-auth` with the rest
of the stack. The URLs keep the value they had. On `all-in-one` and `demo` the
overlay sets the database URLs on the service itself, so the plan names the
pooled value as not dialed instead of starting a pooler nothing reaches. A
pooled install is a `split` install for that reason.

**Rotating a database password on a pooled install.** The plan renders the
pooler's auth file and restarts PgBouncer before it starts the stack, so a
healthcheck that dials the pooler with the new password does not wait on a pooler
that still holds the old one. A direct install has no pooler to reload, so its
plan is unchanged.

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:e435277eb399ef50d98f2c0d7a2aabd380393acd9c79a5bbdd99eb804586f97b -->

1. Back up first, even if you have no backup habit yet. The [backup
   section](#backup-and-restore) below covers the database, `marula.env` and,
   through the runbook, the object store. When object storage is enabled, back
   up attachments in the same window as the database dump, following the
   [object-store backup procedure](site/reference/backup-restore.md#backup).
   The drill in [the backup
   runbook](site/reference/backup-restore.md) is how you find out the backup
   restores, and it is worth doing on a spare database, but it is not a
   precondition for this upgrade.

<!-- /coderabbit-ai-generated:v1 -->
2. Download the new archive and its checksum list, and check the archive the
   same way you did the first one.
3. Unpack the new release and run its installer against the directory you
   already use:

   ```sh
   ./install.sh --dir /srv/marula --images registry --apply
   ```

   The plan reads `install.json` and the existing `marula.env` first, so the
   shape, the restart policy and every value stay put while the new images
   replace the old ones. This command passes `--images registry`, and
   `install.sh` adds the same flag when the archive carries `release.json`, so a
   recorded `build` install switches to registry images here. Pass `--profile`
   only to change the shape. Migrations run before the API starts, and the
   command returns when the containers are up.

4. Run `./marula doctor --dir /srv/marula` and open the workspace.

A release that publishes a signed update document can be applied without
re-running the installer. Download the release page's `release.json` and
`release.json.sig` into a directory of their own, not into the unpacked archive:
the archive carries a `release.json` that describes its own images and is not
the update document. Copy the repository's `release-keys/allowed_signers` beside
them as the trust anchor; it is not inside the archive. Unpack the archive as
above, `cd` into the directory it made, then run `./marula update --check
--manifest /srv/marula-update/release.json --key
/srv/marula-update/allowed_signers` to see whether a newer release exists, and
`./marula update --apply --manifest /srv/marula-update/release.json --release .
--dir /srv/marula --key /srv/marula-update/allowed_signers` to verify the
signature, back up the files the install owns, pin the signed image digests,
apply through the same target and roll the files back when the doctor
disagrees. The update does not download anything: the directory you unpacked is
what it runs. Rollback restores configuration, not data, so the backup in step 1
is still yours to take. [`docs/update.md`](update.md) has the signature and key
flags.

## Remove an install

The default uninstall removes the containers and network and keeps the data and
configuration for a later install to adopt:

```sh
marula uninstall --dir /srv/marula --apply
```

`--purge` also removes this install's volumes, owned files, earlier backups and
`install.json`, after a database dump and a typed confirmation. `--remove-images`
removes the pinned image references as a separate opt-in. The full workflow,
including what the ledger names and how to confirm a purge, is in
[remove an install](site/how-to/remove-an-install.md). Read the
[backup runbook](site/reference/backup-restore.md) before a purge that removes a
local object-store volume.

### What remains after removal

A keep-data uninstall leaves the volumes, `marula.env`, the overlays, `VERSION`,
`install.json` and `backups/`. Running `marula install --dir /srv/marula --apply`
from the unpacked release directory, so its `deploy/docker-compose.yml` is
found, or passing `--compose-file <path>` adopts them again. The same install
comes back with its values and data.

A purge removes the volumes whose labels prove they belong to this install, the
files the record owns, earlier backups and `install.json`. Files the record does
not own stay in the directory and are named in the receipt, and the directory
itself is removed only when it is empty. The purge's own backup directory stays
so you can delete it later. The installer app, the desktop client and Docker
remain installed. On macOS and Linux, `scripts/uninstall-installer.sh` removes
the CLI binary and the release bundle without touching an instance, and its
`--purge` flag calls `marula uninstall --purge` first. [Remove an
install](site/how-to/remove-an-install.md#remove-the-installer-or-the-desktop-app)
has each platform's removal path for the installer app, the release bundle and
[the desktop app](site/how-to/install-the-desktop-app.md#uninstall).

## Backup and restore

Everything lives in Postgres, and once object storage is on, the attachments
live in the bucket as well. Back up both or neither: a database-only restore
leaves attachments pointing at objects that are not there. The commands below
take the database and `marula.env`. The object store needs its own copy. The
`backup` profile's restic leg covers the local object store (`objectdata`) and
the nightly dump, and it mounts neither `garagedata` nor `garagemeta`, so a
deploy running Garage copies those two volumes per
[the runbook](site/reference/backup-restore.md#backup).

Write the backup outside the unpacked release directory, which the next upgrade
replaces. `/var/backups/marula` is a good place on a server. `INSTALL` and
`marula_compose` are the ones you defined in [Running commands against the
install](#running-commands-against-the-install).

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:35b49fc579fe3176b15ae8339513bdce5817c0c5db5edc94a5da6c24594fada2 -->

```sh
(
  BACKUP_DIR=/var/backups/marula
  BACKUP_DATE=$(date +%F)
  umask 077
  mkdir -p "$BACKUP_DIR" \
    && chmod 700 "$BACKUP_DIR" \
    && BACKUP_TMP=$(mktemp -d "$BACKUP_DIR/.partial.XXXXXX") \
    || exit 1
  trap 'rm -rf "$BACKUP_TMP"' 0
  trap 'exit 1' 1 2 15
  cp "$INSTALL/marula.env" "$BACKUP_TMP/marula.env" \
    && marula_compose exec -T postgres pg_dump -U marula -d marula -Fc \
    > "$BACKUP_TMP/marula.dump" \
    && mv "$BACKUP_TMP/marula.dump" "$BACKUP_DIR/marula-$BACKUP_DATE.dump" \
    && mv "$BACKUP_TMP/marula.env" "$BACKUP_DIR/marula.env-$BACKUP_DATE"
)
```

`umask 077` restricts newly created files, and `chmod 700` restricts the backup
directory even if it already exists. Both files are staged in a unique temporary
directory created by `mktemp -d`. The subshell removes that directory on exit,
including when a step fails. Neither file replaces a complete copy until
`pg_dump` exits zero: a failed dump leaves the previous dump and its env copy
in place, and a rerun on the same day replaces both.


<!-- /coderabbit-ai-generated:v1 -->
The copy of `marula.env` is part of the backup. The eight values are in it and
nothing else reproduces them: a stack rebuilt with new signing keys signs
everyone out.

<!-- coderabbit-ai-generated:v1 -->

<!-- coderabbit-ai-generated-section:v1:93a4593e44b87dae29d2a06c7abe0b7929268604c7d6ab072bf7d71cbfb4e203 -->

If the install ran with `sudo`, run the whole block in a root shell, with
`INSTALL` and `marula_compose` defined there (see above). A non-root shell cannot
write `/var/backups/marula` or read a root-owned `marula.env`.

<!-- /coderabbit-ai-generated:v1 -->

The dump command runs `pg_dump` inside the Postgres container and connects over
its local socket, which the image's `initdb` leaves on trust, so it needs no
password. A host that changed the container's local auth would need
`PGPASSWORD`.

Dump as `marula`, not `marula_app`. The app role is constrained by row-level
security and cannot produce a complete dump. Use a `pg_dump` that matches the
server's major version; the postgres image carries the right one.

To restore, stop the application containers and start them again afterwards.
The restore in between is not a one-liner and this page does not cover it:
[the backup and restore runbook](site/reference/backup-restore.md) is required
reading at this step, because it gives the order (database, then object store,
then services) and the rehearsal that restores the artifact into a scratch
database before you touch live data.

```sh
marula_compose stop core-api worker        # all-in-one: core-api only
# restore here: runbook, Restore section, steps 2 to 4
marula_compose up -d core-api worker       # all-in-one: core-api only
```

Restore the object store in the same window. If rows and objects come back at
different times, leave `MARULA_OBJECT_GC` off until the restore finishes, or the
integrity pass marks live attachments as missing.

## Hardening

The stack is built to run without root and without a writable filesystem.

- Every third-party slot that has a hardened equivalent uses a Docker Hardened
  Image: Postgres with pgvector, Valkey, PgBouncer, Grafana, Tempo, Loki and
  ClamAV. Garage, Caddy (the S3 TLS terminator), Mailpit, GlitchTip, Uptime
  Kuma, Prometheus, Ollama and the OpenTelemetry collector run upstream images
  under the same pinning rules.
- Every image reference carries a registry digest, and every one that also
  carries a tag moves tag and digest together. The digest is what runs, and the
  release's manifest names the digests it published. The air-gapped archive is
  the one exception, and only for the images it carries: a digest does not survive
  `docker save`/`docker load` on the overlay2 store, so those are named by tag,
  while a service the archive does not carry keeps its digest. What pins the
  carried images is the archive's own `SHA256SUMS` over them, covered transitively
  by the release key's signature over the list that names the archive.
- `cap_drop: [ALL]` and `no-new-privileges` apply to every service except four
  one-shot helpers: the AI profile's `ollama-model`, which pulls the model, and
  the demo overlay's `object-init`, `db-grants` and `demo-seed`, which prepare
  the demo volume, its grants and its data. Most services mount a read-only root
  filesystem and write only to their own volume or a tmpfs. Five long-running
  services keep a writable root: Postgres, Grafana and ClamAV because their own
  boot logic needs one, and `ollama` and `uptime-kuma` because each writes state
  outside its data volume, which their compose comments record as a known gap.
- The application images drop to a fixed numeric user at build time. Root
  appears in one-shots whose job needs it: Postgres' first-boot init, which
  re-execs as `postgres` before it accepts a connection, `pooler-auth`, which
  writes the pooler's auth file into a path only root can create, and the demo
  overlay's `object-init`, which creates and chowns the object volume. Nothing
  long-running runs as root.

Hardened pulls need no account. The images are free, and a fresh host with no
credential store pulls them like any other public image. That is Docker's
policy rather than a promise from this repository, so if a pull ever asks for
credentials, `docker login dhi.io` with a free Docker account is the fallback.

To run from a mirror, two sets of images need replacing.

**The four Marula images.** Pass `--image-base ghcr.io/your-org/marula`, and the
installer pulls them from your prefix with the release's digests. The release's
own prefix comes from `release.json` when you leave the flag out, and each
service is `<base>-<service>`.

**The third-party images.** Set `MARULA_IMAGE_<SERVICE>` in `marula.env`, or
pass it with `--set`, and Compose uses your mirror. The digest stays in
`deploy/docker-compose.yml` after `@sha256`, so the mirror must carry the same
bytes:

```sh
--set MARULA_IMAGE_PGVECTOR=mirror.example/pgvector:0.8-pg18
--set MARULA_IMAGE_VALKEY=mirror.example/valkey:8.1.10
```

The variables are `MARULA_IMAGE_PGVECTOR`, `MARULA_IMAGE_VALKEY`,
`MARULA_IMAGE_PGBOUNCER`, `MARULA_IMAGE_GARAGE`, `MARULA_IMAGE_CADDY`,
`MARULA_IMAGE_MAILPIT`, `MARULA_IMAGE_OTEL_COLLECTOR`,
`MARULA_IMAGE_PROMETHEUS`, `MARULA_IMAGE_TEMPO`, `MARULA_IMAGE_LOKI`,
`MARULA_IMAGE_GRAFANA`, `MARULA_IMAGE_GLITCHTIP`, `MARULA_IMAGE_UPTIME_KUMA`,
`MARULA_IMAGE_OLLAMA` and `MARULA_IMAGE_CLAMAV`.
Each takes the mirror's repository and tag; the digest is not part of the value.
The installer plan carries the value and writes it to `marula.env`. `marula
doctor` does not contact the mirror: the digest in the compose file is the
identity check, and a mirror serving other bytes fails the pull.

A mirror that re-pushes the image cannot preserve the digest, so the variable
cannot help there. That case is a deliberate edit of the compose file, which
changes the tree its `SHA256SUMS` covers, and `./install.sh` refuses the next
run. Keep the digest, or run the bundled `./marula install --compose-file
deploy/docker-compose.yml --images registry …` directly.

## Troubleshooting

| Symptom | What it means |
|---|---|
| `sha256sum: command not found` on macOS | Use `shasum -a 256 -c SHA256SUMS-macos-arm64`. |
| `unauthorized` while pulling `dhi.io/...` | Docker asked for credentials, which the hardened images do not normally require. `docker login dhi.io` with a free Docker account is the fix. |
| `no shipped profile fits this host` | The host misses a floor in the shape's budget and the message names it. Free disk and cores are the usual ones. On a platform with no memory reading, pass `--memory-mb`. |
| `port is already allocated` | Something holds 3000, 8080, 8082, 15432 or 16379. Stop it, or move the service; on an installed stack, `marula reconfigure --dir /srv/marula --set MARULA_HTTP_PORT=8090 --apply` moves the API's host port and reports the container it recreates (run it without `--apply` first to read the diff). The web bundle's `NEXT_PUBLIC_API_URL` is compiled in at build time: rebuild the web image for the new address, or keep a proxy on the old one, or the browser keeps calling a closed port. |
| The API refuses to start after an install | Check the error message in `marula_compose logs --tail 100 core-api`. The API may be unable to reach Postgres, or the local model you configured may need more cores or memory than the host has. With the `ai` profile off, the shipped default fits every accepted shape. For the model case, lower `MARULA_EMBEDDING_TIER` or set `MARULA_EMBEDDING_PROVIDER=openai`. |
| `--apply` stopped partway | Read the step it named, then run `marula_compose logs --tail 100 <service>` for the service that did not come up, and `./marula doctor --dir /srv/marula`. The env file is already written, so a second `--apply` continues from the values on disk. |
| Compose rejects `!reset` | Your Compose is older than 2.24. Upgrade Docker Compose and apply again. |
| `marula.env` is lost | Restore the copy from your backup, then run `marula_compose up -d` (on `all-in-one`, `marula_compose up -d core-api web`). Without that file the eight values are gone, and a stack rebuilt with new signing keys signs everyone out. |
| `permission denied` reading `marula.env` | The install ran with `sudo` and you did not. Run the command with `sudo`, or change the file's owner once. |

`marula_compose` is the shell function from [Running commands against the
install](#running-commands-against-the-install). A completed install means every
service the shape starts is running, and `marula doctor` names the line that
failed.

For a demo install, `./marula demo reset --dir "$INSTALL"` replaces the seeded
data between showings.
