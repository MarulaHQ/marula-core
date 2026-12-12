# ADR 0039: An explicit update check is not a background call

Date: 2026-12-13 · Status: Accepted · Issues: [#281]

## Context

ADR 0027 says the installer may not phone home. That promise is why a wizard
built for 0.7.2 cannot learn that 0.9.0 exists, and why an operator has to
copy `release.json` and its signature from the release page before `marula
update --check` can say anything.

Those are different acts. A background call reports on a person who did not ask.
An explicit check answers a question a person asked. This ADR amends ADR 0027
for the second one only.

## Decision

### 1. The check is started by a person

Nothing contacts the network at start-up, on a timer, or when a screen opens.
`marula update --check --channel stable` and the installer's **Check for
updates** button are the two ways to start it. The installer still works with
the network down, and `--manifest` still reads a local document.

### 2. The request carries the platform and the version

One `GET` goes to
`https://updates.getmarula.com/installer/<channel>?platform=<os>-<arch>&version=<installed>`.

The query carries the platform and the installed version. It carries no install
id, no hostname, no username, no organisation and no telemetry. A test asserts
that no other field is sent. The host is the same deployment the desktop updater
uses (ADR 0028 §5). The installer route is a path on it, not a second service.

### 3. The answer is signed, and the check verifies it

The host answers `204` when the channel has nothing for that platform, or `200`
with one JSON envelope:

```json
{
  "schema": "marula.channel/1",
  "manifest": "<the release.json bytes, as text>",
  "signature": "<the OpenSSH signature over exactly those bytes>"
}
```

The client verifies the signature over the `manifest` string before it parses
the document. A signature that does not hold is a refusal, not a warning. An
older or newer envelope schema is refused rather than half-read.

Trust is the release key this repository commits: `release-keys/allowed_signers`
is compiled into the binary, and `--key <allowed_signers>` or a bundle's own
`allowed_signers` beside the install overrides it. A key changed by a pull
request is visible in that diff. A key fetched from the host being checked would
not be a trust root at all.

### 4. A check installs nothing

`--channel` is a reporting mode. Applying an update still needs an unpacked
`--release` directory, because the compose files and image digests have to be on
disk before anything can run. `--channel --apply` is refused with that sentence
rather than silently downloading an archive.

### 5. The pointer is published last

The release pipeline publishes the channel document after the artifact, its
checksums and the signed `release.json` exist. A failed publish leaves the
previous pointer, so a check never offers a version whose bytes are not there.
Staging and rollback are properties of the host, like the desktop channel.

### 6. The app uses the same route and verifier

The installer's check goes through the same client and the same signature check.
A result names the version and the advisories. Nothing installs until a person
confirms. An app older than the install refuses to write, per [#280], rather
than guessing at a record schema it does not know.

The app does not update itself. It has no updater of its own and no background
channel, so the version guard is the safe fallback when the app and the install
disagree. Self-update would be a second distribution path with its own key and
rollback, and this decision does not start one.

## Consequences

- An operator without a hand-copied manifest can still ask what is available.
- The project runs one update host for the desktop app and the installer.
- A release without a channel document is invisible to `--channel` and still
  visible to `--manifest`.
- The channel cannot be tested in `marula` without a fixture endpoint, so the
  test suite carries one and asserts the query exactly.
- A release signed with a key that is not in `release-keys/allowed_signers` is
  refused by every check until the rotation lands.
- Publishing the route on the host is a deployment act on the private control
  plane. Until that leg exists, `--channel` refuses at the HTTP status rather
  than pretending the channel is empty.

## Alternatives

| Option | Why not |
|---|---|
| Poll on launch, like a desktop updater | It reports on a person who did not ask, and ADR 0027 rules it out. |
| Embed the release key in the binary | The key this repository commits is public and reviewed in a diff, so it is pinned there. A key fetched from the host would not be a trust root. |
| Send the install id or hostname | It identifies a customer, which an update check never needs. |
| Let `--channel --apply` download the archive | The archive is a bundle, not an install. It has to be unpacked and inspected first. |
| Serve the document unsigned over TLS | TLS authenticates the host, not the release. The signature is the release's. |

[#280]: https://github.com/MarulaHQ/marula-core/issues/280
[#281]: https://github.com/MarulaHQ/marula-core/issues/281
