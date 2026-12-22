#!/usr/bin/env bash
# Run inside a target container: install, upgrade and remove the package and
# prove that deployment data is never touched by the package manager.
#
#   scripts/release/test-linux-packages.sh deb --repo /repo --version 0.9.0 \
#     --new-version 0.9.1 --public-key /keys/marula.asc
#   scripts/release/test-linux-packages.sh rpm --repo /repo --version 0.9.0 \
#     --new-version 0.9.1 --public-key /keys/marula.asc
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'test-linux-packages: %s\n' "$*" >&2; exit 1; }

KIND=${1:-}
[ "$KIND" = deb ] || [ "$KIND" = rpm ] || die "usage: test-linux-packages.sh deb|rpm ..."
shift

REPO=""
VERSION=""
NEW_VERSION=""
PUBLIC_KEY=""
WITH_DESKTOP=0
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) [ $# -ge 2 ] || die "--repo needs a value"; REPO=$2; shift 2 ;;
    --version) [ $# -ge 2 ] || die "--version needs a value"; VERSION=$2; shift 2 ;;
    --new-version) [ $# -ge 2 ] || die "--new-version needs a value"; NEW_VERSION=$2; shift 2 ;;
    --public-key) [ $# -ge 2 ] || die "--public-key needs a value"; PUBLIC_KEY=$2; shift 2 ;;
    --with-desktop) WITH_DESKTOP=1; shift ;;
    *) die "unknown argument $1" ;;
  esac
done
[ -n "$REPO" ] && [ -d "$REPO" ] || die "--repo must name the mounted repository directory"
[ -n "$VERSION" ] && [ -n "$NEW_VERSION" ] || die "--version and --new-version are required"
[ -n "$PUBLIC_KEY" ] && [ -f "$PUBLIC_KEY" ] || die "--public-key must name the repository public key"

DATA=/srv/marula
mkdir -p "$DATA"
printf 'MARULA_PROFILE=split\n' >"$DATA/marula.env"
printf 'precious\n' >"$DATA/data.bin"

check_data() {
  [ "$(cat "$DATA/marula.env")" = "MARULA_PROFILE=split" ] || die "marula.env was changed by $1"
  [ "$(cat "$DATA/data.bin")" = "precious" ] || die "deployment data was changed by $1"
}

case "$KIND" in
  deb)
    export DEBIAN_FRONTEND=noninteractive
    mkdir -p /usr/share/keyrings
    case "$PUBLIC_KEY" in
      *.gpg) cp "$PUBLIC_KEY" /usr/share/keyrings/marula.gpg ;;
      *) gpg --dearmor --yes <"$PUBLIC_KEY" >/usr/share/keyrings/marula.gpg ;;
    esac
    echo "deb [signed-by=/usr/share/keyrings/marula.gpg] file://$REPO stable main" >/etc/apt/sources.list.d/marula.list
    apt-get update -qq
    apt-cache show marula >/dev/null || die "apt does not see the marula package"
    apt-get install -y -qq --no-install-recommends "marula=$VERSION" >/dev/null
    [ -x /usr/bin/marula ] || die "marula CLI is not installed"
    /usr/bin/marula --version >/dev/null || die "the installed marula binary does not run"
    check_data "apt install"
    apt-get install -y -qq --no-install-recommends --only-upgrade marula >/dev/null
    installed=$(dpkg-query -W -f='${Version}' marula)
    [ "$installed" = "$NEW_VERSION" ] || die "apt upgrade left marula at $installed, expected $NEW_VERSION"
    check_data "apt upgrade"
    installed_status() { dpkg-query -W -f='${Status}' "$1" 2>/dev/null || true; }
    apt-get remove -y -qq marula >/dev/null
    check_data "apt remove"
    [ "$(installed_status marula)" != "install ok installed" ] || die "apt remove left marula installed"
    apt-get install -y -qq --no-install-recommends "marula=$NEW_VERSION" >/dev/null
    apt-get purge -y -qq marula >/dev/null
    check_data "apt purge"
    [ "$(installed_status marula)" != "install ok installed" ] || die "apt purge left marula installed"
    if [ "$WITH_DESKTOP" = 1 ]; then
      mkdir -p /root/.local/share/Marula
      printf 'desktop data\n' >/root/.local/share/Marula/keep.txt
      apt-get install -y -qq --no-install-recommends "marula-desktop=$VERSION" >/dev/null
      [ -e /usr/bin/marula-desktop ] || die "marula-desktop binary is not installed"
      apt-get remove -y -qq marula-desktop >/dev/null
      [ -f /root/.local/share/Marula/keep.txt ] || die "apt remove touched desktop data"
      apt-get purge -y -qq marula-desktop >/dev/null
      [ -f /root/.local/share/Marula/keep.txt ] || die "apt purge touched desktop data"
    fi
    say "deb lifecycle passed: install $VERSION, upgrade $NEW_VERSION, remove, purge"
    ;;
  rpm)
    arch=$(uname -m)
    key_path=/etc/pki/rpm-gpg/marula-archive-keyring.asc
    mkdir -p /etc/pki/rpm-gpg
    cp "$PUBLIC_KEY" "$key_path"
    rpm --import "$key_path"
    cat >/etc/yum.repos.d/marula.repo <<EOF
[marula]
name=Marula
baseurl=file://$REPO/$arch
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=file://$key_path
EOF
    dnf -y -q --setopt=install_weak_deps=False makecache >/dev/null
    dnf install -y -q --setopt=install_weak_deps=False "marula-$VERSION-1.$arch" >/dev/null
    [ -x /usr/bin/marula ] || die "marula CLI is not installed"
    /usr/bin/marula --version >/dev/null || die "the installed marula binary does not run"
    check_data "dnf install"
    dnf upgrade -y -q --setopt=install_weak_deps=False marula >/dev/null
    installed=$(rpm -q --qf '%{VERSION}' marula)
    [ "$installed" = "$NEW_VERSION" ] || die "dnf upgrade left marula at $installed, expected $NEW_VERSION"
    check_data "dnf upgrade"
    dnf remove -y -q marula >/dev/null
    check_data "dnf remove"
    ! rpm -q marula >/dev/null 2>&1 || die "dnf remove left marula installed"
    if [ "$WITH_DESKTOP" = 1 ]; then
      mkdir -p /root/.local/share/Marula
      printf 'desktop data\n' >/root/.local/share/Marula/keep.txt
      dnf install -y -q --setopt=install_weak_deps=False "marula-desktop-$VERSION-1.$arch" >/dev/null
      [ -e /usr/bin/marula-desktop ] || die "marula-desktop binary is not installed"
      dnf remove -y -q marula-desktop >/dev/null
      check_data "dnf remove desktop"
      [ "$(cat /root/.local/share/Marula/keep.txt)" = "desktop data" ] ||
        die "dnf remove desktop touched desktop data"
    fi
    say "rpm lifecycle passed: install $VERSION, upgrade $NEW_VERSION, remove"
    ;;
esac
