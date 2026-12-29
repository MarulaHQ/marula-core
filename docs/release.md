# Release artifacts

This page is for the person cutting a Marula Core release, and for the person
who has downloaded one and wants to check it before running anything.

Two things ship in a release: the `marula` command line binary, and the
installer app. A third artifact exists for hosts with no network: an offline
bundle carrying the container images the install needs.

## What a release produces

The `release-installer` workflow builds four legs (`macOS` arm64, `Linux` x64,
`Linux` arm64, `Windows` x64), and each leg writes a directory plus one archive.
Intel macOS is not built for now: a cold-cache Intel leg exceeded the job limit,
and the tracking issue records how to restore it.

| File | What it is |
| --- | --- |
| `marula-<version>-<os>-<arch>.tar.gz` | One platform's release, archived. This is what the bootstrap downloads and what a person unpacks. |
| `SHA256SUMS-<os>-<arch>` | One line: the sha256 of that archive. |
| `SHA256SUMS-<os>-<arch>.sig` | An SSH signature over that one line, made with the release key. |
| `<file>.mldsa` | Optional detached ML-DSA-65 signature over `SHA256SUMS-<os>-<arch>`, `SHA256SUMS`, or `release.json`, published when the ML-DSA-65 release secret and trust anchor are configured. |
| `marula-<version>-offline-<os>-<arch>.tar.zst` | The air-gapped bundle for a Linux host, built for the Linux legs only. |
| `release.json` | The release document: the version, each platform's archive with its download address and checksum, the image digests, the channel, the advisories and the revocation floor. |
| `release.json.sig` | An SSH signature over the release document, so `marula update --check --manifest release.json` verifies the same bytes the page carries. |
| `SHA256SUMS` and `SHA256SUMS.sig` | One combined list over every file above, and its signature. Useful for a mirror or a release page. |

Unpacked, a release directory holds:

```
marula                       the CLI (marula.exe on Windows)
installers/<kind>/           the Tauri bundle: .app and .dmg, .exe setup, .deb
installers/portable/         the installer app binary beside the deploy tree
apps/installer/dist/         the wizard front end, where `marula install --ui` looks
deploy/                      the compose files and the files they mount
LICENSE, README.md           what a redistribution carries
release.json                 this directory's own manifest
SHA256SUMS                   every file above, for `sha256sum -c`
```

The directory is the unit a release is reviewed as. The archive is the unit a
person downloads, and its checksum is what a signature covers.

Two more artifacts come from the same tag and do not appear in that table:
the container images and the Helm chart. `release-images` builds
`marula-core-api`, `marula-worker`, `marula-migrate` and `marula-web` for
`linux/amd64` and `linux/arm64`, joins each architecture pair into one manifest
and pushes it to `ghcr.io/marulahq/<image>:<tag>`. `release-chart` packages
`deploy/helm/marula` at the tag's version and pushes it to
`ghcr.io/marulahq/charts/marula:<version>`. The chart is the artifact a hosted
deployment points Argo at; `deploy/helm/test/hosted-values.yaml` is the values
document that deployment renders, and the chart CI renders it on every change.

The chart is immutable: `release-chart` refuses a version the registry already
holds, because a chart changing under a version someone pinned is an upgrade
nobody asked for. The image workflow does not refuse a re-run, because a release that
failed halfway has to be able to push again. The digest manifest, not the tag, is
what says which build a version actually produced.

## The tag is checked before anything publishes

`RELEASING.md` requires an annotated, signed tag, and `release-keys/allowed_signers` is the committed trust anchor. The `release-installer` workflow now checks that before images, archives, the manifest or the release page exist.

The `verify-tag` job fetches the tag object, refuses a lightweight tag, and runs `git verify-tag` against the allowed signers. A tag that fails never publishes. A pull request or a `workflow_dispatch` without a tag runs the job, writes in the summary that the check is skipped deliberately, and continues.

## The image digest manifest

A release publishes four container images, and the images run also writes one
JSON file that names them by digest:

```json
{
  "schema": "marula.images/1",
  "version": "0.4.0",
  "images": {
    "core-api": "ghcr.io/marulahq/marula-core-api@sha256:<64 hex digits>",
    "migrate": "ghcr.io/marulahq/marula-migrate@sha256:<64 hex digits>",
    "web": "ghcr.io/marulahq/marula-web@sha256:<64 hex digits>",
    "worker": "ghcr.io/marulahq/marula-worker@sha256:<64 hex digits>"
  }
}
```

