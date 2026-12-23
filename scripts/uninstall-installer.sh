#!/usr/bin/env bash
# Remove the Marula installer from this machine, without touching an instance.
#
# Two halves, and they are separate on purpose:
#
#   1. the installer artifacts — the macOS `Marula Installer.app` bundle (and
#      its app-support directory) and the release bundle the one-line installer
#      keeps (`~/.local/bin/marula`, `~/.local/share/marula`);
#   2. the Marula instance itself, only with `--purge`, and only by calling
#      `marula uninstall --purge`. This script never deletes Docker resources,
#      volumes or an install directory itself.
#
# Removing the installer is not removing the product. A host that runs a stack
# keeps `~/marula`, its volumes and its running services when the installer is
# removed; the instance has its own removal verb. `--purge` runs that verb
# first, and refuses to remove the installer files if it fails.
#
# Dry run by default, like scripts/uninstall-desktop.sh: run it, read the plan,
# then pass --go.
#
#   scripts/uninstall-installer.sh                          # what would be removed
#   scripts/uninstall-installer.sh --go                     # remove the installer only
#   scripts/uninstall-installer.sh --purge --go             # and the instance at ~/marula
#   scripts/uninstall-installer.sh --purge --go --instance /srv/marula
#   scripts/uninstall-installer.sh --app "/Applications/Marula Installer.app" --go
set -euo pipefail

BUNDLE_ID="org.marula.installer"
BINARY_MARKER="Marula PSA operations CLI"

APPLY=0
PURGE=0
REFUSED=0
APPS=()
TARGET_BIN="${MARULA_BIN:-$HOME/.local/bin/marula}"
TARGET_BUNDLE="${MARULA_BUNDLE_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/marula}"
INSTANCE_DIR="${MARULA_INSTALL_DIR:-$HOME/marula}"

usage() {
  cat <<'USAGE'
Usage: scripts/uninstall-installer.sh [options]

  --app <path>       Also remove this Marula Installer app bundle (repeatable).
                     The bundle's identifier must be org.marula.installer.
  --bin <path>       Remove this CLI path instead of ~/.local/bin/marula.
  --bundle <path>    Remove this release-bundle root instead of
                     ~/.local/share/marula.
  --instance <path>  Instance directory passed to `marula uninstall --purge`.
                     Default: ~/marula.
  --purge            Also run `marula uninstall --purge` for the instance.
                     Installer files stay in place if that command fails;
                     resources the engine already removed are not restored.
  --go               Apply. Without it the script prints the plan and stops.
  --help             Print this.

The installer's removal path never removes an instance on its own. Docker,
volumes and the install directory are left alone unless --purge asks the engine
to remove the instance.
USAGE
}

while [ $# -gt 0 ]; do
  case "$1" in
    --app)
      [ $# -ge 2 ] || { echo "error: --app needs a path" >&2; exit 2; }
      APPS+=("$2")
      shift 2
      ;;
    --app=*)
      [ -n "${1#--app=}" ] || { echo "error: --app needs a path" >&2; exit 2; }
      APPS+=("${1#--app=}")
      shift
      ;;
    --bin)
      [ $# -ge 2 ] || { echo "error: --bin needs a path" >&2; exit 2; }
      TARGET_BIN="$2"
      shift 2
      ;;
    --bin=*)
      [ -n "${1#--bin=}" ] || { echo "error: --bin needs a path" >&2; exit 2; }
      TARGET_BIN="${1#--bin=}"
      shift
      ;;
    --bundle)
      [ $# -ge 2 ] || { echo "error: --bundle needs a path" >&2; exit 2; }
      TARGET_BUNDLE="$2"
      shift 2
      ;;
    --bundle=*)
      [ -n "${1#--bundle=}" ] || { echo "error: --bundle needs a path" >&2; exit 2; }
      TARGET_BUNDLE="${1#--bundle=}"
      shift
      ;;
    --instance)
      [ $# -ge 2 ] || { echo "error: --instance needs a path" >&2; exit 2; }
      INSTANCE_DIR="$2"
      shift 2
      ;;
    --instance=*)
      [ -n "${1#--instance=}" ] || { echo "error: --instance needs a path" >&2; exit 2; }
      INSTANCE_DIR="${1#--instance=}"
      shift
      ;;
    --purge) PURGE=1; shift ;;
    --go) APPLY=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

