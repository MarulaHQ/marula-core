#!/usr/bin/env bash
# Sign apt and dnf repositories with the classical package key and, when the
# post-quantum secret is present, the OpenPGP v6 ML-DSA-87+Ed448 key.
#
#   GPG_PRIVATE_KEY="$(cat package-gpg.asc)" \
#   PQ_PRIVATE_KEY="$(cat package-pq.pgp)" \
#   scripts/release/sign-repositories.sh \
#     --apt-packages dist/packages/deb --out-apt dist/apt \
#     --rpm-packages dist/packages/rpm --out-rpm dist/rpm \
#     --public-key dist/fixture/public.asc
#
# The post-quantum signatures use Sequoia's `sq` with its OpenSSL crypto
# backend, so the repository builders run inside a pinned Fedora 45 container.
# The private keys and optional passphrase are mounted read-only from a
# short-lived 0700 directory outside the checkout and removed on exit. Paths
# must be inside the repository checkout; they are mapped to /work in the
# container. Set SIGN_CONTAINER_PLATFORM (for example linux/amd64 on an arm64
# host) to override Docker's default platform.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'sign-repositories: %s\n' "$*" >&2; exit 1; }

APT_PACKAGES=""
RPM_PACKAGES=""
OUT_APT=""
OUT_RPM=""
PUBLIC_KEY=""
GPG_ANCHOR="release-keys/package-gpg.asc"
PQ_CERT="release-keys/package-pq.asc"
IMAGE="fedora:45"

while [ $# -gt 0 ]; do
  case "$1" in
    --apt-packages) [ $# -ge 2 ] || die "--apt-packages needs a value"; APT_PACKAGES=$2; shift 2 ;;
    --rpm-packages) [ $# -ge 2 ] || die "--rpm-packages needs a value"; RPM_PACKAGES=$2; shift 2 ;;
    --out-apt) [ $# -ge 2 ] || die "--out-apt needs a value"; OUT_APT=$2; shift 2 ;;
    --out-rpm) [ $# -ge 2 ] || die "--out-rpm needs a value"; OUT_RPM=$2; shift 2 ;;
    --public-key) [ $# -ge 2 ] || die "--public-key needs a value"; PUBLIC_KEY=$2; shift 2 ;;
    --gpg-anchor) [ $# -ge 2 ] || die "--gpg-anchor needs a value"; GPG_ANCHOR=$2; shift 2 ;;
    --pq-cert) [ $# -ge 2 ] || die "--pq-cert needs a value"; PQ_CERT=$2; shift 2 ;;
    -h|--help)
      echo "usage: sign-repositories.sh --apt-packages DIR --out-apt DIR --rpm-packages DIR --out-rpm DIR --public-key FILE"
      exit 0
      ;;
    *) die "unknown argument $1" ;;
  esac
done

[ -n "$APT_PACKAGES" ] || die "--apt-packages is required"
[ -n "$RPM_PACKAGES" ] || die "--rpm-packages is required"
[ -n "$OUT_APT" ] || die "--out-apt is required"
[ -n "$OUT_RPM" ] || die "--out-rpm is required"
[ -n "$PUBLIC_KEY" ] || die "--public-key is required"
[ -n "${GPG_PRIVATE_KEY:-}" ] || die "GPG_PRIVATE_KEY is required"
command -v docker >/dev/null 2>&1 || die "docker is required"

ROOT=$(cd "$(dirname "$0")/../.." && pwd -P)
cd "$ROOT"

