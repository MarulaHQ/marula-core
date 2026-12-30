#!/usr/bin/env bash
# Build and sign a Debian/Ubuntu apt repository from .deb files.
#
#   scripts/release/repo-apt.sh --packages dist/packages --out dist/apt \
#     --gpg-key "releases@getmarula.com" [--public-key FILE] \
#     [--pq-key-file FILE --pq-cert FILE]
#
# The output is a normal `dists/stable/main/binary-<arch>/Packages` tree with a
# signed `InRelease` and `Release.gpg`. Existing packages in --out stay in the
# pool, so a caller can add a release by layering the previous repo tree first.
# Signing is not optional: an unsigned apt repository is refused.
#
# When --pq-key-file and --pq-cert are given, the Release and InRelease metadata
# also receive detached OpenPGP v6 hybrid signatures (`Release.pq.asc` and
# `InRelease.pq.asc`) from a post-quantum key (RFC 9980), and the certificate is
# published as `marula-archive-keyring-pq.asc`. The classical GnuPG signatures
# remain the ones current apt clients verify.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'repo-apt: %s\n' "$*" >&2; exit 1; }

PACKAGES=""
OUT=""
GPG_KEY=""
PUBLIC_KEY=""
PQ_KEY_FILE=""
PQ_CERT=""
DISTRIBUTION="stable"
COMPONENT="main"

while [ $# -gt 0 ]; do
  case "$1" in
    --packages) [ $# -ge 2 ] || die "--packages needs a value"; PACKAGES=$2; shift 2 ;;
    --out) [ $# -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
    --gpg-key) [ $# -ge 2 ] || die "--gpg-key needs a value"; GPG_KEY=$2; shift 2 ;;
    --public-key) [ $# -ge 2 ] || die "--public-key needs a value"; PUBLIC_KEY=$2; shift 2 ;;
    --pq-key-file) [ $# -ge 2 ] || die "--pq-key-file needs a value"; PQ_KEY_FILE=$2; shift 2 ;;
    --pq-cert) [ $# -ge 2 ] || die "--pq-cert needs a value"; PQ_CERT=$2; shift 2 ;;
    --distribution) [ $# -ge 2 ] || die "--distribution needs a value"; DISTRIBUTION=$2; shift 2 ;;
    -h|--help)
      echo "usage: repo-apt.sh --packages DIR --out DIR --gpg-key KEY_ID [--public-key FILE] [--pq-key-file FILE --pq-cert FILE]"
      exit 0
      ;;
    *) die "unknown argument $1" ;;
  esac
done

[ -n "$PACKAGES" ] || die "--packages is required"
[ -d "$PACKAGES" ] || die "packages directory is missing: $PACKAGES"
[ -n "$OUT" ] || die "--out is required"
[ -n "$GPG_KEY" ] || die "--gpg-key is required; an unsigned apt repository is not a release artifact"
if [ -n "$PQ_KEY_FILE" ] || [ -n "$PQ_CERT" ]; then
  [ -n "$PQ_KEY_FILE" ] && [ -n "$PQ_CERT" ] ||
    die "--pq-key-file and --pq-cert must be supplied together"
  [ -f "$PQ_KEY_FILE" ] || die "post-quantum key file is missing: $PQ_KEY_FILE"
  [ -f "$PQ_CERT" ] || die "post-quantum certificate is missing: $PQ_CERT"
  command -v sq >/dev/null 2>&1 || die "sq is required for post-quantum apt metadata signatures"
fi
for tool in cmp dpkg-deb dpkg-scanpackages gpg gzip md5sum sha1sum sha256sum sha512sum; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done

mkdir -p "$OUT/pool/$COMPONENT" "$OUT/dists/$DISTRIBUTION/$COMPONENT"
OUT=$(cd "$OUT" && pwd)

