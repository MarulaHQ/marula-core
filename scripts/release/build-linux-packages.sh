#!/usr/bin/env bash
# Build the Debian or RPM packages from one unpacked Linux release tree.
#
#   scripts/release/build-linux-packages.sh deb \
#     --version 0.8.0 --arch x64 --release-dir marula-0.8.0-linux-x64 --out dist/packages
#   scripts/release/build-linux-packages.sh rpm \
#     --version 0.8.0 --arch arm64 --release-dir marula-0.8.0-linux-arm64 --out dist/packages
#
# The `marula` package carries the CLI, the release's deploy tree and the
# installer app. It never pulls images or writes marula.env. Docker and the GUI
# libraries are recommendations, not dependencies, so a server can install the
# package without a desktop stack.
#
# The optional `--desktop-package` is a .deb built by release-desktop.yml. It
# is repackaged as `marula-desktop` so the desktop client and the CLI package
# can be installed together without a package-name collision.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'build-linux-packages: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'EOF'
usage: build-linux-packages.sh deb|rpm --version X.Y.Z --arch x64|arm64 \
         [--release-dir DIR] --out DIR [--desktop-package FILE]
         [--desktop-version X.Y.Z] [--desktop-only] [--maintainer "Name <email>"]
EOF
}

KIND=${1:-}
[ "$KIND" = deb ] || [ "$KIND" = rpm ] || { usage; die "package kind must be deb or rpm"; }
shift

VERSION=""
ARCH=""
RELEASE_DIR=""
OUT=""
DESKTOP_PACKAGE=""
DESKTOP_VERSION=""
DESKTOP_ONLY=0
MAINTAINER="Marula Core <releases@getmarula.com>"

while [ $# -gt 0 ]; do
  case "$1" in
    --version) [ $# -ge 2 ] || die "--version needs a value"; VERSION=$2; shift 2 ;;
    --arch) [ $# -ge 2 ] || die "--arch needs a value"; ARCH=$2; shift 2 ;;
    --release-dir) [ $# -ge 2 ] || die "--release-dir needs a value"; RELEASE_DIR=$2; shift 2 ;;
    --out) [ $# -ge 2 ] || die "--out needs a value"; OUT=$2; shift 2 ;;
    --desktop-package) [ $# -ge 2 ] || die "--desktop-package needs a value"; DESKTOP_PACKAGE=$2; shift 2 ;;
    --desktop-version) [ $# -ge 2 ] || die "--desktop-version needs a value"; DESKTOP_VERSION=$2; shift 2 ;;
    --desktop-only) DESKTOP_ONLY=1; shift ;;
    --maintainer) [ $# -ge 2 ] || die "--maintainer needs a value"; MAINTAINER=$2; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument $1" ;;
  esac
done

if [ -z "$VERSION" ] && [ -n "$DESKTOP_VERSION" ]; then VERSION=$DESKTOP_VERSION; fi
[ -n "$VERSION" ] || die "--version is required"
printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$' ||
  die "--version must be semver without a leading v (got $VERSION)"
if [ "$DESKTOP_ONLY" -eq 0 ]; then
  [ -n "$RELEASE_DIR" ] || die "--release-dir is required"
  [ -d "$RELEASE_DIR" ] || die "release directory is missing: $RELEASE_DIR"
fi
if [ "$DESKTOP_ONLY" -eq 1 ]; then
  [ -n "$DESKTOP_PACKAGE" ] || die "--desktop-only needs --desktop-package"
  [ -n "$DESKTOP_VERSION" ] || DESKTOP_VERSION=$VERSION
fi
[ "$ARCH" = x64 ] || [ "$ARCH" = arm64 ] || die "--arch must be x64 or arm64 (got $ARCH)"
[ -n "$OUT" ] || die "--out is required"
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
if [ -n "$RELEASE_DIR" ]; then RELEASE_DIR=$(cd "$RELEASE_DIR" && pwd); fi

case "$ARCH" in
  x64) DEB_ARCH=amd64; RPM_ARCH=x86_64 ;;
  arm64) DEB_ARCH=arm64; RPM_ARCH=aarch64 ;;
esac

case "$KIND" in
  deb) command -v dpkg-deb >/dev/null 2>&1 || die "dpkg-deb is required to build .deb packages" ;;
  rpm) command -v rpmbuild >/dev/null 2>&1 || die "rpmbuild is required to build .rpm packages" ;;
esac

