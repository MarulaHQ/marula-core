#!/usr/bin/env bash
# test-uninstall.sh — refusal and preserve-data checks for the uninstall scripts.
#
# Both scripts remove only what carries Marula's identifier, and neither takes
# an instance with it. These tests run them against a temporary home, a fake
# engine binary and fake app bundles, so nothing on the real machine is touched.
#
#   scripts/test-uninstall.sh
set -euo pipefail

REPO=$(cd "$(dirname "$0")/.." && pwd)
INSTALLER="$REPO/scripts/uninstall-installer.sh"
DESKTOP="$REPO/scripts/uninstall-desktop.sh"
TMP=$(mktemp -d "${TMPDIR:-/tmp}/marula-uninstall-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

OUT=""
STATUS=0

run() {
  set +e
  OUT=$("$@" 2>&1)
  STATUS=$?
  set -e
}

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

assert_status() {
  [ "$STATUS" -eq "$1" ] || fail "$2 (status $STATUS, expected $1): $OUT"
}

assert_contains() {
  case "$OUT" in
    *"$1"*) ;;
    *) fail "$2 (missing '$1'): $OUT" ;;
  esac
}

assert_file() {
  [ -e "$1" ] || fail "$2 (missing $1)"
}

assert_absent() {
  [ ! -e "$1" ] || fail "$2 (left $1)"
}

assert_log_contains() {
  [ -f "$MARULA_TEST_LOG" ] || fail "$2 (engine was not called)"
  grep -Fq -- "$1" "$MARULA_TEST_LOG" || fail "$2 (missing '$1' in engine log: $(cat "$MARULA_TEST_LOG"))"
}

new_home() {
  CASE_DIR=$(mktemp -d "$TMP/case.XXXXXX")
  HOME_DIR="$CASE_DIR/home"
  mkdir -p "$HOME_DIR/.local/bin" "$HOME_DIR/.local/share"
  export HOME="$HOME_DIR"
  export XDG_DATA_HOME="$HOME_DIR/.local/share"
  unset MARULA_BUNDLE_DIR MARULA_INSTALL_DIR MARULA_BIN MARULA_TEST_EXIT || true
  export MARULA_INSTALLER_APP_DIRS="$CASE_DIR/apps/installer"
  export MARULA_DESKTOP_APP_DIRS="$CASE_DIR/apps/desktop"
  export MARULA_TEST_LOG="$CASE_DIR/engine.log"
  INSTANCE="$HOME_DIR/marula"
  mkdir -p "$INSTANCE"
  printf 'keep this instance\n' >"$INSTANCE/marula.env"
  BUNDLE="$HOME_DIR/.local/share/marula"
  BIN="$HOME_DIR/.local/bin/marula"
}

write_fake_cli() {
  local path="$1"
  mkdir -p "$(dirname "$path")"
  cat >"$path" <<'CLI'
#!/bin/sh
# Marula PSA operations CLI
if [ "${1:-}" = "uninstall" ]; then
  if [ -n "${MARULA_TEST_LOG:-}" ]; then
    printf '%s\n' "$*" >>"$MARULA_TEST_LOG"
  fi
  exit "${MARULA_TEST_EXIT:-0}"
fi
exit 0
CLI
  chmod +x "$path"
}

write_release() {
  local root="$1" name="$2"
  mkdir -p "$root/$name"
  cat >"$root/$name/release.json" <<'JSON'
{
  "schema": "marula.release/1",
  "version": "1.2.3"
}
JSON
}

write_app() {
  local app="$1" identifier="$2"
  mkdir -p "$app/Contents"
  cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key>
  <string>$identifier</string>
</dict>
</plist>
PLIST
}

write_app_body() {
  local app="$1"
  mkdir -p "$app/Contents"
  cat >"$app/Contents/Info.plist"
}

app_support_dir() {
  if [ "$(uname -s)" = "Darwin" ]; then
    printf '%s\n' "$HOME/Library/Application Support/org.marula.installer"
  else
    printf '%s\n' "$XDG_DATA_HOME/org.marula.installer"
  fi
}