abs_path() {
  local path="$1"
  case "$path" in
    /*) printf '%s\n' "$path" ;;
    *) printf '%s\n' "$PWD/$path" ;;
  esac
}

TARGET_BIN=$(abs_path "$TARGET_BIN")
TARGET_BUNDLE=$(abs_path "$TARGET_BUNDLE")
INSTANCE_DIR=$(abs_path "$INSTANCE_DIR")

if [ "$(uname -s)" = "Darwin" ]; then
  APP_SUPPORT="$HOME/Library/Application Support/org.marula.installer"
  APP_DIRS="${MARULA_INSTALLER_APP_DIRS-/Applications:$HOME/Applications}"
else
  APP_SUPPORT="${XDG_DATA_HOME:-$HOME/.local/share}/org.marula.installer"
  APP_DIRS="${MARULA_INSTALLER_APP_DIRS-}"
fi
DEFAULT_APPS=()
if [ -n "$APP_DIRS" ]; then
  IFS=':' read -r -a app_dirs <<<"$APP_DIRS"
  for dir in "${app_dirs[@]}"; do
    [ -n "$dir" ] && DEFAULT_APPS+=("$dir/Marula Installer.app")
  done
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

# The app bundle's identifier is the only proof that a `.app` is ours. A path
# that does not carry it is named and refused, never removed.
is_marula_app() {
  local app="$1" plist identifier
  [ -d "$app" ] && [ ! -L "$app" ] || return 1
  plist="$app/Contents/Info.plist"
  [ -f "$plist" ] || return 1
  identifier=$(read_bundle_identifier "$plist")
  [ "$identifier" = "$BUNDLE_ID" ]
}

# The CLI binary carries the product's clap description in its bytes
# (`about = "Marula PSA operations CLI"` in crates/marula-core-cli/src/main.rs).
# Reading that marker proves the path is our binary without executing it during
# an uninstall.
is_marula_binary() {
  local path="$1"
  [ -f "$path" ] && [ -x "$path" ] || return 1
  [ "$(basename "$path")" = "marula" ] || return 1
  grep -aqF "$BINARY_MARKER" "$path" 2>/dev/null
}

has_release_schema() {
  local manifest="$1"
  [ -f "$manifest" ] || return 1
  grep -Eq '"schema"[[:space:]]*:[[:space:]]*"marula\.release/1"' "$manifest" 2>/dev/null
}

# A release directory is named `marula-<version>-<os>-<arch>` (or the offline
# wrapper) and holds the signed-release marker `release.json`. The offline
# wrapper keeps one nested release directory inside it.
is_marula_release_dir() {
  local dir="$1" base inner
  [ -d "$dir" ] && [ ! -L "$dir" ] || return 1
  base=$(basename "$dir")
  [[ "$base" =~ ^marula-[0-9][^/]*-[a-z0-9][a-z0-9-]*-[a-z0-9][a-z0-9-]*$ ]] || return 1
  if has_release_schema "$dir/release.json"; then
    return 0
  fi
  case "$base" in
    *-offline-*)
      local nested=()
      shopt -s nullglob
      nested=("$dir"/marula-*)
      shopt -u nullglob
      [ "${#nested[@]}" -eq 1 ] || return 1
      inner="${nested[0]}"
      [ -d "$inner" ] && [ ! -L "$inner" ] || return 1
      has_release_schema "$inner/release.json"
      ;;
    *) return 1 ;;
  esac
}

# The bundle root holds release directories written by bootstrap-install.sh,
# each carrying the release.json the assembler writes (schema marula.release/1).
# A transient `.unpack.*` staging directory from an interrupted unpack is ours
# too; any other entry means the path is not ours to delete.
bundle_is_marula() {
  local root="$1" entry name
  local entries=()
  local found=0
  [ -d "$root" ] && [ ! -L "$root" ] || return 1
  shopt -s nullglob dotglob
  entries=("$root"/*)
  shopt -u nullglob dotglob
  [ "${#entries[@]}" -gt 0 ] || return 1
  for entry in "${entries[@]}"; do
    name=$(basename "$entry")
    case "$name" in
      .unpack.*) continue ;;
    esac
    is_marula_release_dir "$entry" || return 1
    found=1
  done
  [ "$found" -eq 1 ]
}

find_bundle_cli() {
  local root="$1" dir inner
  local dirs=()
  local nested=()
  shopt -s nullglob
  dirs=("$root"/marula-*)
  shopt -u nullglob
  for dir in "${dirs[@]}"; do
    if is_marula_binary "$dir/marula"; then
      printf '%s\n' "$dir/marula"
      return 0
    fi
    shopt -s nullglob
    nested=("$dir"/marula-*)
    shopt -u nullglob
    if [ "${#nested[@]}" -eq 1 ]; then
      inner="${nested[0]}"
      if is_marula_binary "$inner/marula"; then
        printf '%s\n' "$inner/marula"
        return 0
      fi
    fi
  done
  return 1
}

consider_app() {
  local app="$1" named="$2" existing
  app=$(abs_path "$app")
  for existing in ${FOUND_APPS[@]+"${FOUND_APPS[@]}"}; do
    [ "$existing" = "$app" ] && return 0
  done
  if is_marula_app "$app"; then
    FOUND_APPS+=("$app")
  elif [ -e "$app" ] || [ -L "$app" ]; then
    if [ "$named" -eq 1 ]; then
      echo "refuse $app — not a Marula Installer app (identifier is not $BUNDLE_ID)" >&2
      REFUSED=1
    else
      echo "skip $app — not a Marula Installer app (identifier is not $BUNDLE_ID)" >&2
    fi
  fi
}

FOUND_APPS=()
for app in ${DEFAULT_APPS[@]+"${DEFAULT_APPS[@]}"}; do
  consider_app "$app" 0
done
for app in ${APPS[@]+"${APPS[@]}"}; do
  consider_app "$app" 1
done

FOUND_BIN=""
if [ -e "$TARGET_BIN" ] || [ -L "$TARGET_BIN" ]; then
  if is_marula_binary "$TARGET_BIN"; then
    FOUND_BIN="$TARGET_BIN"
  else
    echo "refuse $TARGET_BIN — not a Marula CLI binary" >&2
    REFUSED=1
  fi
fi

FOUND_BUNDLE=""
if [ -e "$TARGET_BUNDLE" ] || [ -L "$TARGET_BUNDLE" ]; then
  if bundle_is_marula "$TARGET_BUNDLE"; then
    FOUND_BUNDLE="$TARGET_BUNDLE"
  else
    echo "refuse $TARGET_BUNDLE — not a Marula release bundle (no marula.release/1 directory)" >&2
    REFUSED=1
  fi
fi

if [ "$REFUSED" -ne 0 ]; then
  echo "Refusing to remove anything: a named path does not carry Marula's identifier." >&2
  exit 2
fi

# Resolve a path to its physical location. Return failure when the path cannot
# be resolved (unreadable directory, missing parent) so containment checks fail
# closed instead of comparing an unnormalized string.
canonical_path() {
  local path="$1" dir base
  if [ -d "$path" ]; then
    (cd "$path" 2>/dev/null && pwd -P) || return 1
    return 0
  fi
  dir=$(dirname "$path")
  base=$(basename "$path")
  if [ -d "$dir" ] && dir=$(cd "$dir" 2>/dev/null && pwd -P); then
    if [ "$dir" = "/" ]; then
      printf '/%s\n' "$base"
    else
      printf '%s/%s\n' "$dir" "$base"
    fi
    return 0
  fi
  return 1
}

# Return 0 when $1 contains $2, or when either path cannot be resolved (fail
# closed: the caller refuses the target).
path_contains() {
  local container contained
  container=$(canonical_path "$1") || return 0
  contained=$(canonical_path "$2") || return 0
  [ "$container" = "$contained" ] && return 0
  container="${container%/}/"
  case "$contained" in
    "$container"*) return 0 ;;
  esac
  return 1
}

refuse_if_instance_inside() {
  local target="$1"
  [ -n "$target" ] || return 0
  if path_contains "$target" "$INSTANCE_DIR"; then
    echo "refuse $target — it contains the instance at $INSTANCE_DIR" >&2
    REFUSED=1
  fi
}

for app in ${FOUND_APPS[@]+"${FOUND_APPS[@]}"}; do
  refuse_if_instance_inside "$app"
done
if [ "${#FOUND_APPS[@]}" -gt 0 ] && { [ -d "$APP_SUPPORT" ] || [ -L "$APP_SUPPORT" ]; }; then
  refuse_if_instance_inside "$APP_SUPPORT"
fi
if [ -n "$FOUND_BUNDLE" ]; then
  refuse_if_instance_inside "$FOUND_BUNDLE"
fi
if [ -n "$FOUND_BIN" ]; then
  refuse_if_instance_inside "$FOUND_BIN"
fi
if [ "$REFUSED" -ne 0 ]; then
  echo "Refusing to remove anything: a removal target contains the instance or a backup." >&2
  exit 2
fi

if [ "${#FOUND_APPS[@]}" -eq 0 ] && [ -z "$FOUND_BIN" ] && [ -z "$FOUND_BUNDLE" ] && [ "$PURGE" -eq 0 ]; then
  echo "Nothing to remove: no Marula installer found at the default locations, and --purge was not given."
  echo "Pass --app, --bin or --bundle if the installer lives somewhere else."
  exit 0
fi

ENGINE=""
if [ -n "$FOUND_BIN" ]; then
  ENGINE="$FOUND_BIN"
elif [ -n "$FOUND_BUNDLE" ]; then
  ENGINE=$(find_bundle_cli "$FOUND_BUNDLE" || true)
fi

echo "Marula installer uninstall"
echo
if [ "${#FOUND_APPS[@]}" -gt 0 ]; then
  echo "Installer app bundles:"
  for app in "${FOUND_APPS[@]}"; do
    echo "  rm -rf \"$app\""
  done
else
  echo "Installer app bundles: none found"
fi

if [ "${#FOUND_APPS[@]}" -gt 0 ] && { [ -d "$APP_SUPPORT" ] || [ -L "$APP_SUPPORT" ]; }; then
  echo
  if [ -d "$APP_SUPPORT" ] && [ ! -L "$APP_SUPPORT" ]; then
    SIZE=$(du -sh "$APP_SUPPORT" 2>/dev/null | cut -f1 || true)
    SIZE=${SIZE:-unknown}
    echo "App support ($SIZE): $APP_SUPPORT"
    shopt -s dotglob nullglob
    for entry in "$APP_SUPPORT"/*; do
      echo "  $(basename "$entry")"
    done
    shopt -u dotglob nullglob
    echo "  rm -rf \"$APP_SUPPORT\""
  else
    echo "App support: refuse $APP_SUPPORT — not an installer app-support directory"
    REFUSED=1
  fi
fi

echo
if [ -n "$FOUND_BIN" ]; then
  echo "CLI binary:"
  echo "  rm -f \"$FOUND_BIN\""
else
  echo "CLI binary: none at $TARGET_BIN"
fi

echo
if [ -n "$FOUND_BUNDLE" ]; then
  echo "Release bundle:"
  echo "  rm -rf \"$FOUND_BUNDLE\""
else
  echo "Release bundle: none at $TARGET_BUNDLE"
fi

if [ "$REFUSED" -ne 0 ]; then
  echo
  echo "Refusing to remove anything: the installer app-support path is not ours." >&2
  exit 2
fi

if [ "$PURGE" -eq 1 ]; then
  echo
  echo "Instance purge:"
  if [ -n "$ENGINE" ]; then
    echo "  \"$ENGINE\" uninstall --dir \"$INSTANCE_DIR\" --purge --apply"
  else
    echo "  marula uninstall --dir \"$INSTANCE_DIR\" --purge --apply"
  fi
  echo "  Runs the engine's backup, typed confirmation and ownership checks; the script never removes Docker resources itself."
  echo "  If that command fails, no installer file is removed."
else
  echo
  echo "The instance at $INSTANCE_DIR is not touched. Pass --purge to call its engine uninstall, or use marula uninstall directly."
fi

if [ "$APPLY" -eq 0 ]; then
  echo
  echo "Dry run. Nothing was removed. Re-run with --go to apply."
  exit 0
fi

if [ "$PURGE" -eq 1 ]; then
  if [ -z "$ENGINE" ]; then
    echo "refuse: no verified marula CLI was found to run the instance uninstall; nothing was removed." >&2
    exit 2
  fi
  if ! "$ENGINE" uninstall --dir "$INSTANCE_DIR" --purge --apply; then
    echo "refused: marula uninstall --purge failed; the installer files were left in place." >&2
    exit 1
  fi
fi

for app in ${FOUND_APPS[@]+"${FOUND_APPS[@]}"}; do
  rm -rf "$app"
  echo "removed $app"
done

if [ "${#FOUND_APPS[@]}" -gt 0 ] && [ -d "$APP_SUPPORT" ] && [ ! -L "$APP_SUPPORT" ]; then
  rm -rf "$APP_SUPPORT"
  echo "removed $APP_SUPPORT"
fi

if [ -n "$FOUND_BIN" ]; then
  rm -f "$FOUND_BIN"
  echo "removed $FOUND_BIN"
fi

if [ -n "$FOUND_BUNDLE" ]; then
  rm -rf "$FOUND_BUNDLE"
  echo "removed $FOUND_BUNDLE"
fi

if [ "$PURGE" -eq 1 ]; then
  echo "the instance at $INSTANCE_DIR was removed by marula uninstall"
else
  echo "the instance at $INSTANCE_DIR was not touched"
fi

echo "done"