`schema` names the document shape and `version` the release it belongs to.
`images` maps each published service to
`ghcr.io/marulahq/<image>@sha256:<digest>`. Those digests are the ones each
publish leg took from `buildx imagetools create --metadata-file`; none is read
back from a tag that can move afterwards. A map missing a service is refused in
the job that holds the list of what is missing.

The file is deterministic: keys sorted, two-space indent, one trailing newline.
Two runs over the same digests write the same bytes, so a diff between two
releases names only what changed.

`scripts/release/images.mjs` writes it with `--digest-manifest`, and
`.github/workflows/release-images.yml` uploads it as the `image-digests`
workflow artifact. That artifact expires after 90 days and is not attached to
the GitHub release. The attach job uploads every file in `dist/release`, and the
signed `SHA256SUMS` covers only `marula-<version>-*`, `SHA256SUMS-*` and
`release.json`, so a copy there would be an unsigned release asset. The durable
copy of the same digests is the `images` map in `release.json`, which ships with
every platform archive and is covered by the release key's signature.

Its consumer is tooling outside this repository's release path: a control plane
that records which images a tenant runs reads `images[service]` and pins that
reference. The bundle installer keeps reading `release.json`.

## The canonical image set

Four services are published, and each image runs one binary:

| Service | Image | Binary |
| --- | --- | --- |
| `core-api` | `ghcr.io/marulahq/marula-core-api` | `core-api` |
| `worker` | `ghcr.io/marulahq/marula-worker` | `worker` |
| `migrate` | `ghcr.io/marulahq/marula-migrate` | `marula-core-cli` |
| `web` | `ghcr.io/marulahq/marula-web` | the Next.js server |

**`migrate` runs the `marula-core-cli` binary inside the `marula-migrate`
image.** `marula-core-cli` is a binary name, not a published image: no
`ghcr.io/marulahq/marula-core-cli` exists, so anything that pulls it fails. A
chart's migration job, a runbook or a compose file that runs migrations pulls
`marula-migrate`.

`node scripts/release/images.mjs --self-test` compares the table above to a
literal in the script and fails when a service name, an image name or a binary
changes. It also refuses a digest map that carries a component outside the four.
Changing the published set is a decision recorded in both places, not a rename
that slips into a release.

## Where the signature comes from

Checksums are signed with the same SSH key that signs release tags. Its public
half belongs in `release-keys/allowed_signers`; the signing job refuses to
publish while that file has no key line. `RELEASING.md` carries the command and
the tag-signing commands. The private half is held as the
`MARULA_CHECKSUM_SIGNING_KEY` Actions secret and nowhere else.

The signature is an SSH signature in the `file` namespace, which is why
`ssh-keygen -Y verify` and `marula artifact verify` agree about it. The
workflow signs each list, then verifies its own signature against
`release-keys/allowed_signers` before the job can pass. A key that does not
match the allowed signers fails the job rather than producing an unusable
signature.

A release may also publish a second, post-quantum ML-DSA-65 signature as a
detached `<file>.mldsa` sidecar beside each signed list and `release.json`. Its
trust anchor is `release-keys/mldsa65.pub`, and the private seed is the optional
`MARULA_MLDSA_SIGNING_KEY` Actions secret in the `release` environment. The
publish job signs and re-verifies the sidecars with the release's own `marula`
binary when both the secret and an anchor key line exist. When the secret is
absent it writes a notice and publishes the SSH signatures alone; pull-request
runs never read the secret. The Ed25519 signature stays accepted, and
`marula artifact verify --mldsa-key` refuses a missing, malformed, or
non-verifying sidecar instead of counting it as verified. Key generation,
custody, and the refusal table are in
[release signing with ML-DSA-65](site/reference/release-signing.md).

Code signing is a separate matter and uses the platform's own credentials:
`APPLE_*` for macOS signing and notarisation, `WINDOWS_*` for Authenticode.
`tauri bundle` reads those and fails loudly rather than shipping something
unsigned. None of them live in this repository.

## Cutting a release