container_path() {
  local kind=$1 path=$2 abs
  case "$path" in
    /*) abs=$path ;;
    *) abs="$ROOT/$path" ;;
  esac
  case "$abs" in
    "$ROOT"/*) printf '/work/%s\n' "${abs#"$ROOT"/}" ;;
    *) die "$kind must be inside the repository checkout: $path" ;;
  esac
}

existing_path() {
  local kind=$1 path=$2 abs
  path=${path%/}
  case "$path" in
    /*) abs=$path ;;
    *) abs="$ROOT/$path" ;;
  esac
  [ -e "$abs" ] || die "$kind is missing: $path"
  abs="$(cd "$(dirname "$abs")" && pwd -P)/$(basename "$abs")"
  container_path "$kind" "$abs"
}

output_path() {
  local kind=$1 path=$2 abs
  path=${path%/}
  case "$path" in
    /*) abs=$path ;;
    *) abs="$ROOT/$path" ;;
  esac
  mkdir -p "$abs" || die "could not create $kind: $path"
  abs=$(cd "$abs" && pwd -P)
  container_path "$kind" "$abs"
}

[ -d "$APT_PACKAGES" ] || die "apt packages directory is missing: $APT_PACKAGES"
[ -d "$RPM_PACKAGES" ] || die "rpm packages directory is missing: $RPM_PACKAGES"
APT_PACKAGES=$(existing_path --apt-packages "$APT_PACKAGES")
RPM_PACKAGES=$(existing_path --rpm-packages "$RPM_PACKAGES")
OUT_APT=$(output_path --out-apt "$OUT_APT")
OUT_RPM=$(output_path --out-rpm "$OUT_RPM")
PUBLIC_KEY=$(existing_path --public-key "$PUBLIC_KEY")
GPG_ANCHOR=$(existing_path --gpg-anchor "$GPG_ANCHOR")

PQ_ENABLED=0
PQ_CERT_HOST=""
if [ -n "${PQ_PRIVATE_KEY:-}" ]; then
  PQ_CERT=$(existing_path --pq-cert "$PQ_CERT")
  PQ_CERT_HOST="$ROOT/${PQ_CERT#/work/}"
  PQ_ENABLED=1
else
  echo "::warning::MARULA_PACKAGE_PQ_PRIVATE_KEY is not set, so the apt and dnf repositories are signed only with the classical GPG key."
fi

SIGN_DIR=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/marula-sign.XXXXXX")
chmod 700 "$SIGN_DIR"
cleanup() { rm -rf "$SIGN_DIR"; }
trap cleanup EXIT

umask 077
printf '%s\n' "$GPG_PRIVATE_KEY" > "$SIGN_DIR/gpg-private.asc"
if [ "$PQ_ENABLED" = 1 ]; then
  printf '%s\n' "$PQ_PRIVATE_KEY" > "$SIGN_DIR/pq-private.pgp"
  cp "$PQ_CERT_HOST" "$SIGN_DIR/pq-cert.asc"
  chmod 0644 "$SIGN_DIR/pq-cert.asc"
fi
if [ -n "${GPG_PASSPHRASE:-}" ]; then
  printf '%s' "$GPG_PASSPHRASE" > "$SIGN_DIR/gpg-passphrase"
fi

cat > "$SIGN_DIR/container.sh" <<'EOS'
#!/usr/bin/env bash
set -euo pipefail
dnf -q install -y --setopt=install_weak_deps=False \
  diffutils dpkg-dev dpkg createrepo_c gnupg2 rpm rpm-sign sequoia-sq >/dev/null

export GNUPGHOME=/tmp/gnupg
mkdir -m 700 "$GNUPGHOME"
gpg --batch --import /signing/gpg-private.asc >/dev/null 2>&1
KEY=$(gpg --list-secret-keys --with-colons |
  awk -F: '/^fpr:/ && !seen {print $10; seen=1}')
ANCHOR=$(gpg --batch --show-keys --with-colons "$GPG_ANCHOR" |
  awk -F: '/^fpr:/ && !seen {print $10; seen=1}')
[ -n "$KEY" ] && [ "$KEY" = "$ANCHOR" ] || {
  echo "sign-repositories: the GPG secret does not match $GPG_ANCHOR ($KEY != $ANCHOR)" >&2
  exit 1
}
if [ -f /signing/gpg-passphrase ]; then
  export GPG_PASSPHRASE=$(cat /signing/gpg-passphrase)
fi

apt_args=(--packages "$APT_PACKAGES" --out "$OUT_APT" --gpg-key "$KEY" --public-key "$PUBLIC_KEY")
rpm_args=(--packages "$RPM_PACKAGES" --out "$OUT_RPM" --gpg-key "$KEY" --public-key "$PUBLIC_KEY")
if [ -f /signing/pq-private.pgp ]; then
  apt_args+=(--pq-key-file /signing/pq-private.pgp --pq-cert /signing/pq-cert.asc)
  rpm_args+=(--pq-key-file /signing/pq-private.pgp --pq-cert /signing/pq-cert.asc)
fi

bash scripts/release/repo-apt.sh "${apt_args[@]}"
bash scripts/release/repo-rpm.sh "${rpm_args[@]}"
EOS

DOCKER_ARGS=(run --rm
  -v "$ROOT:/work" -w /work
  -v "$SIGN_DIR:/signing:ro"
  -e APT_PACKAGES="$APT_PACKAGES"
  -e RPM_PACKAGES="$RPM_PACKAGES"
  -e OUT_APT="$OUT_APT"
  -e OUT_RPM="$OUT_RPM"
  -e PUBLIC_KEY="$PUBLIC_KEY"
  -e GPG_ANCHOR="$GPG_ANCHOR")
if [ -n "${SIGN_CONTAINER_PLATFORM:-}" ]; then
  DOCKER_ARGS+=(--platform "$SIGN_CONTAINER_PLATFORM")
fi

say "building signed apt and dnf repositories in $IMAGE"
docker "${DOCKER_ARGS[@]}" "$IMAGE" bash /signing/container.sh