desktop_data_dir() {
  if [ "$(uname -s)" = "Darwin" ]; then
    printf '%s\n' "$HOME/Library/Application Support/Marula"
  else
    printf '%s\n' "$HOME/.local/share/Marula"
  fi
}

echo "installer: dry run leaves everything in place"
new_home
write_fake_cli "$BIN"
write_release "$BUNDLE" "marula-1.2.3-linux-x64"
run bash "$INSTALLER"
assert_status 0 "dry run"
assert_contains "Dry run. Nothing was removed." "dry run"
assert_contains "rm -f \"$BIN\"" "dry run names the binary"
assert_contains "rm -rf \"$BUNDLE\"" "dry run names the bundle"
assert_contains "is not touched" "dry run says the instance is preserved"
assert_file "$BIN" "dry run removed the binary"
assert_file "$BUNDLE/marula-1.2.3-linux-x64/release.json" "dry run removed the bundle"
assert_file "$INSTANCE/marula.env" "dry run touched the instance"
[ ! -s "$MARULA_TEST_LOG" ] || fail "dry run called the engine"

echo "installer: --go removes only the installer, never the instance"
run bash "$INSTALLER" --go
assert_status 0 "apply without purge"
assert_absent "$BIN" "apply kept the binary"
assert_absent "$BUNDLE" "apply kept the bundle"
assert_file "$INSTANCE/marula.env" "apply touched the instance"
assert_contains "was not touched" "apply names the preserved instance"
[ ! -s "$MARULA_TEST_LOG" ] || fail "apply without purge called the engine"

echo "installer: refuses foreign paths without removing anything"
new_home
mkdir -p "$BUNDLE"
printf 'not a release\n' >"$BUNDLE/notes.txt"
printf 'keep\n' >"$BIN"
chmod +x "$BIN"
run bash "$INSTALLER" --go
assert_status 2 "foreign paths"
assert_contains "refuse" "foreign paths"
assert_file "$BUNDLE/notes.txt" "refusal removed a foreign bundle"
assert_file "$BIN" "refusal removed a foreign binary"

new_home
write_fake_cli "$HOME_DIR/not-marula"
run bash "$INSTALLER" --bin "$HOME_DIR/not-marula" --go
assert_status 2 "foreign binary name"
assert_file "$HOME_DIR/not-marula" "foreign binary name was removed"

new_home
write_fake_cli "$HOME_DIR/not-marula"
run bash "$INSTALLER" "--bin=$HOME_DIR/not-marula" --go
assert_status 2 "foreign binary name with equals flag"
assert_file "$HOME_DIR/not-marula" "foreign binary name with equals flag was removed"

echo "installer: offline bundle shape and a stale unpack staging dir are accepted"
new_home
write_release "$BUNDLE/marula-1.2.3-offline-linux-x64" "marula-1.2.3-linux-x64"
printf 'images\n' >"$BUNDLE/marula-1.2.3-offline-linux-x64/images.list"
mkdir -p "$BUNDLE/.unpack.123"
printf 'partial\n' >"$BUNDLE/.unpack.123/partial"
run bash "$INSTALLER" --go
assert_status 0 "offline bundle"
assert_absent "$BUNDLE" "offline bundle"
assert_file "$INSTANCE/marula.env" "offline bundle touched the instance"

echo "installer: refuses a removal target that contains the instance"
new_home
write_release "$BUNDLE" "marula-1.2.3-linux-x64"
NESTED_INSTANCE="$BUNDLE/marula-1.2.3-linux-x64/instance"
mkdir -p "$NESTED_INSTANCE"
printf 'keep\n' >"$NESTED_INSTANCE/marula.env"
run bash "$INSTALLER" --go --instance "$NESTED_INSTANCE"
assert_status 2 "instance inside bundle"
assert_contains "contains the instance" "instance inside bundle"
assert_file "$NESTED_INSTANCE/marula.env" "instance inside bundle was removed"
run bash "$INSTALLER" --purge --go --instance "$NESTED_INSTANCE"
assert_status 2 "purge with instance inside bundle"
[ ! -s "$MARULA_TEST_LOG" ] || fail "overlap check called the engine before refusing"