Follow `RELEASING.md` for the version bump and the signed tag. The workflow
starts from the tag.

```sh
git tag -s v0.3.1 -m "Marula Core v0.3.1"
git push origin v0.3.1        # the maintainer's call, not an agent's
```

On a `v*.*.*` tag each leg signs when its platform's certificate is present and
otherwise bundles unsigned (both platforms),
warning so the run summary and the release note carry it. A pull request or a
branch push never reads the secrets and always bundles unsigned.

The final `publish` job fetches every leg, writes `release.json` and the
combined `SHA256SUMS`, signs the lists, and re-verifies them. The `attach` job
then puts the whole set on the GitHub release for the tag. A release page that
does not exist yet is created as a **draft**, because writing the notes from the
changelog and choosing to publish are a person's decisions; the files are
attached either way, and a re-run replaces them with `--clobber` instead of
duplicating them.

## The release document

`release.json` is one document with two readers. The installer reads its
`images` map to pin the digests a bundle runs. `marula update` reads the same
file: the version it compares against the install, each platform's archive and
checksum, the channel, the advisories and `revoked_below`. One signed document
means an update cannot carry a document the installer never saw, and there is no
converter in the path where a field gets dropped.

`scripts/release/assemble.mjs --manifest` writes it after every leg has
assembled:

```sh
node scripts/release/assemble.mjs --manifest --version 0.4.0 --out dist/release \
  --commit "$GITHUB_SHA" --images dist/release/images.json \
  --channel stable --advisories advisories.json --revoked-below 0.3.0
```

Each platform entry carries the archive's download address, the same
`releases/download/v<version>/<file>` URL the bootstrap builds, and the
checksum from that platform's `SHA256SUMS-<os>-<arch>`, so the document and the
line the release job signs cannot describe different bytes. `--channel` defaults
to `stable`. `--advisories` takes a JSON array, or a document with an
`advisories` key, whose entries carry `id`, `severity` (`normal`, `high` or
`security`), `summary`, `affects` and `fixed_in`; a severity the updater cannot
order is refused rather than published. `--revoked-below` names the oldest
version that may still run. `--release-url` points the addresses at a mirror.

The automated pipeline passes the version, the commit and the images. Advisories
and a revocation floor are a per-release judgement, so a release that has
something to say is assembled with those flags, and the result is signed by the
same job. `SHA256SUMS` covers `release.json`, and the job signs `release.json`
itself as `release.json.sig`, so an operator's `marula update --check --manifest
release.json` verifies the same bytes the release page carries.

A manual run can rehearse the pipeline:

```sh
gh workflow run release-installer \
  --ref main \
  -f offline=false -f sign=false
```

The `offline` input adds the air-gapped bundles. They cost a full container
build of the workspace per architecture, which is why a pull request skips them
and a release does not.

## Verify a download by hand

The published version of this section, written for someone who is not reading the
repository, is [Check a release before you install
it](https://getmarula.com/docs/psa/v0.3/how-to/verify-a-release). The commands are
the same; that page also says what each failure means.

Four layers, each one cheap. Run them in a directory holding the files you
downloaded.

Check the signature over the checksum list first. Nothing below it means
anything until this passes:

```sh
ssh-keygen -Y verify \
  -f release-keys/allowed_signers \
  -I releases@getmarula.com \
  -n file \
  -s SHA256SUMS-linux-x64.sig < SHA256SUMS-linux-x64
```

A `Good "file" signature for releases@getmarula.com` line is the pass. The
same check through the CLI, which also checks every file the list names when
the file is present:

```sh
marula artifact verify \
  --sums SHA256SUMS-linux-x64 \
  --signature SHA256SUMS-linux-x64.sig \
  --key release-keys/allowed_signers
