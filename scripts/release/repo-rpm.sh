#!/usr/bin/env bash
# Build and sign a dnf repository from .rpm files, one directory per arch.
#
#   scripts/release/repo-rpm.sh --packages dist/packages --out dist/rpm \
#     --gpg-key "releases@getmarula.com" [--public-key FILE] \
#     [--pq-key-file FILE --pq-cert FILE]
#
# Each architecture lands in <out>/<arch>/ with repodata/repomd.xml and its
# detached signature repomd.xml.asc. Packages are signed before createrepo_c
# indexes them; signing is not optional.
#
# When --pq-key-file and --pq-cert are given, each newly added RPM also gets an
# RPMv6 hybrid OpenPGP signature (RFC 9980) beside its classic v4 GnuPG
# signature, and repomd.xml, the recovery manifest and the recovery generations
# get detached post-quantum signatures (`*.pq.asc`). This path needs RPM 6's
# `rpmsign --addsign --rpmv6` and Sequoia's `sq`; the classic signatures remain
# for clients that cannot read OpenPGP v6.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'repo-rpm: %s\n' "$*" >&2; exit 1; }

PACKAGES=""
OUT=""
GPG_KEY=""
PUBLIC_KEY=""
PQ_KEY_FILE=""
PQ_CERT=""

while [ $# -gt 0 ]; do
  case "$1" in
    --packages) [ $# -ge 2 ] || die "--packages needs a value"; PACKAGES=$2; shift 2 ;;
    --out) [ $# -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
    --gpg-key) [ $# -ge 2 ] || die "--gpg-key needs a value"; GPG_KEY=$2; shift 2 ;;
    --public-key) [ $# -ge 2 ] || die "--public-key needs a value"; PUBLIC_KEY=$2; shift 2 ;;
    --pq-key-file) [ $# -ge 2 ] || die "--pq-key-file needs a value"; PQ_KEY_FILE=$2; shift 2 ;;
    --pq-cert) [ $# -ge 2 ] || die "--pq-cert needs a value"; PQ_CERT=$2; shift 2 ;;
    -h|--help)
      echo "usage: repo-rpm.sh --packages DIR --out DIR --gpg-key KEY_ID [--public-key FILE] [--pq-key-file FILE --pq-cert FILE]"
      exit 0
      ;;
    *) die "unknown argument $1" ;;
  esac
done

[ -n "$PACKAGES" ] || die "--packages is required"
[ -d "$PACKAGES" ] || die "packages directory is missing: $PACKAGES"
[ -n "$OUT" ] || die "--out is required"
[ -n "$GPG_KEY" ] || die "--gpg-key is required; an unsigned dnf repository is not a release artifact"
PQ_FPR=""
PQ_SIGN_CMD=""
if [ -n "$PQ_KEY_FILE" ] || [ -n "$PQ_CERT" ]; then
  [ -n "$PQ_KEY_FILE" ] && [ -n "$PQ_CERT" ] ||
    die "--pq-key-file and --pq-cert must be supplied together"
  [ -f "$PQ_KEY_FILE" ] || die "post-quantum key file is missing: $PQ_KEY_FILE"
  [ -f "$PQ_CERT" ] || die "post-quantum certificate is missing: $PQ_CERT"
  command -v sq >/dev/null 2>&1 || die "sq is required for post-quantum RPM signatures"
  command -v rpmsign >/dev/null 2>&1 || die "rpmsign is required for post-quantum RPM signatures"
  RPMSIGN_HELP=$(rpmsign --help 2>&1 || true)
  case "$RPMSIGN_HELP" in
    *--rpmv6*) ;;
    *) die "RPM 6 or later with rpmsign --rpmv6 is required for post-quantum RPM signatures" ;;
  esac
  PQ_FPR=$(sq inspect "$PQ_KEY_FILE" 2>/dev/null |
    awk -F': ' '/^[[:space:]]*Fingerprint:/ && !seen {print $2; seen=1}' | tr -d '[:space:]')
  [ -n "$PQ_FPR" ] || die "could not read a fingerprint from $PQ_KEY_FILE"
  SQ_BIN=$(command -v sq)
  PQ_SIGN_CMD="__sq_sign_cmd() $SQ_BIN sign --key-store none --cert-store none --signer-file %{shescape:$PQ_KEY_FILE} --binary --signature-file %{shescape:%{2}} -- %{shescape:%{1}}"
fi
for tool in rpm createrepo_c gpg sha256sum; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required"
done

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
GPG_BIN=$(command -v gpg2 || command -v gpg)
RPM_SIGN_ARGS=(--batch --yes --pinentry-mode loopback)
GPG_PASSFILE=""
MANIFEST_FILE=""
cleanup() {
  [ -z "$GPG_PASSFILE" ] || rm -f "$GPG_PASSFILE"
  [ -z "$MANIFEST_FILE" ] || rm -f "$MANIFEST_FILE"
}
trap cleanup EXIT
if [ -n "${GPG_PASSPHRASE:-}" ]; then
  GPG_PASSFILE=$(mktemp "${TMPDIR:-/tmp}/marula-gpg-pass.XXXXXX")
  chmod 600 "$GPG_PASSFILE"
  printf '%s' "$GPG_PASSPHRASE" >"$GPG_PASSFILE"
  RPM_SIGN_ARGS+=(--passphrase-file "$GPG_PASSFILE")
