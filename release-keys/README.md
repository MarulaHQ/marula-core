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

## Package repository keys: `package-gpg.asc` and `package-pq.asc`

`package-gpg.asc` is the RSA-4096 OpenPGP v4 package signing key with
fingerprint `BB8FD327173D6346B027B31BC7D9694732EAEC4F`, created on 2026-12-29
and valid until 2029-12-28. The private half lives as the
`MARULA_PACKAGE_GPG_PRIVATE_KEY` Actions secret, with an optional
`MARULA_PACKAGE_GPG_PASSPHRASE`. The repository builder imports the secret and
refuses to continue when its fingerprint differs from this file.

`package-pq.asc` is the OpenPGP v6 ML-DSA-87+Ed448 certificate with fingerprint
`C380C63ED6D7F4E94F34087BC03C2AB34CAEAD3BACC981A8824DA5B2D610ACD6` and signing
subkey `B5E54EDDA0F883CDA74F494D2438ABCBA0A4EF9E0D6A8E08AA94A251DBE4FB04`,
created with Sequoia PGP on the same date and valid until 2029-12-28. The
private half lives as the `MARULA_PACKAGE_PQ_PRIVATE_KEY` Actions secret. It
signs the detached apt and dnf metadata signatures and the detached per-RPM
signatures defined in RFC 9980.

Keep both private keys in the secret store. Do not put either key in the
repository. Rotation adds the new key file under a new name or extends the
verification instructions, publishes the new keyring, and keeps the previous
classic keyring available for older package clients.

## ML-DSA-65 anchor: `mldsa65.pub`

`mldsa65.pub` is the optional post-quantum trust anchor. A release can publish a
second detached ML-DSA-65 signature beside each signed list and `release.json`
as `<file>.mldsa`; plugin catalogs can carry `mldsa_signature` inside
`artifact.signature`. The Ed25519/SSH signature remains accepted and remains
required for release publication, while a release without ML-DSA sidecars
still verifies exactly as before. To check the SSH signature during
verification, pass both `--signature` and `--key`; with only `--mldsa-key` the
Ed25519/OpenSSH leg is skipped.

The file ships with no key line. The maintainer generates the key once:

```sh
tmp="$(mktemp -d)"
if ! marula artifact keygen \
  --out ~/.marula-release/mldsa65.secret \
  --public-out "$tmp/mldsa65.pub"; then
  rm -rf "$tmp"
  exit 1
fi
printf 'releases@getmarula.com %s\n' "$(cat "$tmp/mldsa65.pub")" \
  >> release-keys/mldsa65.pub
rm -rf "$tmp"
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

Rotation works like the SSH anchor: add the new line beside the old one and
keep both for one release so already-published sidecars still verify, then
remove the old line. The verifier reads every key line in the file and accepts
a signature that matches any of them, and the publish job verifies its
sidecars against that same set. A configured ML-DSA-65 key makes the signature
required when verifying with `--mldsa-key` and in `plugin-host`: a missing or
malformed sidecar is refused, never skipped.

The signing and verification commands are documented in
[`docs/site/reference/release-signing.md`](../docs/site/reference/release-signing.md).
