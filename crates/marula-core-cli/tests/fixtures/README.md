# Fixtures

`release.json` is the release-set document `scripts/release/assemble.mjs`
writes, not a hand-written JSON file. The update tests read it so that a change
to the assembler which the updater cannot parse fails a test rather than a
release.

It was produced with:

```sh
mkdir -p assets
printf 'fixture linux archive\n' > assets/marula-0.4.0-linux-x64.tar.gz
printf 'fixture macos archive\n' > assets/marula-0.4.0-macos-arm64.tar.gz
printf 'fixture offline bundle\n' > assets/marula-0.4.0-offline-linux-x64.tar.zst
shasum -a 256 assets/marula-0.4.0-linux-x64.tar.gz \
  | awk '{ print $1 "  marula-0.4.0-linux-x64.tar.gz" }' > assets/SHA256SUMS-linux-x64
shasum -a 256 assets/marula-0.4.0-macos-arm64.tar.gz \
  | awk '{ print $1 "  marula-0.4.0-macos-arm64.tar.gz" }' > assets/SHA256SUMS-macos-arm64
# assets/images.json: the four services pinned to a digest.
# assets/advisories.json: one security advisory, fixed in 0.4.0.
node scripts/release/assemble.mjs --manifest --version 0.4.0 --out assets \
  --commit 0123456789abcdef0123456789abcdef01234567 \
  --images assets/images.json --advisories assets/advisories.json \
  --revoked-below 0.3.0
```

The archive bytes are fake, so their checksums are not the checksums of a real
archive. Everything else is what the pipeline produces: the two platform
assets, the download address each carries, the image map, the advisory and the
revocation floor.