WORK=$(mktemp -d "${TMPDIR:-/tmp}/marula-package.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
STAGE="$WORK/stage"

if [ "$DESKTOP_ONLY" -eq 0 ]; then
  mkdir -p "$STAGE/usr/bin" "$STAGE/usr/lib/marula"

  install -m 0755 "$RELEASE_DIR/marula" "$STAGE/usr/lib/marula/marula"
  ln -s ../lib/marula/marula "$STAGE/usr/bin/marula"
  for name in deploy apps release.json env.example gen-env.sh install.sh LICENSE README.md; do
    [ -e "$RELEASE_DIR/$name" ] || continue
    cp -R "$RELEASE_DIR/$name" "$STAGE/usr/lib/marula/$name"
  done
  [ -f "$STAGE/usr/lib/marula/deploy/docker-compose.yml" ] ||
    die "the release tree carries no deploy/docker-compose.yml"
  [ -f "$STAGE/usr/lib/marula/release.json" ] ||
    die "the release tree carries no release.json"

  INSTALLER_ROOT=""
  if [ -d "$RELEASE_DIR/installers/deb" ]; then
    DEB_FILE=$(find "$RELEASE_DIR/installers/deb" -maxdepth 1 -type f -name '*.deb' | LC_ALL=C sort | head -n 1 || true)
    if [ -n "$DEB_FILE" ] && [ "$KIND" = deb ]; then
      INSTALLER_ROOT="$WORK/installer"
      mkdir -p "$INSTALLER_ROOT"
      dpkg-deb -x "$DEB_FILE" "$INSTALLER_ROOT"
    elif [ -n "$DEB_FILE" ] && command -v dpkg-deb >/dev/null 2>&1; then
      INSTALLER_ROOT="$WORK/installer"
      mkdir -p "$INSTALLER_ROOT"
      dpkg-deb -x "$DEB_FILE" "$INSTALLER_ROOT"
    else
      DATA_DIR=$(find "$RELEASE_DIR/installers/deb" -type d -name data | LC_ALL=C sort | head -n 1 || true)
      if [ -n "$DATA_DIR" ]; then
        INSTALLER_ROOT="$WORK/installer"
        mkdir -p "$INSTALLER_ROOT/usr"
        cp -R "$DATA_DIR/usr/." "$INSTALLER_ROOT/usr/"
      fi
    fi
  fi
  [ -n "$INSTALLER_ROOT" ] && [ -f "$INSTALLER_ROOT/usr/bin/marula-installer" ] ||
    die "the release tree carries no installer app (expected installers/deb/marula-installer)"

  mkdir -p "$STAGE/usr/lib/Marula Installer"
  install -m 0755 "$INSTALLER_ROOT/usr/bin/marula-installer" "$STAGE/usr/lib/Marula Installer/marula-installer"
  if [ -d "$INSTALLER_ROOT/usr/lib/Marula Installer" ]; then
    cp -R "$INSTALLER_ROOT/usr/lib/Marula Installer/." "$STAGE/usr/lib/Marula Installer/"
  fi
  for share in applications icons; do
    [ -d "$INSTALLER_ROOT/usr/share/$share" ] || continue
    mkdir -p "$STAGE/usr/share"
    cp -R "$INSTALLER_ROOT/usr/share/$share" "$STAGE/usr/share/$share"
  done
  cat >"$STAGE/usr/bin/marula-installer" <<'EOF'
#!/bin/sh
set -eu
export MARULA_COMPOSE_FILE="${MARULA_COMPOSE_FILE:-/usr/lib/marula/deploy/docker-compose.yml}"
exec "/usr/lib/Marula Installer/marula-installer" "$@"
EOF
  chmod 0755 "$STAGE/usr/bin/marula-installer"
fi

POSTRM='#!/bin/sh
set -e
case "${1:-}" in
  remove|purge)
    echo "Marula package files removed; deployments such as /srv/marula, ~/marula and marula.env were left in place. Use marula uninstall --purge to remove an instance." >&2
    ;;
esac
exit 0
'

build_deb_from_stage() {
  local stage=$1 package=$2 version=$3 arch=$4 output=$5
  local control_dir="$WORK/control-$package"
  rm -rf "$control_dir"
  mkdir -p "$control_dir"
  local installed_size
  installed_size=$(du -sk "$stage/usr" | awk '{print $1}')
  if [ "$package" = marula ]; then
    cat >"$control_dir/control" <<EOF
Package: $package
Version: $version
Architecture: $arch
Maintainer: $MAINTAINER
Installed-Size: $installed_size
Section: admin
Priority: optional
Homepage: https://getmarula.com
Recommends: docker.io | docker-ce, libwebkit2gtk-4.1-0, libgtk-3-0
Description: Marula CLI and installer app
 Installs the marula command line tool, the release deploy tree and the
 installer app. Installing or upgrading the package does not pull images,
 write marula.env, or start a stack.
EOF
  else
    cat >"$control_dir/control" <<EOF
Package: $package
Version: $version
Architecture: $arch
Maintainer: $MAINTAINER
Installed-Size: $installed_size
Section: admin
Priority: optional
Homepage: https://getmarula.com
Recommends: libwebkit2gtk-4.1-0, libgtk-3-0
Description: Marula desktop client
 The Marula desktop client connects to a Marula instance. Installing or
 upgrading the package does not deploy or reshape a stack.
EOF
  fi
  if [ "$package" = marula ]; then
    cat >>"$control_dir/control" <<'EOF'
Conflicts: marula-installer
Replaces: marula-installer
EOF
  fi
  if [ "$package" = marula-desktop ]; then
    local extra
    extra=$(dpkg-deb -f "$DESKTOP_PACKAGE" Depends 2>/dev/null || true)
    if [ -n "$extra" ]; then
      sed -i.bak '/^Description:/i\
Depends: '"$extra"'' "$control_dir/control"
      rm -f "$control_dir/control.bak"
    fi
  fi
  printf '%s' "$POSTRM" >"$control_dir/postrm"
  chmod 0755 "$control_dir/postrm"
  (
    cd "$stage"
    find usr -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum >"$control_dir/md5sums"
  )
  mkdir -p "$stage/DEBIAN"
  cp "$control_dir/control" "$stage/DEBIAN/control"
  cp "$control_dir/postrm" "$stage/DEBIAN/postrm"
  cp "$control_dir/md5sums" "$stage/DEBIAN/md5sums"
  dpkg-deb --root-owner-group --build "$stage" "$output" >/dev/null
  rm -rf "$stage/DEBIAN"
}