echo "installer: refuses when containment cannot resolve a path"
new_home
write_release "$BUNDLE" "marula-1.2.3-linux-x64"
ln -s "$BUNDLE" "$CASE_DIR/bundle-link"
run bash "$INSTALLER" --go --instance "$CASE_DIR/bundle-link/missing/instance"
assert_status 2 "unresolvable instance path"
assert_contains "contains the instance" "unresolvable instance path"
assert_file "$BUNDLE/marula-1.2.3-linux-x64/release.json" "unresolvable instance path removed the bundle"

new_home
write_release "$BUNDLE" "marula-1.2.3-linux-x64"
BLOCKED_INSTANCE="$BUNDLE/marula-1.2.3-linux-x64/blocked-instance"
mkdir -p "$BLOCKED_INSTANCE"
chmod 000 "$BLOCKED_INSTANCE"
run bash "$INSTALLER" --go --instance "$BLOCKED_INSTANCE"
chmod 700 "$BLOCKED_INSTANCE"
assert_status 2 "unreadable instance directory"
assert_contains "contains the instance" "unreadable instance directory"
assert_file "$BUNDLE/marula-1.2.3-linux-x64/release.json" "unreadable instance directory removed the bundle"

new_home
write_release "$BUNDLE" "marula-1.2.3-linux-x64"
BLOCKED_PARENT="$BUNDLE/marula-1.2.3-linux-x64/blocked-parent"
mkdir -p "$BLOCKED_PARENT"
chmod 000 "$BLOCKED_PARENT"
run bash "$INSTALLER" --go --instance "$BLOCKED_PARENT/instance"
chmod 700 "$BLOCKED_PARENT"
assert_status 2 "unreadable instance parent"
assert_contains "contains the instance" "unreadable instance parent"
assert_file "$BUNDLE/marula-1.2.3-linux-x64/release.json" "unreadable instance parent removed the bundle"

echo "installer: --purge calls the engine before removing the installer"
new_home
write_fake_cli "$BIN"
write_release "$BUNDLE" "marula-1.2.3-linux-x64"
CUSTOM_INSTANCE="$CASE_DIR/custom-instance"
mkdir -p "$CUSTOM_INSTANCE"
run bash "$INSTALLER" --purge --go --instance "$CUSTOM_INSTANCE"
assert_status 0 "purge success"
assert_log_contains "uninstall --dir $CUSTOM_INSTANCE --purge --apply" "purge success engine args"
assert_absent "$BIN" "purge success kept the binary"
assert_absent "$BUNDLE" "purge success kept the bundle"

echo "installer: a failed --purge leaves the installer in place"
new_home
write_fake_cli "$BIN"
write_release "$BUNDLE" "marula-1.2.3-linux-x64"
run env MARULA_TEST_EXIT=7 bash "$INSTALLER" --purge --go
assert_status 1 "purge failure"
assert_contains "left in place" "purge failure"
assert_file "$BIN" "failed purge removed the binary"
assert_file "$BUNDLE/marula-1.2.3-linux-x64/release.json" "failed purge removed the bundle"

echo "installer: --purge finds the CLI inside the release bundle"
new_home
write_fake_cli "$BUNDLE/marula-1.2.3-linux-x64/marula"
write_release "$BUNDLE" "marula-1.2.3-linux-x64"
run bash "$INSTALLER" --purge --go
assert_status 0 "bundle engine purge"
assert_log_contains "uninstall --dir $INSTANCE --purge --apply" "bundle engine purge args"
assert_absent "$BUNDLE" "bundle engine purge kept the bundle"
assert_file "$INSTANCE/marula.env" "bundle engine purge script removed the instance"

echo "installer: macOS app bundle and its app support remove without the instance"
new_home
GOOD_APP="$CASE_DIR/Marula Installer.app"
write_app "$GOOD_APP" "org.marula.installer"
SUPPORT=$(app_support_dir)
mkdir -p "$SUPPORT"
printf 'webview data\n' >"$SUPPORT/data.txt"
run bash "$INSTALLER" --app "$GOOD_APP" --go
assert_status 0 "app removal"
assert_absent "$GOOD_APP" "app removal kept the app"
assert_absent "$SUPPORT" "app removal kept app support"
assert_file "$INSTANCE/marula.env" "app removal touched the instance"