```

To require and check the optional ML-DSA-65 sidecar in the same pass, add
`--mldsa-key release-keys/mldsa65.pub`; `marula artifact verify-mldsa` checks
one detached sidecar on its own.

Check the archive itself against the signed line:

```sh
marula artifact checksum marula-0.3.1-linux-x64.tar.gz
grep 'marula-0.3.1-linux-x64.tar.gz' SHA256SUMS-linux-x64
```

The two hashes must match. Then unpack and check the tree:

```sh
tar -xzf marula-0.3.1-linux-x64.tar.gz
cd marula-0.3.1-linux-x64
sha256sum -c SHA256SUMS        # shasum -a 256 -c on a Mac without coreutils
```

The tree list is not signed on its own. It exists so an extracted release can
report a corrupted file by name. The signed line over the archive is the
security boundary, and the two together cover both.

## Install with the bootstrap

The bootstrap is one script, run from a file:

```sh
curl -fsSLO https://<release host>/bootstrap.sh
bash bootstrap.sh --base-url https://<release host>/v0.3.1/
```

`<release host>` is supplied by whoever publishes the release. Nothing in this
repository names a host, and the script refuses any base URL that is not
`https`.

What it does, stopping at the first failure: fetches `release.json` for the
version, the platform's checksum list and its signature, and the archive
itself. It downloads the archive before it checks the signature, so a verifier
that re-hashes every file its list names finds that file in place. It then
verifies the signature with an already trusted `marula`, compares the archive's
hash against the signed line, unpacks it, checks the tree's own list, and
installs the binary into `~/.local/bin` (`--install-dir` moves it).

It cannot verify with the binary it just downloaded, and it does not pretend
to. It uses the `marula` already on `PATH` (`--verifier` names another). With
none present it stops and prints the by-hand command above. It also refuses to
run when its own source is a pipe, so `curl … | sh` fails rather than working.

## Platform signatures: unsigned or self-signed for now

macOS and Windows artifacts ship **without a paid trust chain**. This is a
decision, not an oversight, and the run summary states the posture each leg
produced:

- macOS: with no Apple certificate the installer bundle is **unsigned**.
  `tauri bundle --no-sign` skips signing and nothing later signs the `.app`, so
  Gatekeeper warns on first open. A self-signed Apple-style certificate does not
  change that: it cannot be notarised, so the warning stays. The desktop app is
  different: its build script applies an ad-hoc signature, which is what that
  artifact carries.
- Windows: with a self-signed Authenticode certificate in `WINDOWS_CERTIFICATE`,
  the bundle is signed and stops being unsigned, but a machine that has not
  imported the certificate still shows "Unknown publisher". An organisation that
  wants a quiet install imports the exported `.cer` into its Trusted People
  store. Leave `WINDOWS_TIMESTAMP_URL` unset: a timestamp server would be a
  third party and a self-signed chain has none.
- Linux: no platform signature exists to add. A `.deb` carries no per-file
  signature, and the server install path does not run one: the archive and
  `bootstrap.sh` are trusted through the release key's signature over
  `SHA256SUMS`, which the `publish` job makes and re-verifies.

A tag no longer fails when a platform certificate is missing. It bundles with
the posture above and warns, so the release note can state it. `-f sign=true` on
a manual dispatch keeps the strict gate: it fails and names the missing secrets,
which is how a signed release is rehearsed.

What is true in every posture: the archive's checksum is signed with the release
key, `marula artifact verify` refuses a tampered file, and the update manifest
refuses an unsigned signature. The trust anchor covers the bytes; what a
platform signature adds is the operating system saying so without the user
running a verifier.

Turning the paid chain on is a configuration change plus credentials, not a code
change: `APPLE_*` for macOS signing and notarisation, a CA-issued
`WINDOWS_CERTIFICATE` for Windows. The signing step already reads them, so the
next tag after the secrets are set signs and notarises on its own. Nothing in
this repository needs editing for the switch, and the run summary states the
posture that release actually got.

## The offline bundle

`marula-<version>-offline-<os>-<arch>.tar.zst` is built for a Linux host that
cannot reach a registry. Inside:

```
marula-<version>-<os>-<arch>/   the release directory above
images.tar                      every image the compose file references
images.list                     their names
install-offline.sh              load the images, then `marula install --apply`
SHA256SUMS                      every file above
```

On the air-gapped host:

```sh
tar --zstd -xf marula-0.3.1-offline-linux-x64.tar.zst
cd marula-0.3.1-offline-linux-x64
sha256sum -c SHA256SUMS
./install-offline.sh --dir /srv/marula
```

The bundle pins `COMPOSE_PROJECT_NAME=marula` around both the save and the
install. Compose derives the image name of a service it builds from the project
name, so the pinned value is what makes the install find the loaded images
instead of deciding to build images it cannot build. Before it starts anything,
`install-offline.sh` checks that every name in `images.list` is loaded and
stops with the missing names if one is not.

Build one yourself with:

```sh
scripts/release/offline-bundle.sh --version 0.3.1 --os linux --arch x64
```

It reads the image list from `docker compose config --images` using
`deploy/dev.env` for interpolation only, so no resolved secret enters the
bundle. Pass `--skip-build` when the images are already in the local store.

## Package-manager channels

The release pipeline also renders the files the host package managers consume.
`scripts/release/packages.mjs` writes the Homebrew formula and cask and the
winget manifests from the published archives and their checksums. The Linux
package builders live beside it:

| Script | What it builds |
| --- | --- |
| `scripts/release/build-linux-packages.sh` | `marula` (CLI, deploy tree and installer app) and, when given a desktop `.deb`, `marula-desktop`, as `.deb` or `.rpm` |
| `scripts/release/repo-apt.sh` | the signed apt pool and `InRelease`/`Release.gpg` tree |
| `scripts/release/repo-rpm.sh` | the signed per-architecture dnf repository and `repomd.xml.asc` |
| `scripts/release/sign-repositories.sh` | runs both repository builders in Fedora 45 so the post-quantum signatures have Sequoia `sq` |
| `scripts/release/build-windows-package.sh` | the silent NSIS installer behind `winget install MarulaHQ.Marula` |
| `scripts/release/publish-homebrew.sh` | commits the generated formula/cask to `MarulaHQ/homebrew-tap` |
| `scripts/release/publish-packages.mjs` | merges the previous repository state and uploads it to R2 through `wrangler` |

Installing any package never pulls images, writes `marula.env`, or starts a
stack. The `marula` package recommends Docker and the GUI libraries instead of
requiring them, so a server can install the CLI without a desktop dependency
tree. `apt remove`, `apt purge` and `dnf remove` leave deployments and
`marula.env` in place; the installer app and CLI call `marula uninstall` for an
instance.

`.github/workflows/package-managers.yml` runs the generators and real lifecycle
tests on pull requests: a local Homebrew tap on macOS and Linux, signed apt and
dnf repositories in the supported containers on amd64/arm64 with an ephemeral
GPG key, the Windows NSIS installer, and `winget validate`. Release events build
from the published release assets. Before packaging, the release jobs verify
each core archive against its release-key-signed `SHA256SUMS-<os>-<arch>` and
require that list to name that archive. Desktop release build legs also write
and sign `SHA256SUMS-<os>-<arch>`, and desktop package jobs verify the selected
desktop asset against that signed list. The release workflows create drafts
only, so the `release: published` event is a human publish action rather than a
re-trigger from `GITHUB_TOKEN`.

Publication is skipped with a warning when a channel's credential is absent,
and the generated files stay on the run as workflow artifacts. A core `v*`
release owns the Homebrew formula, the CLI winget manifest and the `marula`
packages; a `desktop-v*` release owns the cask, the desktop winget manifest and
`marula-desktop`. The Windows validation job tests the built installer bytes
before the installer is attached to the public release; an existing asset with
different bytes is refused rather than replaced. Desktop release attachment
applies the same rule to every file it uploads.

The apt and dnf repositories are signed with two independent package keys. The
RSA-4096 OpenPGP v4 key still produces the classical metadata signatures and
the v4 signature on each new RPM. The OpenPGP v6 ML-DSA-87+Ed448 key adds
detached signatures beside the metadata and beside each new RPM:
`Release.pq.asc` and `InRelease.pq.asc` for apt, `repomd.xml.pq.asc` and
`recovery/current.pq.asc` for dnf, and `<package>.rpm.pq.asc` for RPMs. The
RPM itself keeps only the v4 signature, so a client that trusts only the
classical keyring still verifies updates. The public certificates are
`release-keys/package-gpg.asc` and `release-keys/package-pq.asc`, published in
the repositories as `marula-archive-keyring.asc` and
`marula-archive-keyring-pq.asc`.

Verify a detached post-quantum signature with `sq` or `sqv` against
`package-pq.asc`:

```sh
sq verify --key-store none --cert-store none \
  --signature-file dist/apt/dists/stable/Release.pq.asc \
  --signer-file release-keys/package-pq.asc dist/apt/dists/stable/Release
