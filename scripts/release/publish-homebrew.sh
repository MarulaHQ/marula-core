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

current_version() {
  sed -n 's/^[[:space:]]*version "\([^"]*\)".*$/\1/p' "$1" | head -n 1
}

decimal_greater() {
  local a=$1 b=$2
  local LC_ALL=C
  while [[ "$a" == 0* && ${#a} -gt 1 ]]; do a=${a#0}; done
  while [[ "$b" == 0* && ${#b} -gt 1 ]]; do b=${b#0}; done
  if [ "${#a}" -ne "${#b}" ]; then
    [ "${#a}" -gt "${#b}" ]
    return
  fi
  [ "$a" != "$b" ] && [[ "$a" > "$b" ]]
}

# Return success when SemVer $1 has higher precedence than $2. Build metadata
# is ignored; a stable version outranks its prereleases.
semver_greater() {
  local a=$1 b=$2
  local a_core=${a%%+*} b_core=${b%%+*}
  local a_pre="" b_pre=""
  if [[ "$a_core" == *-* ]]; then
    a_pre=${a_core#*-}
    a_core=${a_core%%-*}
  fi
  if [[ "$b_core" == *-* ]]; then
    b_pre=${b_core#*-}
    b_core=${b_core%%-*}
  fi
  local a_major a_minor a_patch b_major b_minor b_patch
  IFS=. read -r a_major a_minor a_patch <<<"$a_core"
  IFS=. read -r b_major b_minor b_patch <<<"$b_core"
  local pair x y
  for pair in "$a_major:$b_major" "$a_minor:$b_minor" "$a_patch:$b_patch"; do
    x=${pair%%:*}
    y=${pair##*:}
    if decimal_greater "$x" "$y"; then return 0; fi
    if decimal_greater "$y" "$x"; then return 1; fi
  done
  if [ -z "$a_pre" ] && [ -z "$b_pre" ]; then return 1; fi
  if [ -z "$a_pre" ]; then return 0; fi
  if [ -z "$b_pre" ]; then return 1; fi
  local -a a_ids b_ids
  IFS=. read -r -a a_ids <<<"$a_pre"
  IFS=. read -r -a b_ids <<<"$b_pre"
  local i=0 a_id b_id
  while [ "$i" -lt "${#a_ids[@]}" ] || [ "$i" -lt "${#b_ids[@]}" ]; do
    if [ "$i" -ge "${#a_ids[@]}" ]; then return 1; fi
    if [ "$i" -ge "${#b_ids[@]}" ]; then return 0; fi
    a_id=${a_ids[$i]}
    b_id=${b_ids[$i]}
    if [ "$a_id" = "$b_id" ]; then
      i=$((i + 1))
      continue
    fi
    if [[ "$a_id" =~ ^[0-9]+$ ]] && [[ "$b_id" =~ ^[0-9]+$ ]]; then
      decimal_greater "$a_id" "$b_id"
      return
    fi
    if [[ "$a_id" =~ ^[0-9]+$ ]]; then return 1; fi
    if [[ "$b_id" =~ ^[0-9]+$ ]]; then return 0; fi
    if [ "$(printf '%s\n%s\n' "$a_id" "$b_id" | LC_ALL=C sort | head -n 1)" = "$b_id" ]; then
      return 0
    fi
    return 1
  done
  return 1
}

clone_tap() {
  rm -rf "$WORK/tap"
  GIT_ASKPASS="$ASKPASS" GIT_TERMINAL_PROMPT=0 \
    git -c credential.username=x-access-token clone --depth 1 \
    "https://github.com/$TAP.git" "$WORK/tap" >/dev/null
}

attempt=1
while [ "$attempt" -le 5 ]; do
  say "cloning $TAP (attempt $attempt)"
  clone_tap
  mkdir -p "$WORK/tap/Formula" "$WORK/tap/Casks"
  changed=0
  for rel in Formula/marula.rb Casks/marula.rb; do
    [ -f "$SOURCE/$rel" ] || continue
    target="$WORK/tap/$rel"
    current=""
    if [ -f "$target" ]; then current=$(current_version "$target"); fi
    if [ -n "$current" ] && [ "$current" != "$VERSION" ] &&
      semver_greater "$current" "$VERSION"; then
      say "$rel already holds newer $current; leaving it instead of replacing it with $VERSION"
      continue
    fi
    if [ -f "$target" ] && cmp -s "$SOURCE/$rel" "$target"; then
      continue
    fi
    cp "$SOURCE/$rel" "$target"
    git -C "$WORK/tap" add "$rel"
    changed=1
  done
  if [ "$changed" -eq 0 ]; then
    say "tap already holds $VERSION; nothing to commit"
    exit 0
  fi
  git -C "$WORK/tap" config user.name "Marula Release"
  git -C "$WORK/tap" config user.email "releases@getmarula.com"
  git -C "$WORK/tap" commit -m "Update marula to ${VERSION}" >/dev/null
  push_log="$WORK/push.log"
  if GIT_ASKPASS="$ASKPASS" GIT_TERMINAL_PROMPT=0 \
    git -c credential.username=x-access-token -C "$WORK/tap" push origin HEAD \
    >/dev/null 2>"$push_log"; then
    say "published marula $VERSION to $TAP"
    exit 0
  fi
  if [ "$attempt" -ge 5 ]; then
    cat "$push_log" >&2
    die "could not push marula $VERSION to $TAP after 5 attempts"
  fi
  say "push was rejected; retrying from the latest tap revision"
  sleep "$attempt"
  attempt=$((attempt + 1))
done
