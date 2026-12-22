#!/usr/bin/env bash
# Remove the Marula desktop client from this machine.
#
# Two halves, and they are separate on purpose:
#
#   1. the app bundle — what a person means by "uninstall";
#   2. the data dir — the embedded database, `desktop-secret`, `printers.json`,
#      `connection.json` and `window-state.json`.
#
# The second half is only removed with `--purge`, and only after the script
# says what it holds. Deleting a database is not a side effect of tidying an
# Applications folder, and a connected client's only local state is one address,
# which the person may well want to keep.
#
# Dry run by default, like scripts/dev-clean.sh: run it, read the plan, then
# pass --go.
#
#   scripts/uninstall-desktop.sh                     # what would be removed
#   scripts/uninstall-desktop.sh --go                # remove the app bundle
#   scripts/uninstall-desktop.sh --purge --go        # and the data dir
#   scripts/uninstall-desktop.sh --app dist/Marula.app --go
set -euo pipefail

DATA_DIR_MACOS="$HOME/Library/Application Support/Marula"
DATA_DIR_OTHER="$HOME/.local/share/Marula"
BUNDLE_ID="org.marula.desktop"

APPLY=0
PURGE=0
REFUSED=0
APPS=()

usage() {
  cat <<'USAGE'
Usage: scripts/uninstall-desktop.sh [--app <path>] [--purge] [--go]

  --app <path>  Remove this bundle in addition to the default locations.
  --purge       Also remove the app data dir (the embedded database, the
                install secret, the printer list, the saved connection).
  --go          Apply. Without it the script prints the plan and stops.
  --help        Print this.
USAGE
}

while [ $# -gt 0 ]; do
  case "$1" in
    --app)
      [ $# -ge 2 ] || { echo "error: --app needs a path" >&2; exit 2; }
      APPS+=("$2")
      shift 2
      ;;
    --purge) PURGE=1; shift ;;
    --go) APPLY=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

if [ "$(uname -s)" = "Darwin" ]; then
  DATA_DIR="$DATA_DIR_MACOS"
else
  DATA_DIR="$DATA_DIR_OTHER"
fi

