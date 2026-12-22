#!/usr/bin/env bash
# Publish generated formula/cask files to the Homebrew tap.
#
# The caller supplies HOMEBREW_TAP_TOKEN (a token with contents:write on the
# tap). The token is handed to git through a temporary askpass helper, never
# written into the remote URL or a git config file.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'publish-homebrew: %s\n' "$*" >&2; exit 1; }

SOURCE=""
TAP="MarulaHQ/homebrew-tap"
VERSION=""
while [ $# -gt 0 ]; do
  case "$1" in
    --source) [ $# -ge 2 ] || die "--source needs a value"; SOURCE=$2; shift 2 ;;
    --tap) [ $# -ge 2 ] || die "--tap needs a value"; TAP=$2; shift 2 ;;
    --version) [ $# -ge 2 ] || die "--version needs a value"; VERSION=$2; shift 2 ;;
    -h|--help)
      echo "usage: publish-homebrew.sh --source DIR --version X.Y.Z [--tap owner/repo]"
      exit 0
      ;;
    *) die "unknown argument $1" ;;
  esac
done

[ -n "$SOURCE" ] && [ -d "$SOURCE" ] || die "--source must name the generated homebrew directory"
[ -n "$VERSION" ] || die "--version is required"
[ -n "${HOMEBREW_TAP_TOKEN:-}" ] || die "HOMEBREW_TAP_TOKEN is not set"
command -v git >/dev/null 2>&1 || die "git is required"
[ -f "$SOURCE/Formula/marula.rb" ] || [ -f "$SOURCE/Casks/marula.rb" ] ||
  die "$SOURCE carries neither Formula/marula.rb nor Casks/marula.rb"

WORK=$(mktemp -d "${TMPDIR:-/tmp}/marula-tap.XXXXXX")
ASKPASS="$WORK/askpass.sh"
cat >"$ASKPASS" <<'EOF'
#!/bin/sh
printf '%s\n' "$HOMEBREW_TAP_TOKEN"
EOF
chmod 0700 "$ASKPASS"
cleanup() {
  rm -rf "$WORK"
}
trap cleanup EXIT

say "cloning $TAP"
GIT_ASKPASS="$ASKPASS" GIT_TERMINAL_PROMPT=0 \
  git -c credential.username=x-access-token clone --depth 1 \
  "https://github.com/$TAP.git" "$WORK/tap" >/dev/null

mkdir -p "$WORK/tap/Formula" "$WORK/tap/Casks"
if [ -f "$SOURCE/Formula/marula.rb" ]; then
  cp "$SOURCE/Formula/marula.rb" "$WORK/tap/Formula/marula.rb"
fi
if [ -f "$SOURCE/Casks/marula.rb" ]; then
  cp "$SOURCE/Casks/marula.rb" "$WORK/tap/Casks/marula.rb"
fi

git -C "$WORK/tap" config user.name "Marula Release"
git -C "$WORK/tap" config user.email "releases@getmarula.com"
[ -f "$SOURCE/Formula/marula.rb" ] && git -C "$WORK/tap" add Formula/marula.rb
[ -f "$SOURCE/Casks/marula.rb" ] && git -C "$WORK/tap" add Casks/marula.rb
if git -C "$WORK/tap" diff --cached --quiet; then
  say "tap already holds $VERSION; nothing to commit"
  exit 0
fi
git -C "$WORK/tap" commit -m "Update marula to ${VERSION}" >/dev/null
GIT_ASKPASS="$ASKPASS" GIT_TERMINAL_PROMPT=0 \
  git -c credential.username=x-access-token -C "$WORK/tap" push origin HEAD >/dev/null
say "published marula $VERSION to $TAP"