echo "installer: foreign app bundle is refused"
new_home
FOREIGN_APP="$CASE_DIR/Other.app"
write_app "$FOREIGN_APP" "com.example.other"
run bash "$INSTALLER" --app "$FOREIGN_APP" --go
assert_status 2 "foreign app"
assert_file "$FOREIGN_APP/Contents/Info.plist" "foreign app was removed"

echo "installer: fallback identifier parsing rejects an extended identifier"
new_home
FAKE_BIN="$CASE_DIR/fake-bin"
mkdir -p "$FAKE_BIN"
printf '#!/bin/sh\nexit 1\n' >"$FAKE_BIN/plutil"
chmod +x "$FAKE_BIN/plutil"
EXTENDED_APP="$CASE_DIR/Extended.app"
write_app "$EXTENDED_APP" "org.marula.installer2"
run env PATH="$FAKE_BIN:$PATH" bash "$INSTALLER" --app "$EXTENDED_APP" --go
assert_status 2 "extended app identifier"
assert_file "$EXTENDED_APP/Contents/Info.plist" "extended app identifier was removed"
GOOD_FALLBACK_APP="$CASE_DIR/Fallback.app"
write_app "$GOOD_FALLBACK_APP" "org.marula.installer"
run env PATH="$FAKE_BIN:$PATH" bash "$INSTALLER" --app "$GOOD_FALLBACK_APP" --go
assert_status 0 "fallback app identifier"
assert_absent "$GOOD_FALLBACK_APP" "fallback app identifier kept the app"

SPOOF_APP="$CASE_DIR/Spoof.app"
write_app_body "$SPOOF_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>com.example.other</string>
  <key>CFBundleDisplayName</key><string>org.marula.installer</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$INSTALLER" --app "$SPOOF_APP" --go
assert_status 2 "foreign identifier followed by matching string"
assert_contains "refuse $SPOOF_APP" "foreign identifier followed by matching string"
assert_file "$SPOOF_APP/Contents/Info.plist" "foreign identifier followed by matching string was removed"

TRAILING_APP="$CASE_DIR/Trailing.app"
write_app_body "$TRAILING_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>org.marula.installer</string>
  <key>CFBundleDisplayName</key><string>Something Else</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$INSTALLER" --app "$TRAILING_APP" --go
assert_status 0 "valid identifier followed by unrelated string"
assert_absent "$TRAILING_APP" "valid identifier followed by unrelated string was kept"

NESTED_SPOOF_APP="$CASE_DIR/NestedSpoof.app"
write_app_body "$NESTED_SPOOF_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Nested</key>
  <dict>
    <key>CFBundleIdentifier</key>
    <string>org.marula.installer</string>
  </dict>
  <key>CFBundleIdentifier</key>
  <string>com.example.other</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$INSTALLER" --app "$NESTED_SPOOF_APP" --go
assert_status 2 "nested identifier cannot spoof a foreign bundle"
assert_contains "refuse $NESTED_SPOOF_APP" "nested identifier cannot spoof a foreign bundle"
assert_file "$NESTED_SPOOF_APP/Contents/Info.plist" "nested identifier cannot spoof a foreign bundle was removed"

NESTED_ONLY_APP="$CASE_DIR/NestedOnly.app"
write_app_body "$NESTED_ONLY_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Nested</key>
  <dict>
    <key>CFBundleIdentifier</key>
    <string>org.marula.installer</string>
  </dict>
  <key>CFBundleDisplayName</key>
  <string>Marula Installer</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$INSTALLER" --app "$NESTED_ONLY_APP" --go
assert_status 2 "nested identifier is not a top-level identifier"
assert_file "$NESTED_ONLY_APP/Contents/Info.plist" "nested identifier is not a top-level identifier was removed"