# Read CFBundleIdentifier from an XML Info.plist. Prefer plutil; when it is
# absent or fails, scan the plist for the key's own <string> value. A missing,
# malformed or non-string value yields no output, so the caller rejects the
# bundle instead of trusting another field's string.
read_bundle_identifier() {
  local plist="$1" identifier=""
  if command -v plutil >/dev/null 2>&1; then
    identifier=$(plutil -extract CFBundleIdentifier raw -o - "$plist" 2>/dev/null || true)
  fi
  if [ -z "$identifier" ]; then
    identifier=$(awk '
      BEGIN { in_comment = 0; depth = 0; root_done = 0; want = 0; found = 0; bad = 0 }
      function scan(s,   tag, endtag, idx, val) {
        while (match(s, /<[^>]+>/)) {
          tag = substr(s, RSTART + 1, RLENGTH - 2)
          s = substr(s, RSTART + RLENGTH)
          if (tag == "dict") {
            if (want || (depth == 0 && root_done)) { bad = 1; return 0 }
            depth++
            continue
          }
          if (tag == "/dict") {
            if (want || depth == 0) { bad = 1; return 0 }
            depth--
            if (depth == 0) root_done = 1
            continue
          }
          if (tag == "key" || tag == "string") {
            endtag = "</" tag ">"
            idx = index(s, endtag)
            if (idx == 0) { bad = 1; return 0 }
            val = substr(s, 1, idx - 1)
            s = substr(s, idx + length(endtag))
            if (depth != 1) continue
            if (tag == "key") {
              if (want) { bad = 1; return 0 }
              want = (val == "CFBundleIdentifier")
            } else if (want) {
              value = val
              found = 1
              return 1
            }
          } else if (want) {
            bad = 1
            return 0
          }
        }
        return 0
      }
      {
        line = $0
        clean = ""
        while (length(line) > 0) {
          if (in_comment) {
            p = index(line, "-->")
            if (p == 0) { line = "" }
            else { line = substr(line, p + 3); in_comment = 0 }
          } else {
            p = index(line, "<!--")
            if (p == 0) { clean = clean line; line = "" }
            else {
              clean = clean substr(line, 1, p - 1)
              line = substr(line, p + 4)
              in_comment = 1
            }
          }
        }
        if (found || bad) next
        if (scan(clean)) exit 0
      }
      END {
        if (found && !bad) print value
        else exit 1
      }
    ' "$plist" 2>/dev/null || true)
  fi
  printf '%s\n' "$identifier"
}

# The bundle's own identifier is the only proof that a `.app` is ours. A path
# that does not carry it is named and skipped, never removed: an uninstaller
# that deletes by path alone is one typo away from someone's other app.
is_marula_bundle() {
  local app="$1" plist identifier
  [ -d "$app" ] || return 1
  plist="$app/Contents/Info.plist"
  [ -f "$plist" ] || return 1
  identifier=$(read_bundle_identifier "$plist")
  [ "$identifier" = "$BUNDLE_ID" ]
}

# Default locations: the installed app, and the repo-local build the desktop
# script leaves in dist/.
REPO_ROOT=$(cd "$(dirname "$0")/.." && pwd)
APP_DIRS="${MARULA_DESKTOP_APP_DIRS-/Applications:$HOME/Applications:$REPO_ROOT/dist}"
DEFAULT_APPS=()
IFS=':' read -r -a app_dirs <<<"$APP_DIRS"
for dir in "${app_dirs[@]}"; do
  [ -n "$dir" ] && DEFAULT_APPS+=("$dir/Marula.app")
done

consider_app() {
  local app="$1" named="$2" existing
  case "$app" in
    /*) ;;
    *) app="$PWD/$app" ;;
  esac
  for existing in ${FOUND[@]+"${FOUND[@]}"}; do
    [ "$existing" = "$app" ] && return 0
  done
  if is_marula_bundle "$app"; then
    FOUND+=("$app")
  elif [ -e "$app" ] || [ -L "$app" ]; then
    if [ "$named" -eq 1 ]; then
      echo "refuse $app — not a Marula app bundle (identifier is not $BUNDLE_ID)" >&2
      REFUSED=1
    else
      echo "skip $app — not a Marula app bundle (identifier is not $BUNDLE_ID)" >&2
    fi
  fi
}

FOUND=()
for app in ${DEFAULT_APPS[@]+"${DEFAULT_APPS[@]}"}; do
  consider_app "$app" 0
done
for app in ${APPS[@]+"${APPS[@]}"}; do
  consider_app "$app" 1
done

if [ "$REFUSED" -ne 0 ]; then
  echo "Refusing to remove anything: a named path does not carry Marula's identifier." >&2
  exit 2
fi

if [ "${#FOUND[@]}" -eq 0 ] && [ "$PURGE" -eq 0 ]; then
  echo "Nothing to remove: no Marula.app found in the default locations, and --purge was not given."
  echo "Pass --app <path> if the bundle lives somewhere else."
  exit 0
fi

echo "Marula desktop uninstall"
echo
if [ "${#FOUND[@]}" -gt 0 ]; then
  echo "App bundles:"
  for app in "${FOUND[@]}"; do
    echo "  rm -rf \"$app\""
  done
else
  echo "App bundles: none found"
fi

if [ "$PURGE" -eq 1 ]; then
  echo
  if [ -d "$DATA_DIR" ]; then
    SIZE=$(du -sh "$DATA_DIR" 2>/dev/null | cut -f1 || true)
    SIZE=${SIZE:-unknown}
    echo "App data ($SIZE): $DATA_DIR"
    for entry in connection.json desktop-secret printers.json window-state.json pgdata; do
      [ -e "$DATA_DIR/$entry" ] && echo "  $entry"
    done
    echo "  rm -rf \"$DATA_DIR\""
    echo
    echo "This removes the embedded database and the install secret. Sealed rows"
    echo "written under that secret cannot be opened by a later install."
  else
    echo "App data: none at $DATA_DIR"
  fi
fi

if [ "$APPLY" -eq 0 ]; then
  echo
  echo "Dry run. Nothing was removed. Re-run with --go to apply."
  exit 0
fi

for app in ${FOUND[@]+"${FOUND[@]}"}; do
  rm -rf "$app"
  echo "removed $app"
done

if [ "$PURGE" -eq 1 ] && [ -d "$DATA_DIR" ]; then
  rm -rf "$DATA_DIR"
  echo "removed $DATA_DIR"
fi

echo "done"