fi
RPM_SIGN_EXTRA="${RPM_SIGN_ARGS[*]}"

pq_sign_detached() {
  local input=$1 output=$2
  sq sign --key-store none --cert-store none --signer-file "$PQ_KEY_FILE" \
    --signature-file "$output" "$input" >/dev/null
  sq verify --key-store none --cert-store none \
    --signature-file "$output" --signer-file "$PQ_CERT" "$input" >/dev/null 2>&1 ||
    die "post-quantum verification failed for $input"
}

count=0
for package in "$PACKAGES"/*.rpm; do
  [ -f "$package" ] || continue
  arch=$(rpm -qp --qf '%{ARCH}' "$package" 2>/dev/null) || die "could not read architecture from $package"
  case "$arch" in
    x86_64|aarch64|noarch) ;;
    *) die "$package has an unsupported architecture: $arch" ;;
  esac
  mkdir -p "$OUT/$arch"
  target="$OUT/$arch/$(basename "$package")"
  if [ -e "$target" ]; then
    say "keeping the already-published $(basename "$target") instead of rewriting an immutable RPM"
    count=$((count + 1))
    continue
  fi
  rpm --addsign \
    --define "__gpg $GPG_BIN" \
    --define "_gpg_name $GPG_KEY" \
    --define "_gpg_sign_cmd_extra_args $RPM_SIGN_EXTRA" \
    "$package" >/dev/null
  if [ -n "$PQ_KEY_FILE" ]; then
    rpmsign --addsign --rpmv6 \
      --define "_openpgp_sign sq" \
      --define "_openpgp_sign_id $PQ_FPR" \
      --define "$PQ_SIGN_CMD" \
      "$package" >/dev/null
  fi
  cp -f "$package" "$target"
  count=$((count + 1))
done
[ "$count" -gt 0 ] || die "no .rpm files in $PACKAGES"

arches=()
for arch in "$OUT"/*/; do
  [ -d "$arch" ] || continue
  ls "$arch"/*.rpm >/dev/null 2>&1 || continue
  createrepo_c --quiet --database --general-compress-type gz "$arch"
  gpg "${RPM_SIGN_ARGS[@]}" --local-user "$GPG_KEY" \
    --detach-sign --armor --output "${arch%/}/repodata/repomd.xml.asc" "${arch%/}/repodata/repomd.xml"
  if [ -n "$PQ_KEY_FILE" ]; then
    pq_sign_detached "${arch%/}/repodata/repomd.xml" "${arch%/}/repodata/repomd.xml.pq.asc"
  fi
  arches+=("$(basename "${arch%/}")")
  say "signed repodata for $(basename "${arch%/}")"
done

# Keep every signed generation under an immutable digest path and publish one
# clearsigned pointer that selects both architectures together. The pointer
# upload follows the generation files and precedes the live root replacement.
generation_material=""
for arch in "${arches[@]}"; do
  shasum=$(sha256sum "$OUT/$arch/repodata/repomd.xml" | awk '{print $1}')
  generation_material+="$arch:$shasum"$'\n'
done
generation=$(printf '%s' "$generation_material" | sha256sum | awk '{print $1}')
manifest_entries=""
for arch in "${arches[@]}"; do
  shasum=$(sha256sum "$OUT/$arch/repodata/repomd.xml" | awk '{print $1}')
  rel="recovery/$generation/$arch/repomd.xml"
  mkdir -p "$OUT/recovery/$generation/$arch"
  cp -f "$OUT/$arch/repodata/repomd.xml" "$OUT/$rel"
  cp -f "$OUT/$arch/repodata/repomd.xml.asc" "$OUT/$rel.asc"
  if [ -n "$PQ_KEY_FILE" ]; then
    cp -f "$OUT/$arch/repodata/repomd.xml.pq.asc" "$OUT/$rel.pq.asc"
  fi
  entry="\"$arch\":{\"repomd\":\"$rel\",\"sha256\":\"$shasum\"}"
  manifest_entries="${manifest_entries:+$manifest_entries,}$entry"
done
mkdir -p "$OUT/recovery"
MANIFEST_FILE=$(mktemp "${TMPDIR:-/tmp}/marula-rpm-manifest.XXXXXX")
printf '{"schema":"marula.rpm-recovery/1","generation":"%s","architectures":{%s}}\n' \
  "$generation" "$manifest_entries" > "$MANIFEST_FILE"
gpg "${RPM_SIGN_ARGS[@]}" --local-user "$GPG_KEY" \
  --clearsign --output "$OUT/recovery/current.asc" "$MANIFEST_FILE"
if [ -n "$PQ_KEY_FILE" ]; then
  pq_sign_detached "$OUT/recovery/current.asc" "$OUT/recovery/current.pq.asc"
  cp "$PQ_CERT" "$OUT/marula-archive-keyring-pq.asc"
fi

if [ -n "$PUBLIC_KEY" ]; then
  [ -f "$PUBLIC_KEY" ] || die "public key file is missing: $PUBLIC_KEY"
  cp "$PUBLIC_KEY" "$OUT/marula-archive-keyring.asc"
fi

if [ -n "$PQ_KEY_FILE" ]; then
  say "rpm repository: $count package(s) in $OUT, classical and post-quantum signatures"
else
  say "rpm repository: $count package(s) in $OUT"
fi
