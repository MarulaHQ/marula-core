# Release keys

This directory holds the public trust anchors for release artifacts and plugin
catalogs. Private halves live only in release secrets and maintainer custody.

## Ed25519 / SSH anchor: `allowed_signers`

`allowed_signers` is the trust anchor for the existing release signature: the
signature over a release's `SHA256SUMS` and the signature on a release tag are
both checked against the key line in this file.

Before the first release the maintainer generates the release key, registers
it, and commits its public half:

```sh
ssh-keygen -t ed25519 -C releases@getmarula.com -f ~/.ssh/marula-release-2026
printf 'releases@getmarula.com %s\n' "$(cat ~/.ssh/marula-release-2026.pub)" \
  >> release-keys/allowed_signers
```

The private half is held as the `MARULA_CHECKSUM_SIGNING_KEY` Actions secret and
nowhere else. The signing job in `.github/workflows/release-installer.yml`
refuses to publish while this file has no key line, because an artifact nobody
can verify should not exist.

Rotation keeps the previous line for one release, so artifacts signed before the
rotation still verify, then removes it.

## ML-DSA-65 anchor: `mldsa65.pub`

`mldsa65.pub` is the optional post-quantum trust anchor. A release can publish a
second detached ML-DSA-65 signature beside each signed list and `release.json`
as `<file>.mldsa`; plugin catalogs can carry `mldsa_signature` inside
`artifact.signature`. The Ed25519/SSH signature remains accepted and remains
required, and a release without ML-DSA sidecars still verifies exactly as
before.

The file ships with no key line. The maintainer generates the key once:

```sh
marula artifact keygen \
  --out ~/.marula-release/mldsa65.secret \
  --public-out /tmp/mldsa65.pub
printf 'releases@getmarula.com %s\n' "$(cat /tmp/mldsa65.pub)" \
  >> release-keys/mldsa65.pub
```

`keygen` writes the secret seed with mode 0600 and refuses to overwrite an
existing file. Keep the secret offline in the password manager and in the
`release` environment's `MARULA_MLDSA_SIGNING_KEY` Actions secret; remove the
temporary public-key copy after committing the anchor line. Never commit the
secret, paste it into an issue, or pass it as a command-line argument — the
signing commands accept a path only.

The publish job signs the sidecars only when `MARULA_MLDSA_SIGNING_KEY` is set
and this file carries a `mldsa65:` key line. If the secret is set and the anchor
is missing, the job fails rather than publishing signatures nobody can verify.
On a pull request the publish job does not run and the secret is not read.

Rotation works like the SSH anchor: add the new line, keep the old line for one
release so already-published sidecars still verify, then remove it. A configured
ML-DSA-65 key makes the signature required when verifying with `--mldsa-key`
and in `plugin-host`: a missing or malformed sidecar is refused, never skipped.

The signing and verification commands are documented in
[`docs/site/reference/release-signing.md`](../docs/site/reference/release-signing.md).
