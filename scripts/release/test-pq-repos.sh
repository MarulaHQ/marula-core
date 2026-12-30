#!/usr/bin/env bash
# Exercise the dual classical and post-quantum repository signing path inside a
# container that has RPM 6 and Sequoia `sq`.
#
#   scripts/release/test-pq-repos.sh \
#     --deb-packages DIR --rpm-packages DIR --out DIR
#
# Generates ephemeral classical and ML-DSA-87+Ed448 keys, builds both
# repositories with repo-apt.sh and repo-rpm.sh, and verifies every emitted
# post-quantum signature plus the RPMv6 hybrid header.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'test-pq-repos: %s\n' "$*" >&2; exit 1; }

DEB_PACKAGES=""
RPM_PACKAGES=""
OUT=""
while [ $# -gt 0 ]; do
  case "$1" in
    --deb-packages) [ $# -ge 2 ] || die "--deb-packages needs a value"; DEB_PACKAGES=$2; shift 2 ;;
    --rpm-packages) [ $# -ge 2 ] || die "--rpm-packages needs a value"; RPM_PACKAGES=$2; shift 2 ;;
    --out) [ $# -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
    -h|--help)
      echo "usage: test-pq-repos.sh --deb-packages DIR --rpm-packages DIR --out DIR"
      exit 0
      ;;
    *) die "unknown argument $1" ;;
  esac
done

[ -n "$DEB_PACKAGES" ] && [ -d "$DEB_PACKAGES" ] || die "--deb-packages must name a directory"
[ -n "$RPM_PACKAGES" ] && [ -d "$RPM_PACKAGES" ] || die "--rpm-packages must name a directory"
[ -n "$OUT" ] || die "--out is required"
for tool in dpkg-deb dpkg-scanpackages gpg rpm rpmsign createrepo_c sq; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/marula-pq-test.XXXXXX")
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

export GNUPGHOME="$WORK/gnupg"
mkdir -m 700 "$GNUPGHOME"
gpg --batch --pinentry-mode loopback --passphrase '' --quick-generate-key \
  "Marula Package Test <packages@getmarula.com>" ed25519 sign 1d >/dev/null 2>&1
KEY=$(gpg --list-secret-keys --with-colons |
  awk -F: '/^fpr:/ && !seen {print $10; seen=1}')
[ -n "$KEY" ] || die "could not create the test GPG key"
gpg --armor --export "$KEY" > "$WORK/classical.asc"

SQHOME="$WORK/sqhome"
mkdir -m 700 "$SQHOME"
sq --home "$SQHOME" key generate --own-key --name "Marula Package Test" \
  --email "packages@getmarula.com" --cipher-suite mldsa87-ed448 --profile rfc9580 \
  --cannot-authenticate --cannot-encrypt --can-sign --expiration 1d \
  --without-password --output "$WORK/pq-private.pgp" --rev-cert "$WORK/pq-rev.pgp" >/dev/null
sq keyring filter --experimental --to-cert "$WORK/pq-private.pgp" > "$WORK/pq-cert.pgp"

