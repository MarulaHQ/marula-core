# Releasing

## Versioning

Semantic versioning, `0.x` until GA. Pre-1.0 a **minor** bump may include breaking
changes, but only with an upgrade note in `CHANGELOG.md` and, when a migration is
involved, upgrade documentation. A breaking database migration additionally requires
the `--breaking` flag and fails CI without it (see `CONTRIBUTING.md`).

## Tag format

`vX.Y.Z` — annotated **and signed**. Not a lightweight tag. The release
pipeline accepts only plain `X.Y.Z` versions: prerelease and build metadata
suffixes are refused at the tag resolver and by the image and installer
validators.

- **Tagger identity:** `Marula Core <releases@getmarula.com>`, not a personal key.
- **Signing:** an SSH signing key, or a GPG key, belonging to that identity. The release
  key and its fingerprint are below, and `release-keys/allowed_signers` carries the same
  binding so a clean clone can verify a tag without local setup.
- **Immutability:** the `v*` ruleset blocks tag updates and deletions. A published tag
  is a promise; if a release is wrong, publish the next one.

### The release key

An SSH signing key created for this purpose, used for nothing else, and registered on the
maintainer's account. **The repository does not carry the key, and it carries no placeholder
for one.** A public key committed as a stand-in is worse than no key at all: it tells an
operator which key to trust while being a key nobody holds.

Before the first release, the maintainer creates the key and commits its public half:

```sh
ssh-keygen -t ed25519 -C releases@getmarula.com -f ~/.ssh/marula-release-2026
printf 'releases@getmarula.com %s\n' "$(cat ~/.ssh/marula-release-2026.pub)" \
  >> release-keys/allowed_signers
ssh-keygen -l -f ~/.ssh/marula-release-2026.pub    # the fingerprint to publish
```

`release-keys/allowed_signers` started with no key line, and the signing job in
`.github/workflows/release-installer.yml` refuses to publish until one is added. That is the
intended state: a release nobody can verify is not a release. The file now carries the key
generated on 2026-10-28, so this section is the record of how it got there, not a step to
repeat.

The same public line is what a clean clone uses to verify a tag, which is why it is committed
rather than only published on the release page.

The year in the filename is the rotation: a new key gets a new name, and the old
line stays in `allowed_signers` for one release.

Sign a tag, with the key loaded in the agent or a passphrase prompt to answer:

```
GIT_COMMITTER_NAME="Marula Core" GIT_COMMITTER_EMAIL="releases@getmarula.com" \
  git -c user.signingkey=~/.ssh/marula-release-2026.pub tag -s vX.Y.Z -m "Marula Core vX.Y.Z"
```

Verify one in any clone:

```
git -c gpg.ssh.allowedSignersFile=release-keys/allowed_signers verify-tag vX.Y.Z
```

An SSH key is not cryptographically bound to an address, so the identity above is asserted
twice: by the tagger fields on the tag, and by the binding in `release-keys/allowed_signers`.

Treat it as a release credential: it signs tags and nothing else, it is registered on GitHub
as a signing key rather than an authentication key, and its private half never enters the
repository. A signature proves which key signed, not who held it.

## Steps

1. **Land everything.** `main` green, no open release blockers.
2. **Changelog.** Move `[Unreleased]` bullets under the new version and date. Bullets
   say what changed for the user, never which wave or lane did it. Fetch the tags first
   (`git fetch origin --tags`): `apply` and `tidy` rebuild the compare links from them, and
   both refuse to rewrite a link the file already carries when this clone has no tag for it.
3. **Version bump.** `Cargo.toml`, `package.json` and any other manifest that carries
   the version, in one commit: `chore(release): vX.Y.Z`.
4. **Tag, signed, from the project identity.**

   ```
   git tag -s vX.Y.Z -m "Marula Core vX.Y.Z" -u <releases@getmarula.com key>
   git verify-tag vX.Y.Z
   ```

5. **Push** `main` and the tag.
6. **Release notes** on GitHub: the changelog section verbatim, plus a "Breaking"
   heading when there is one, and the database-migration note. The tag's workflow
   attaches the files and creates the page as a draft when it is absent, so this
   step may be "edit the draft and state the signing posture". Do not publish
   yet: step 8 checks the artefacts first.
7. **Images.** The tag's `release-installer` run builds and pushes
   `ghcr.io/marulahq/marula-<component>:X.Y.Z`, then merges the digests into the
   platform archives and the release manifest. GHCR owner names are lowercase, so
   the registry path is `marulahq` even though the organisation is `MarulaHQ`.
   The tag is the version without its leading `v`: `v0.4.0` publishes `0.4.0`.
   On the first release that publishes images, open each package's settings and
   make it public, or a self-hoster's pull fails with `unauthorized`.
8. **Verify the artefacts** a user would get: pull the image, run the documented
   self-host path, confirm the version endpoint reports `vX.Y.Z`.
9. **The binary and the installers.** The `v*.*.*` tag runs the
   `release-installer` workflow, which builds and signs them, then attaches the
   whole set to the release page for that tag. If no release page exists yet the
   `attach` job creates a draft with the files already on it; paste the
   changelog section into the draft and state the signing posture per platform.
   Publish the draft here, once step 8 has checked the artefacts. `docs/release.md`
   covers what each file is and how to check a download by hand.

## Sign after a history rewrite, never before

A rewrite (identity change, file exclusion) changes every commit SHA and invalidates any
tag created earlier. If a rewrite is planned, tag afterwards.

## What the older tags carry

Published tags are immutable here, so this is the record of what was already
done and what cannot be undone. Read it before treating an old tag as a
counter-example.

- **`v0.3.4`–`v0.4.0` are annotated but unsigned.** They predate the signing
  rule above. From `v0.5.0` onward every tag verifies against
  `release-keys/allowed_signers`.
- **`v0.5.0` and `v0.6.0` have no release page.** Their `release-installer` runs
  failed in the offline-bundle jobs, so no files were attached, and the `attach`
  job creates the page only when it has files to put on it. `v0.6.0` published
  three of its four images; `v0.5.0` published none.
- **`v0.1.0`–`v0.3.1` were never tagged.** Their changelog sections stay for the
  record and carry no link, because a compare URL naming an untagged version is
  a 404. `node scripts/release-note.mjs tidy` enforces that rule.
- **`v0.7.0` is tagged and unpublished.** Its builder image pinned Rust below the
  floor the dependency graph needs, so the tag produced no artifacts; 0.7.1
  shipped the same content and is the first release whose image a pull request
  builds before the tag exists.
- **`v0.7.3` was never tagged.** 0.8.0 superseded it before the tag was pushed,
  so its changelog section stays for the record and carries no link.

The desktop shell has no `desktop-v*` tag yet. `release-desktop.yml` takes one
when the first desktop release is cut.