NESTED_BEFORE_GOOD_APP="$CASE_DIR/NestedBeforeGood.app"
write_app_body "$NESTED_BEFORE_GOOD_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Nested</key>
  <dict>
    <key>CFBundleIdentifier</key>
    <string>com.example.other</string>
  </dict>
  <key>CFBundleIdentifier</key>
  <string>org.marula.installer</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$INSTALLER" --app "$NESTED_BEFORE_GOOD_APP" --go
assert_status 0 "nested foreign identifier does not hide a top-level identifier"
assert_absent "$NESTED_BEFORE_GOOD_APP" "nested foreign identifier does not hide a top-level identifier"

MALFORMED_APP="$CASE_DIR/Malformed.app"
write_app_body "$MALFORMED_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><true/>
  <key>CFBundleDisplayName</key><string>org.marula.installer</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$INSTALLER" --app "$MALFORMED_APP" --go
assert_status 2 "non-string identifier"
assert_file "$MALFORMED_APP/Contents/Info.plist" "non-string identifier was removed"

echo "installer: a foreign default app path is skipped without blocking removal"
new_home
write_fake_cli "$BIN"
DEFAULT_FOREIGN="$MARULA_INSTALLER_APP_DIRS/Marula Installer.app"
write_app "$DEFAULT_FOREIGN" "com.example.other"
run bash "$INSTALLER" --go
assert_status 0 "foreign default app"
assert_contains "skip $DEFAULT_FOREIGN" "foreign default app skip"
assert_file "$DEFAULT_FOREIGN/Contents/Info.plist" "foreign default app was removed"
assert_absent "$BIN" "foreign default app blocked binary removal"

echo "desktop: dry run names exactly what --purge would delete"
new_home
DESKTOP_APP="$CASE_DIR/Marula.app"
write_app "$DESKTOP_APP" "org.marula.desktop"
DESKTOP_DATA=$(desktop_data_dir)
mkdir -p "$DESKTOP_DATA/pgdata"
for entry in connection.json desktop-secret printers.json window-state.json; do
  printf '%s\n' "$entry" >"$DESKTOP_DATA/$entry"
done
run bash "$DESKTOP" --app "$DESKTOP_APP" --purge
assert_status 0 "desktop dry run"
assert_contains "rm -rf \"$DESKTOP_APP\"" "desktop dry run names the app"
assert_contains "rm -rf \"$DESKTOP_DATA\"" "desktop dry run names the data dir"
for entry in connection.json desktop-secret printers.json window-state.json pgdata; do
  assert_contains "  $entry" "desktop dry run names $entry"
done
assert_file "$DESKTOP_APP/Contents/Info.plist" "desktop dry run removed the app"
assert_file "$DESKTOP_DATA/connection.json" "desktop dry run removed the data"

echo "desktop: --purge --go removes the bundle and data"
run bash "$DESKTOP" --app "$DESKTOP_APP" --purge --go
assert_status 0 "desktop purge"
assert_absent "$DESKTOP_APP" "desktop purge kept the app"
assert_absent "$DESKTOP_DATA" "desktop purge kept the data"

echo "desktop: a bundle without the desktop identifier is not removed"
new_home
OTHER_APP="$CASE_DIR/Other.app"
write_app "$OTHER_APP" "com.example.other"
run bash "$DESKTOP" --app "$OTHER_APP" --go
assert_status 2 "desktop foreign app"
assert_contains "refuse $OTHER_APP" "desktop foreign app refusal"
assert_file "$OTHER_APP/Contents/Info.plist" "desktop foreign app was removed"

new_home
FAKE_BIN="$CASE_DIR/fake-bin"
mkdir -p "$FAKE_BIN"
printf '#!/bin/sh\nexit 1\n' >"$FAKE_BIN/plutil"
chmod +x "$FAKE_BIN/plutil"
EXTENDED_DESKTOP_APP="$CASE_DIR/Extended.app"
write_app "$EXTENDED_DESKTOP_APP" "org.marula.desktop2"
run env PATH="$FAKE_BIN:$PATH" bash "$DESKTOP" --app "$EXTENDED_DESKTOP_APP" --go
assert_status 2 "desktop extended app identifier"
assert_file "$EXTENDED_DESKTOP_APP/Contents/Info.plist" "desktop extended app identifier was removed"