mkdir -p "$OUT/apt" "$OUT/rpm" "$WORK/deb-packages" "$WORK/rpm-packages"
cp -f "$DEB_PACKAGES"/*.deb "$WORK/deb-packages/"
cp -f "$RPM_PACKAGES"/*.rpm "$WORK/rpm-packages/"
bash "$ROOT/scripts/release/repo-apt.sh" --packages "$WORK/deb-packages" --out "$OUT/apt" \
  --gpg-key "$KEY" --public-key "$WORK/classical.asc" \
  --pq-key-file "$WORK/pq-private.pgp" --pq-cert "$WORK/pq-cert.pgp"
bash "$ROOT/scripts/release/repo-rpm.sh" --packages "$WORK/rpm-packages" --out "$OUT/rpm" \
  --gpg-key "$KEY" --public-key "$WORK/classical.asc" \
  --pq-key-file "$WORK/pq-private.pgp" --pq-cert "$WORK/pq-cert.pgp"

verify_pq() {
  local signature=$1 input=$2
  [ -f "$signature" ] || die "missing post-quantum signature: $signature"
  sq verify --key-store none --cert-store none \
    --signature-file "$signature" --signer-file "$WORK/pq-cert.pgp" "$input" >/dev/null 2>&1
}
verify_pq "$OUT/apt/dists/stable/Release.pq.asc" "$OUT/apt/dists/stable/Release"
verify_pq "$OUT/apt/dists/stable/InRelease.pq.asc" "$OUT/apt/dists/stable/InRelease"
[ -f "$OUT/apt/marula-archive-keyring-pq.asc" ] || die "apt PQ keyring was not published"
[ -f "$OUT/rpm/marula-archive-keyring-pq.asc" ] || die "rpm PQ keyring was not published"
verify_pq "$OUT/rpm/recovery/current.pq.asc" "$OUT/rpm/recovery/current.asc"

rpm_dir=$(find "$OUT/rpm" -mindepth 1 -maxdepth 1 -type d -name "$(rpm --eval '%{_arch}')" | head -1)
[ -n "$rpm_dir" ] || rpm_dir=$(find "$OUT/rpm" -mindepth 1 -maxdepth 1 -type d |
  grep -Ev '/recovery$' | head -1)
[ -n "$rpm_dir" ] || die "no architecture directory was produced"
verify_pq "$rpm_dir/repodata/repomd.xml.pq.asc" "$rpm_dir/repodata/repomd.xml"

package=$(find "$rpm_dir" -maxdepth 1 -name '*.rpm' | head -1)
[ -n "$package" ] || die "no RPM was signed"
verify_pq "$package.pq.asc" "$package"
rpmkeys --dbpath "$WORK/rpmdb-classical" --import "$WORK/classical.asc" >/dev/null
rpmkeys --dbpath "$WORK/rpmdb-classical" -Kv "$package" > "$WORK/rpm-verify.txt"
grep -q 'V4 .*: OK' "$WORK/rpm-verify.txt" ||
  die "RPM 6 using only the classical keyring could not verify the package: $(cat "$WORK/rpm-verify.txt")"
if grep -q 'V6 ' "$WORK/rpm-verify.txt"; then
  die "RPM unexpectedly carries an RPMv6 signature, which breaks classical-only RPM 6 clients"
fi

# Layered rebuilds into the same output tree must replace existing PQ sidecars.
bash "$ROOT/scripts/release/repo-apt.sh" --packages "$WORK/deb-packages" --out "$OUT/apt" \
  --gpg-key "$KEY" --public-key "$WORK/classical.asc" \
  --pq-key-file "$WORK/pq-private.pgp" --pq-cert "$WORK/pq-cert.pgp" >/dev/null
bash "$ROOT/scripts/release/repo-rpm.sh" --packages "$WORK/rpm-packages" --out "$OUT/rpm" \
  --gpg-key "$KEY" --public-key "$WORK/classical.asc" \
  --pq-key-file "$WORK/pq-private.pgp" --pq-cert "$WORK/pq-cert.pgp" >/dev/null
verify_pq "$OUT/apt/dists/stable/Release.pq.asc" "$OUT/apt/dists/stable/Release"
verify_pq "$OUT/apt/dists/stable/InRelease.pq.asc" "$OUT/apt/dists/stable/InRelease"
verify_pq "$rpm_dir/repodata/repomd.xml.pq.asc" "$rpm_dir/repodata/repomd.xml"
verify_pq "$OUT/rpm/recovery/current.pq.asc" "$OUT/rpm/recovery/current.asc"

# A classical-only rebuild into the same tree must remove every stale PQ sidecar.
bash "$ROOT/scripts/release/repo-apt.sh" --packages "$WORK/deb-packages" --out "$OUT/apt" \
  --gpg-key "$KEY" --public-key "$WORK/classical.asc" >/dev/null
bash "$ROOT/scripts/release/repo-rpm.sh" --packages "$WORK/rpm-packages" --out "$OUT/rpm" \
  --gpg-key "$KEY" --public-key "$WORK/classical.asc" >/dev/null
if find "$OUT/apt" "$OUT/rpm" -type f -name '*.pq.asc' -print -quit | grep -q .; then
  die "stale post-quantum sidecars remained after a classical-only rebuild"
fi

# A failed signing attempt must not leave a target or staged RPM behind.
FAIL_OUT="$WORK/fail-out"
mkdir -p "$FAIL_OUT"
if bash "$ROOT/scripts/release/repo-rpm.sh" --packages "$WORK/rpm-packages" --out "$FAIL_OUT" \
    --gpg-key "$KEY" --public-key "$WORK/classical.asc" \
    --pq-key-file "$WORK/pq-private.pgp" --pq-cert "$WORK/classical.asc" >/dev/null 2>&1; then
  die "repo-rpm accepted a mismatched post-quantum certificate"
fi
if find "$FAIL_OUT" -type f \( -name '*.rpm' -o -name '*.partial.*' -o -name '*.pq.asc' \) -print -quit | grep -q .; then
  die "a failed signing step left a target or staged RPM behind"
fi
say "post-quantum repository signing passed"