sq verify --key-store none --cert-store none \
  --signature-file dist/rpm/x86_64/marula-1.0.0-1.x86_64.rpm.pq.asc \
  --signer-file release-keys/package-pq.asc \
  dist/rpm/x86_64/marula-1.0.0-1.x86_64.rpm
```

The repository publisher runs once per release. With R2 credentials present it
reads the previous state directly from the bucket through authenticated
`wrangler` calls, so a stale or unavailable public endpoint cannot hide an
initialized channel or roll it back. It verifies the signed apt root, reads
`Packages` through the signed `by-hash` path, verifies signed dnf roots, and
merges only the publishing product's packages while preserving the other
product's packages. A first publication is accepted only when the bucket has no
signed root or keyring metadata. Existing package filenames stay in place:
identical or rebuilt same-name packages reuse the published bytes so immutable
cache entries do not change under clients. Fetching an existing dnf repository
also brings each RPM's `.rpm.pq.asc` sidecar with its package, so a
post-quantum publish keeps earlier signatures; only the explicit classical-only
upload deletes those sidecars. The apt repository sets
`Acquire-By-Hash` and uploads `InRelease` last. Dnf stores each complete signed
generation under an immutable `recovery/<digest>/<arch>/` path and uploads a
clearsigned `recovery/current.asc` manifest selecting both architectures
before replacing the live `repomd.xml` and its signature. A publisher reads the
selected generation through that single signed pointer, so an interrupted live
root replacement cannot leave one architecture ahead of the other.

Both repository publish jobs enter a durable publication queue held under
`refs/heads/package-publish-queue/` in the repository. Each package-bearing
release adds a waiting entry; only the first waiting entry may acquire the
publication turn by pushing an owner commit with a Git compare-and-swap lease.
A lower-numbered run arriving later waits for the current owner, and stale-owner
takeover updates the owner branch with a lease instead of deleting it, so a
delayed cleanup cannot remove a newer owner. A rerun supersedes an earlier
attempt of the same run. The job marks its ownership released and removes its
waiting entry when it ends; waiters remove waiting entries whose workflow run
has completed. This retains every overlapping release instead of relying on
GitHub Actions concurrency, which keeps only one pending job per group. Each
publisher waits for up to 40 minutes inside a 45-minute job, and the queue
needs a job token with `contents: write` and `actions: read`.

For release publishing the channels expect:

- `MARULA_PACKAGE_GPG_PRIVATE_KEY`, optionally `MARULA_PACKAGE_GPG_PASSPHRASE`:
  the RSA-4096 OpenPGP v4 key that signs apt and dnf repository metadata and
  RPMs. Its public half is committed at `release-keys/package-gpg.asc` and
  published at `apt.getmarula.com/marula-archive-keyring.asc` and
  `rpm.getmarula.com/marula-archive-keyring.asc` (the renderer also writes a
  `.gpg` keyring for apt). The signing container refuses a secret whose
  fingerprint differs from the committed anchor.
- `MARULA_PACKAGE_PQ_PRIVATE_KEY`: the OpenPGP v6 ML-DSA-87+Ed448 key that
  signs the detached post-quantum repository metadata signatures and each new
  RPM's detached `.pq.asc` signature. Its certificate is committed at
  `release-keys/package-pq.asc` and published as
  `marula-archive-keyring-pq.asc` in both repositories. If the secret is
  absent the repositories are published with the classical signatures only,
  stale post-quantum sidecars are removed, and the job logs a warning.
- `HOMEBREW_TAP_TOKEN`: a token with contents write on
  `MarulaHQ/homebrew-tap`.
- `WINGET_SUBMIT_TOKEN`: a GitHub token with `public_repo` that `wingetcreate
  submit` uses to open the manifest pull request on `microsoft/winget-pkgs`.
- `CLOUDFLARE_API_TOKEN` and `CLOUDFLARE_ACCOUNT_ID`: read and write access to
  the R2 buckets `marula-apt` and `marula-rpm`, exposed at `apt.getmarula.com`
  and `rpm.getmarula.com`. The buckets must exist before the first signed
  publish; an R2 read or write failure aborts the publish rather than replacing
  the repository with a one-version index.

The package signing keys are different trust roots from the SSH release key.
The release key signs archives and `SHA256SUMS`; the package keys sign
repository metadata and RPMs, and apt/dnf verify them through the documented
keyrings.

## Where the secrets live

Every value below is an Actions secret on the repository. None is in the
working tree, and a pull request from a fork cannot read them.

| Secret | What it is |
| --- | --- |
| `APPLE_CERTIFICATE` | Base64 of the Developer ID Application certificate and key, as `.p12`. |
| `APPLE_CERTIFICATE_PASSWORD` | The `.p12` password. |
| `APPLE_SIGNING_IDENTITY` | The identity string `codesign` should use. |
| `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` | The Apple account that submits the notarisation, its app-specific password, and the team id. |
| `WINDOWS_CERTIFICATE` | Base64 of the Authenticode `.pfx`. |
| `WINDOWS_CERTIFICATE_PASSWORD` | The `.pfx` password. |
| `WINDOWS_TIMESTAMP_URL` | The timestamp endpoint your certificate authority publishes. Empty means no timestamp. |
| `MARULA_CHECKSUM_SIGNING_KEY` | The private half of the release SSH key. |
| `MARULA_MLDSA_SIGNING_KEY` | Optional ML-DSA-65 release key seed (or expanded key), for the `<file>.mldsa` sidecars. |
| `TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | The updater channel key. Not required today, because this release config does not emit updater artifacts. |
| `MARULA_PACKAGE_GPG_PRIVATE_KEY`, `MARULA_PACKAGE_GPG_PASSPHRASE` | The RSA-4096 OpenPGP v4 key that signs the apt/dnf repositories and RPM packages. |
| `MARULA_PACKAGE_PQ_PRIVATE_KEY` | The OpenPGP v6 ML-DSA-87+Ed448 key for the post-quantum repository metadata and detached RPM signatures. |
| `HOMEBREW_TAP_TOKEN` | Contents-write token for the `MarulaHQ/homebrew-tap` repository. |
| `WINGET_SUBMIT_TOKEN` | Token used to submit the generated manifests to `microsoft/winget-pkgs`. |
| `CLOUDFLARE_API_TOKEN`, `CLOUDFLARE_ACCOUNT_ID` | R2 read/write credentials for the installer update channel and the `marula-apt`/`marula-rpm` buckets. |

