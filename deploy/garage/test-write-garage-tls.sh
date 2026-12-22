#!/usr/bin/env bash
# Exercises deploy/garage/write-garage-tls.sh without Docker or Caddy: the
# same script the compose `garage-tls` one-shot runs, pointed at temporary
# directories through its path overrides. It proves the switch off writes the
# plaintext proxy config and clears stale material, the switch on copies the
# leaf and writes the HTTPS config with a 0600 key, and a missing leaf fails
# before writing anything while naming the command that mints one.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SCRIPT="$ROOT/deploy/garage/write-garage-tls.sh"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/marula-write-garage-tls.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

file_mode() {
  python3 -c 'import os, sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o777)[2:])' "$1"
}

OWNER="$(id -u):$(id -g)"
SRC="$WORK/src"
DST="$WORK/dst"

run_script() {
  if [ "$1" = "unset" ]; then
    GARAGE_TLS_SRC_DIR="$SRC" GARAGE_TLS_DST_DIR="$DST" GARAGE_TLS_OWNER="$OWNER" \
      env -u MARULA_S3_SSL sh "$SCRIPT"
  else
    GARAGE_TLS_SRC_DIR="$SRC" GARAGE_TLS_DST_DIR="$DST" GARAGE_TLS_OWNER="$OWNER" \
      MARULA_S3_SSL="$1" sh "$SCRIPT"
  fi
}

expect_contents() {
  [ -f "$1" ] || fail "expected $1 to exist"
  [ "$(cat "$1")" = "$2" ] || fail "unexpected contents of $1: $(cat "$1")"
}

echo "== switch off (and unset): plaintext proxy config, stale material cleared"
for switch in off unset; do
  rm -rf "$SRC" "$DST"
  mkdir -p "$SRC" "$DST"
  printf 'src-crt\n' > "$SRC/garage.crt"
  printf 'src-key\n' > "$SRC/garage.key"
  printf 'stale-crt\n' > "$DST/garage.crt"
  printf 'stale-key\n' > "$DST/garage.key"
  printf 'stale-config\n' > "$DST/Caddyfile"
  run_script "$switch"
  for name in garage.crt garage.key; do
    [ ! -e "$DST/$name" ] || fail "$switch must remove $DST/$name"
  done
  [ -f "$DST/Caddyfile" ] || fail "$switch must write $DST/Caddyfile"
  [ "$(file_mode "$DST/Caddyfile")" = "644" ] ||
    fail "$switch config mode is $(file_mode "$DST/Caddyfile"), expected 644"
  case "$(cat "$DST/Caddyfile")" in
    *"http://:3900 {"*) ;;
    *) fail "$switch must render the plaintext listener: $(cat "$DST/Caddyfile")" ;;
  esac
  case "$(cat "$DST/Caddyfile")" in
    *"https://"*) fail "$switch must not render a TLS listener: $(cat "$DST/Caddyfile")" ;;
  esac
done

echo "== switch on with a leaf: copies material and writes the TLS config"
rm -rf "$SRC" "$DST"
mkdir -p "$SRC" "$DST"
printf 'garage-cert\n' > "$SRC/garage.crt"
printf 'garage-key\n' > "$SRC/garage.key"
run_script on
expect_contents "$DST/garage.crt" "garage-cert"
expect_contents "$DST/garage.key" "garage-key"
[ "$(file_mode "$DST/garage.crt")" = "644" ] || fail "garage.crt mode must be 644"
[ "$(file_mode "$DST/garage.key")" = "600" ] || fail "garage.key mode must be 600"
[ "$(file_mode "$DST/Caddyfile")" = "644" ] || fail "Caddyfile mode must be 644"
cat > "$WORK/expected.Caddyfile" <<'EOF'
{
	admin off
	auto_https off
	persist_config off
}

https://:3900 {
	tls /etc/marula/s3/garage.crt /etc/marula/s3/garage.key {
		protocols tls1.3
	}
	reverse_proxy http://garage-backend:3900 {
		# Keep the signed Host header (`garage:3900`): SigV4 signs it, and
		# the backend would reject the signature if Caddy replaced it with the
		# internal alias.
		header_up Host {hostport}
	}
}
EOF
cmp -s "$WORK/expected.Caddyfile" "$DST/Caddyfile" ||
  fail "unexpected Caddyfile contents: $(cat "$DST/Caddyfile")"

echo "== repeated switch on retains the previous published generation"
first_generation="$(basename "$(readlink "$DST/current")")"
printf 'garage-cert-2\n' > "$SRC/garage.crt"
run_script on
second_generation="$(basename "$(readlink "$DST/current")")"
[ "$first_generation" != "$second_generation" ] || fail "second run must publish a new generation"
[ -d "$DST/generations/$first_generation" ] || fail "the previous published generation is retained"
[ "$(cat "$DST/garage.crt")" = "garage-cert-2" ] || fail "the active leaf is the new one"
mkdir -p "$DST/generations/gen-incomplete"
printf 'garage-cert-3\n' > "$SRC/garage.crt"
run_script on
third_generation="$(basename "$(readlink "$DST/current")")"
[ "$third_generation" != "$second_generation" ] || fail "third run must publish a new generation"
[ -d "$DST/generations/$second_generation" ] ||
  fail "the retained predecessor is the previous published generation"
[ ! -e "$DST/generations/$first_generation" ] || fail "older complete generations are pruned"
[ ! -e "$DST/generations/gen-incomplete" ] ||
  fail "an incomplete newer attempt is not retained as the predecessor"

echo "== switch on then off: the Caddyfile symlink is replaced by the plaintext file"
rm -rf "$SRC" "$DST"
mkdir -p "$SRC" "$DST"
printf 'garage-cert\n' > "$SRC/garage.crt"
printf 'garage-key\n' > "$SRC/garage.key"
run_script on
[ -L "$DST/Caddyfile" ] || fail "switch on must publish the Caddyfile through current"
run_script off
[ -f "$DST/Caddyfile" ] || fail "switch off must write the plaintext Caddyfile"
[ ! -L "$DST/Caddyfile" ] || fail "switch off must replace the Caddyfile symlink"
case "$(cat "$DST/Caddyfile")" in
  *"http://:3900 {"*) ;;
  *) fail "switch off after on must render the plaintext listener: $(cat "$DST/Caddyfile")" ;;
esac

echo "== switch on with a missing leaf: fails legibly and writes nothing"
for missing in garage.crt garage.key; do
  rm -rf "$SRC" "$DST"
  mkdir -p "$SRC" "$DST"
  for name in garage.crt garage.key; do
    [ "$name" = "$missing" ] || printf '%s\n' "$name" > "$SRC/$name"
  done
  if out="$(run_script on 2>&1)"; then
    fail "MARULA_S3_SSL=on with $missing missing must fail"
  fi
  case "$out" in
    *"$SRC holds no garage leaf"*) ;;
    *) fail "the error must name the source directory: $out" ;;
  esac
  case "$out" in
    *"marula tls init"*) ;;
    *) fail "the error must name the command that mints a leaf: $out" ;;
  esac
  for name in garage.crt garage.key Caddyfile; do
    [ ! -e "$DST/$name" ] || fail "a failed run must not write $DST/$name"
  done
done

echo "garage-tls script: ok"