DESKTOP_LAYOUT_APP="$CASE_DIR/Marula.app"
write_app_body "$DESKTOP_LAYOUT_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>org.marula.desktop</string>
  <key>CFBundleExecutable</key><string>marula-desktop</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$DESKTOP" --app "$DESKTOP_LAYOUT_APP" --go
assert_status 0 "desktop same-line identifier followed by executable"
assert_absent "$DESKTOP_LAYOUT_APP" "desktop same-line identifier was kept"

SPOOF_DESKTOP_APP="$CASE_DIR/Spoof.app"
write_app_body "$SPOOF_DESKTOP_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>com.example.other</string>
  <key>CFBundleDisplayName</key><string>org.marula.desktop</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$DESKTOP" --app "$SPOOF_DESKTOP_APP" --go
assert_status 2 "desktop foreign identifier followed by matching string"
assert_contains "refuse $SPOOF_DESKTOP_APP" "desktop foreign identifier followed by matching string"
assert_file "$SPOOF_DESKTOP_APP/Contents/Info.plist" "desktop foreign identifier followed by matching string was removed"

NESTED_DESKTOP_SPOOF_APP="$CASE_DIR/NestedSpoof.app"
write_app_body "$NESTED_DESKTOP_SPOOF_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Nested</key>
  <dict>
    <key>CFBundleIdentifier</key>
    <string>org.marula.desktop</string>
  </dict>
  <key>CFBundleIdentifier</key>
  <string>com.example.other</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$DESKTOP" --app "$NESTED_DESKTOP_SPOOF_APP" --go
assert_status 2 "desktop nested identifier cannot spoof a foreign bundle"
assert_contains "refuse $NESTED_DESKTOP_SPOOF_APP" "desktop nested identifier cannot spoof a foreign bundle"
assert_file "$NESTED_DESKTOP_SPOOF_APP/Contents/Info.plist" "desktop nested identifier cannot spoof a foreign bundle was removed"

NESTED_DESKTOP_ONLY_APP="$CASE_DIR/NestedOnly.app"
write_app_body "$NESTED_DESKTOP_ONLY_APP" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Nested</key>
  <dict>
    <key>CFBundleIdentifier</key>
    <string>org.marula.desktop</string>
  </dict>
  <key>CFBundleDisplayName</key>
  <string>Marula</string>
</dict>
</plist>
PLIST
run env PATH="$FAKE_BIN:$PATH" bash "$DESKTOP" --app "$NESTED_DESKTOP_ONLY_APP" --go
assert_status 2 "desktop nested identifier is not a top-level identifier"
assert_file "$NESTED_DESKTOP_ONLY_APP/Contents/Info.plist" "desktop nested identifier is not a top-level identifier was removed"

echo "desktop: a foreign default app path is skipped without blocking removal"
new_home
DESKTOP_DEFAULT_FOREIGN="$MARULA_DESKTOP_APP_DIRS/Marula.app"
write_app "$DESKTOP_DEFAULT_FOREIGN" "com.example.other"
DESKTOP_APP="$CASE_DIR/Marula.app"
write_app "$DESKTOP_APP" "org.marula.desktop"
run bash "$DESKTOP" --app "$DESKTOP_APP" --go
assert_status 0 "desktop foreign default app"
assert_contains "skip $DESKTOP_DEFAULT_FOREIGN" "desktop foreign default app skip"
assert_file "$DESKTOP_DEFAULT_FOREIGN/Contents/Info.plist" "desktop foreign default app was removed"
assert_absent "$DESKTOP_APP" "desktop foreign default app blocked removal"

echo "uninstall scripts: nothing to remove and bad arguments"
new_home
run bash "$INSTALLER"
assert_status 0 "nothing to remove"
assert_contains "Nothing to remove" "nothing to remove"

run bash "$INSTALLER" --unknown
assert_status 2 "unknown argument"

echo "all uninstall checks passed"