## Decisions worth knowing

**Bundle targets are chosen per platform.** The base `installer/tauri.conf.json`
asks for `deb`, and `tauri.macos.conf.json` asks for `app` and `dmg`, and
`tauri.windows.conf.json` asks for the NSIS setup. `"targets": "all"` was the
wrong answer: on Linux it asks for an AppImage that needs tooling an arm64
runner does not have, and on Windows it asks for an MSI that needs WiX. Adding
a target is a one-line edit in the platform file, and `scripts/release/assemble.mjs`
already copies any bundle directory it finds.

**There is no desktop updater endpoint.** The installer ships no
`plugins.updater` block, so the desktop client does not update itself. The
installer's own `marula update --check --channel` reads a signed release
document from `updates.getmarula.com/installer/<channel>` (ADR 0039); it is an
explicit check, not an updater, and it installs nothing. A release that wants to
be visible to that check publishes the channel document last, after the
artifact, its checksums and the signed `release.json` exist.

**`deploy/dev.env` is not in the bundle.** It marks a dev-posture stack and
holds the repository's published dev values. An install writes its own
`marula.env` from the plan, so shipping the dev marker would only invite a
deployment that trusts a public secret.

**The bundle carries all of `deploy/`.** The compose files mount
`pooler/pgbouncer.ini`, `garage.toml` and the observability configs by relative
path. Shipping the two compose files alone would produce a directory that
renders but cannot start.

## Rehearse it locally

The assembler needs a built binary and the built wizard, and it refuses by name
when either is missing:

```sh
pnpm --dir apps/installer build
cargo build --release -p marula-core-cli
node scripts/release/assemble.mjs --version 0.3.1 --os linux --arch x64
```

Its own checks run without any of that:

```sh
node scripts/release/assemble.mjs --self-test
bash -n scripts/release/*.sh
shellcheck -S warning scripts/release/*.sh
```