count=0
for deb in "$PACKAGES"/*.deb; do
  [ -f "$deb" ] || continue
  pkg=$(dpkg-deb -f "$deb" Package)
  version=$(dpkg-deb -f "$deb" Version)
  arch=$(dpkg-deb -f "$deb" Architecture)
  [ -n "$pkg" ] && [ -n "$version" ] && [ -n "$arch" ] ||
    die "$deb does not carry Package, Version and Architecture"
  case "$pkg$version$arch" in
    *[!A-Za-z0-9.+~:-]*) die "$deb has an unsafe package field: $pkg $version $arch" ;;
  esac
  dir="$OUT/pool/$COMPONENT/${pkg:0:1}/$pkg"
  mkdir -p "$dir"
  target="$dir/$(basename "$deb")"
  if [ -e "$target" ]; then
    if ! cmp -s "$deb" "$target"; then
      say "keeping the already-published $(basename "$target"); rebuilt bytes differ under the same immutable filename"
    fi
  else
    cp -f "$deb" "$target"
  fi
  count=$((count + 1))
done
[ "$count" -gt 0 ] || die "no .deb files in $PACKAGES"

mapfile -t ARCHES < <(find "$OUT/pool/$COMPONENT" -type f -name '*.deb' -exec dpkg-deb -f {} Architecture \; | LC_ALL=C sort -u)
[ "${#ARCHES[@]}" -gt 0 ] || die "the pool carries no packages"

GPG_ARGS=(--batch --yes --pinentry-mode loopback)
GPG_PASSFILE=""
cleanup() {
  [ -z "$GPG_PASSFILE" ] || rm -f "$GPG_PASSFILE"
}
trap cleanup EXIT
if [ -n "${GPG_PASSPHRASE:-}" ]; then
  GPG_PASSFILE=$(mktemp "${TMPDIR:-/tmp}/marula-gpg-pass.XXXXXX")
  chmod 600 "$GPG_PASSFILE"
  printf '%s' "$GPG_PASSPHRASE" >"$GPG_PASSFILE"
  GPG_ARGS+=(--passphrase-file "$GPG_PASSFILE")
fi

for arch in "${ARCHES[@]}"; do
  dir="$OUT/dists/$DISTRIBUTION/$COMPONENT/binary-$arch"
  mkdir -p "$dir"
  (
    cd "$OUT"
    dpkg-scanpackages --multiversion --arch "$arch" "pool/$COMPONENT" /dev/null >"$dir/Packages"
  )
  gzip -9 -n -c "$dir/Packages" >"$dir/Packages.gz"
  for pair in "MD5Sum:md5sum" "SHA1:sha1sum" "SHA256:sha256sum" "SHA512:sha512sum"; do
    algo=${pair%%:*}
    tool=${pair##*:}
    mkdir -p "$dir/by-hash/$algo"
    for file in Packages Packages.gz; do
      hash=$("$tool" "$dir/$file" | awk '{print $1}')
      cp -f "$dir/$file" "$dir/by-hash/$algo/$hash"
    done
  done
done

release="$OUT/dists/$DISTRIBUTION/Release"
if [ -n "${SOURCE_DATE_EPOCH:-}" ]; then
  date_value=$(date -u -d "@$SOURCE_DATE_EPOCH" -R)
else
  date_value=$(date -u -R)
fi
{
  echo "Origin: Marula"
  echo "Label: Marula"
  echo "Suite: $DISTRIBUTION"
  echo "Codename: $DISTRIBUTION"
  echo "Date: $date_value"
  echo "Architectures: ${ARCHES[*]}"
  echo "Components: $COMPONENT"
  echo "Acquire-By-Hash: yes"
  echo "Description: Marula apt repository"
} >"$release"
for algo in MD5Sum SHA1 SHA256 SHA512; do
  case "$algo" in
    MD5Sum) tool=md5sum ;;
    SHA1) tool=sha1sum ;;
    SHA256) tool=sha256sum ;;
    SHA512) tool=sha512sum ;;
  esac
  echo "$algo:" >>"$release"
  while IFS= read -r rel; do
    file="$OUT/dists/$DISTRIBUTION/$rel"
    hash=$("$tool" "$file" | awk '{print $1}')
    size=$(stat -c '%s' "$file")
    echo " $hash $size $rel" >>"$release"
  done < <(
    cd "$OUT/dists/$DISTRIBUTION"
    find . -type f \( -name 'Packages' -o -name 'Packages.gz' \) | sed 's|^\./||' | LC_ALL=C sort
  )
done

mkdir -p "$OUT/dists/$DISTRIBUTION"
gpg "${GPG_ARGS[@]}" --local-user "$GPG_KEY" \
  --clearsign --output "$OUT/dists/$DISTRIBUTION/InRelease" "$release"
gpg "${GPG_ARGS[@]}" --local-user "$GPG_KEY" \
  --detach-sign --armor --output "$OUT/dists/$DISTRIBUTION/Release.gpg" "$release"

if [ -n "$PQ_KEY_FILE" ]; then
  sq sign --overwrite --key-store none --cert-store none --signer-file "$PQ_KEY_FILE" \
    --signature-file "$release.pq.asc" "$release" >/dev/null
  sq verify --key-store none --cert-store none \
    --signature-file "$release.pq.asc" --signer-file "$PQ_CERT" "$release" >/dev/null 2>&1 ||
    die "post-quantum verification failed for $release"
  inrelease="$OUT/dists/$DISTRIBUTION/InRelease"
  sq sign --overwrite --key-store none --cert-store none --signer-file "$PQ_KEY_FILE" \
    --signature-file "$inrelease.pq.asc" "$inrelease" >/dev/null
  sq verify --key-store none --cert-store none \
    --signature-file "$inrelease.pq.asc" --signer-file "$PQ_CERT" "$inrelease" >/dev/null 2>&1 ||
    die "post-quantum verification failed for $inrelease"
  cp "$PQ_CERT" "$OUT/marula-archive-keyring-pq.asc"
  chmod 0644 "$OUT/marula-archive-keyring-pq.asc"
else
  rm -f "$release.pq.asc" "$OUT/dists/$DISTRIBUTION/InRelease.pq.asc"
fi

if [ -n "$PUBLIC_KEY" ]; then
  [ -f "$PUBLIC_KEY" ] || die "public key file is missing: $PUBLIC_KEY"
  cp "$PUBLIC_KEY" "$OUT/marula-archive-keyring.asc"
  chmod 0644 "$OUT/marula-archive-keyring.asc"
  gpg --dearmor <"$PUBLIC_KEY" >"$OUT/marula-archive-keyring.gpg"
  chmod 0644 "$OUT/marula-archive-keyring.gpg"
fi

if [ -n "$PQ_KEY_FILE" ]; then
  say "apt repository: $count package(s), architectures ${ARCHES[*]}, signed with $GPG_KEY and post-quantum metadata signatures"
else
  say "apt repository: $count package(s), architectures ${ARCHES[*]}, signed with $GPG_KEY"
fi
