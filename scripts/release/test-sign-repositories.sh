#!/usr/bin/env bash
# Exercise sign-repositories.sh end to end with ephemeral keys.
#
#   scripts/release/test-sign-repositories.sh \
#     --deb-packages DIR --rpm-packages DIR [--work DIR]
#
# Generates a throwaway classical GPG key and ML-DSA-87+Ed448 key in a Fedora
# container, runs sign-repositories.sh with temporary anchors, checks the
# post-quantum artifacts, and confirms a mismatched classical anchor is refused.
# Requires Docker and must run from the repository root.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'test-sign-repositories: %s\n' "$*" >&2; exit 1; }

DEB_PACKAGES=""
RPM_PACKAGES=""
WORK="dist/sign-repositories-test"
while [ $# -gt 0 ]; do
  case "$1" in
    --deb-packages) [ $# -ge 2 ] || die "--deb-packages needs a value"; DEB_PACKAGES=$2; shift 2 ;;
    --rpm-packages) [ $# -ge 2 ] || die "--rpm-packages needs a value"; RPM_PACKAGES=$2; shift 2 ;;
    --work) [ $# -ge 2 ] || die "--work needs a value"; WORK=$2; shift 2 ;;
    -h|--help)
      echo "usage: test-sign-repositories.sh --deb-packages DIR --rpm-packages DIR [--work DIR]"
      exit 0
      ;;
    *) die "unknown argument $1" ;;
  esac
done

[ -n "$DEB_PACKAGES" ] && [ -d "$DEB_PACKAGES" ] || die "--deb-packages must name a directory"
[ -n "$RPM_PACKAGES" ] && [ -d "$RPM_PACKAGES" ] || die "--rpm-packages must name a directory"
case "$WORK" in
  ""|/*|*..*) die "--work must be a relative path under the repository" ;;
esac
[ -f scripts/release/sign-repositories.sh ] || die "run from the repository root"
command -v docker >/dev/null 2>&1 || die "docker is required"

ROOT=$(pwd)
cleanup() {
  docker run --rm -v "$ROOT:/work" fedora:45 rm -rf "/work/$WORK" >/dev/null 2>&1 || true
}
trap cleanup EXIT
rm -rf "$WORK"
mkdir -p "$WORK/keys" "$WORK/out/apt" "$WORK/out/rpm"

docker run --rm -v "$ROOT/$WORK/keys:/keys" fedora:45 bash -c '
  set -euo pipefail
  dnf -q install -y --setopt=install_weak_deps=False gnupg2 sequoia-sq >/dev/null
  export GNUPGHOME=/tmp/gnupg
  mkdir -m 700 "$GNUPGHOME"
  gpg --batch --pinentry-mode loopback --passphrase "" \
    --quick-generate-key "Marula Package Test <packages@getmarula.com>" ed25519 sign 1d >/dev/null 2>&1
  key=$(gpg --list-secret-keys --with-colons |
    awk -F: "/^fpr:/ && !seen {print \$10; seen=1}")
  gpg --armor --export-secret-keys "$key" > /keys/gpg-private.asc
  gpg --armor --export "$key" > /keys/gpg-public.asc
  mkdir -m 700 /tmp/sqhome
  sq --home /tmp/sqhome key generate --own-key --name "Marula Package Test" \
    --email "packages@getmarula.com" --cipher-suite mldsa87-ed448 --profile rfc9580 \
    --cannot-authenticate --cannot-encrypt --can-sign --expiration 1d --without-password \
    --output /keys/pq-private.pgp --rev-cert /keys/pq-rev.pgp >/dev/null
  sq keyring filter --experimental --to-cert /keys/pq-private.pgp > /keys/pq-cert.asc
  chmod 644 /keys/*
'

host_abs() {
  case "$1" in
    /*) printf '%s\n' "$1" ;;
    *) printf '%s\n' "$ROOT/$1" ;;
  esac
}
DEB_HOST=$(host_abs "$DEB_PACKAGES")
RPM_HOST=$(host_abs "$RPM_PACKAGES")
WORK_ABS="$ROOT/$WORK"

say "running sign-repositories.sh with ephemeral anchors and absolute host paths"
GPG_PRIVATE_KEY="$(cat "$WORK/keys/gpg-private.asc")" \
PQ_PRIVATE_KEY="$(cat "$WORK/keys/pq-private.pgp")" \
  bash scripts/release/sign-repositories.sh \
    --apt-packages "$DEB_HOST" --rpm-packages "$RPM_HOST" \
    --out-apt "$WORK_ABS/out/apt" --out-rpm "$WORK_ABS/out/rpm" \
    --public-key "$WORK_ABS/keys/gpg-public.asc" \
    --gpg-anchor "$WORK_ABS/keys/gpg-public.asc" \
    --pq-cert "$WORK_ABS/keys/pq-cert.asc"

for path in \
  "$WORK/out/apt/dists/stable/Release.pq.asc" \
  "$WORK/out/apt/dists/stable/InRelease.pq.asc" \
  "$WORK/out/apt/marula-archive-keyring-pq.asc" \
  "$WORK/out/rpm/recovery/current.pq.asc" \
  "$WORK/out/rpm/marula-archive-keyring-pq.asc"; do
  [ -f "$path" ] || die "expected output missing: $path"
  [ -r "$path" ] || die "output is not readable by the host uploader: $path"
done
find "$WORK/out/rpm" -path '*/repodata/repomd.xml.pq.asc' -print -quit | grep -q . ||
  die "expected a repomd.xml.pq.asc under the RPM repository"
find "$WORK/out/rpm" -name '*.rpm.pq.asc' -print -quit | grep -q . ||
  die "expected a detached per-RPM post-quantum signature"

say "confirming a mismatched classical anchor is refused"
if GPG_PRIVATE_KEY="$(cat "$WORK/keys/gpg-private.asc")" \
   PQ_PRIVATE_KEY="$(cat "$WORK/keys/pq-private.pgp")" \
   bash scripts/release/sign-repositories.sh \
     --apt-packages "$DEB_PACKAGES" --rpm-packages "$RPM_PACKAGES" \
     --out-apt "$WORK/out/apt" --out-rpm "$WORK/out/rpm" \
     --public-key "$WORK/keys/gpg-public.asc" \
     --gpg-anchor release-keys/package-gpg.asc \
     --pq-cert "$WORK/keys/pq-cert.asc" > "$WORK/mismatch.log" 2>&1; then
  die "sign-repositories.sh accepted a secret that does not match the anchor"
fi
grep -q 'does not match' "$WORK/mismatch.log" ||
  die "anchor mismatch failed without naming the mismatch: $(tail -5 "$WORK/mismatch.log")"

say "sign-repositories.sh orchestration passed"