build_rpm_from_stage() {
  local stage=$1 package=$2 version=$3 arch=$4 output=$5
  local top="$WORK/rpm-$package"
  rm -rf "$top"
  mkdir -p "$top/SPECS" "$top/SOURCES" "$top/BUILD" "$top/RPMS" "$top/SRPMS" "$top/files"
  local rpm_version=${version//-/\~}
  (
    cd "$stage"
    find usr -mindepth 1 \( -type f -o -type l \) -print | LC_ALL=C sort |
      while IFS= read -r path; do printf '"/%s"\n' "$path"; done >"$top/files/files.list"
  )
  local recommends="docker, webkit2gtk4.1, gtk3"
  local summary="Marula CLI and installer app"
  local description="Installs the marula command line tool, the release deploy tree and the
installer app. Installing or upgrading the package does not pull images,
write marula.env, or start a stack."
  if [ "$package" = marula-desktop ]; then
    recommends="webkit2gtk4.1, gtk3"
    summary="Marula desktop client"
    description="The Marula desktop client connects to a Marula instance. Installing or
upgrading the package does not deploy or reshape a stack."
  fi
  cat >"$top/SPECS/$package.spec" <<EOF
%global debug_package %{nil}
%define __os_install_post %{nil}
%define _build_id_links none
Name: $package
Version: $rpm_version
Release: 1
Summary: $summary
License: AGPL-3.0-only
URL: https://getmarula.com
BuildArch: $arch
AutoReqProv: no
Recommends: $recommends
%description
$description
%install
mkdir -p "%{buildroot}"
cp -a %{marula_stage}/. "%{buildroot}/"
%files
%defattr(-,root,root,-)
EOF
  cat "$top/files/files.list" >>"$top/SPECS/$package.spec"
  rpmbuild -bb --quiet \
    --define "_topdir $top" \
    --define "marula_stage $stage" \
    "$top/SPECS/$package.spec" >/dev/null
  found=$(find "$top/RPMS" -type f -name '*.rpm' | LC_ALL=C sort | head -n 1)
  [ -n "$found" ] || die "rpmbuild produced no package for $package"
  cp "$found" "$output"
}

build_package() {
  local stage=$1 package=$2 version=$3
  local package_version=${version//-/\~}
  if [ "$KIND" = deb ]; then
    build_deb_from_stage "$stage" "$package" "$package_version" "$DEB_ARCH" "$OUT/${package}_${package_version}_${DEB_ARCH}.deb"
    say "built $OUT/${package}_${package_version}_${DEB_ARCH}.deb"
  else
    build_rpm_from_stage "$stage" "$package" "$version" "$RPM_ARCH" "$OUT/${package}-${package_version}-1.${RPM_ARCH}.rpm"
    say "built $OUT/${package}-${package_version}-1.${RPM_ARCH}.rpm"
  fi
}

if [ "$DESKTOP_ONLY" -eq 0 ]; then
  build_package "$STAGE" marula "$VERSION"
fi

if [ -n "$DESKTOP_PACKAGE" ]; then
  [ -f "$DESKTOP_PACKAGE" ] || die "desktop package is missing: $DESKTOP_PACKAGE"
  command -v dpkg-deb >/dev/null 2>&1 || die "dpkg-deb is required to read the desktop .deb"
  DESKTOP_VERSION=${DESKTOP_VERSION:-$VERSION}
  printf '%s' "$DESKTOP_VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$' ||
    die "--desktop-version must be semver without a leading v (got $DESKTOP_VERSION)"
  DSTAGE="$WORK/desktop"
  mkdir -p "$DSTAGE"
  dpkg-deb -x "$DESKTOP_PACKAGE" "$DSTAGE"
  if [ -e "$DSTAGE/usr/bin/marula" ]; then
    die "the desktop .deb claims /usr/bin/marula, which conflicts with the marula package"
  fi
  [ -e "$DSTAGE/usr/bin/marula-desktop" ] ||
    die "the desktop .deb carries no /usr/bin/marula-desktop binary"
  build_package "$DSTAGE" marula-desktop "$DESKTOP_VERSION"
fi
