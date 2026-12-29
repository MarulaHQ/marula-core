#!/usr/bin/env bash
# Validate the committed package signing anchors.
#
#   scripts/release/test-package-anchors.sh
#
# Runs where `gpg` and Sequoia `sq` are available (the Fedora container in CI).
# The classical anchor must be a public-only RSA key of at least 4096 bits; the
# post-quantum anchor must be a public-only ML-DSA-87+Ed448 certificate.
set -euo pipefail

die() { printf 'test-package-anchors: %s\n' "$*" >&2; exit 1; }

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
GPG_ANCHOR="$ROOT/release-keys/package-gpg.asc"
PQ_CERT="$ROOT/release-keys/package-pq.asc"
for tool in gpg sq; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done
for anchor in "$GPG_ANCHOR" "$PQ_CERT"; do
  [ -f "$anchor" ] || die "missing anchor: $anchor"
  if grep -q 'PRIVATE KEY' "$anchor"; then
    die "$anchor contains private key material"
  fi
done

gpg --batch --show-keys --with-colons "$GPG_ANCHOR" > /dev/null 2>&1 ||
  die "package-gpg.asc is not a parseable OpenPGP public key"
GPG_COLONS=$(gpg --batch --show-keys --with-colons "$GPG_ANCHOR")
printf '%s\n' "$GPG_COLONS" |
  awk -F: '
    /^pub:/ { pubs++; if ($4 != 1 || $3 < 4096) bad = 1 }
    /^fpr:/ { fprs++ }
    END { exit !(pubs > 0 && fprs > 0 && !bad) }
  ' || die "package-gpg.asc must be one or more RSA >= 4096 public keys"

PQ_INSPECT=$(sq inspect "$PQ_CERT")
printf '%s\n' "$PQ_INSPECT" | grep -q '^.*: OpenPGP Certificate\.' ||
  die "package-pq.asc is not an OpenPGP certificate"
printf '%s\n' "$PQ_INSPECT" | grep -q 'Public-key algo: ML-DSA-87+Ed448' ||
  die "package-pq.asc is not ML-DSA-87+Ed448"

echo "package anchors: ok"
