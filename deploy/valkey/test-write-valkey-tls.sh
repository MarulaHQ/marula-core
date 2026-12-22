#!/usr/bin/env bash
# Exercises deploy/valkey/write-valkey-tls.sh without Docker or Valkey: the
# same script the compose `valkey-tls` one-shot runs, pointed at temporary
# directories through its path overrides. It proves the switch off writes an
# empty config and clears stale material, the switch on copies the leaf and
# writes the TLS-only config (`port 0` plus 6380) with a 0600 key, and a
# missing leaf fails before writing anything while naming the command that
# mints one.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SCRIPT="$ROOT/deploy/valkey/write-valkey-tls.sh"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/marula-write-valkey-tls.XXXXXX")"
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
    VALKEY_TLS_SRC_DIR="$SRC" VALKEY_TLS_DST_DIR="$DST" VALKEY_TLS_OWNER="$OWNER" \
      env -u MARULA_REDIS_SSL sh "$SCRIPT"
  else
    VALKEY_TLS_SRC_DIR="$SRC" VALKEY_TLS_DST_DIR="$DST" VALKEY_TLS_OWNER="$OWNER" \
      MARULA_REDIS_SSL="$1" sh "$SCRIPT"
  fi
}

expect_contents() {
  [ -f "$1" ] || fail "expected $1 to exist"
  [ "$(cat "$1")" = "$2" ] || fail "unexpected contents of $1: $(cat "$1")"
}

echo "== switch off (and unset): empty config, stale material cleared"
for switch in off unset; do
  rm -rf "$SRC" "$DST"
  mkdir -p "$SRC" "$DST"
  printf 'src-crt\n' > "$SRC/redis.crt"
  printf 'src-key\n' > "$SRC/redis.key"
  printf 'src-ca\n' > "$SRC/ca.crt"
  printf 'stale-crt\n' > "$DST/redis.crt"
  printf 'stale-key\n' > "$DST/redis.key"
  printf 'stale-ca\n' > "$DST/ca.crt"
  printf 'stale-config\n' > "$DST/valkey-tls.conf"
  run_script "$switch"
  for name in redis.crt redis.key ca.crt; do
    [ ! -e "$DST/$name" ] || fail "$switch must remove $DST/$name"
  done
  [ -f "$DST/valkey-tls.conf" ] || fail "$switch must write $DST/valkey-tls.conf"
  [ ! -s "$DST/valkey-tls.conf" ] || fail "$switch must write an empty config"
  [ "$(file_mode "$DST/valkey-tls.conf")" = "644" ] ||
    fail "$switch config mode is $(file_mode "$DST/valkey-tls.conf"), expected 644"
done

echo "== switch on with a leaf: copies material and writes the TLS-only config"
rm -rf "$SRC" "$DST"
mkdir -p "$SRC" "$DST"
printf 'redis-cert\n' > "$SRC/redis.crt"
printf 'redis-key\n' > "$SRC/redis.key"
printf 'ca-cert\n' > "$SRC/ca.crt"
run_script on
expect_contents "$DST/redis.crt" "redis-cert"
expect_contents "$DST/redis.key" "redis-key"
expect_contents "$DST/ca.crt" "ca-cert"
[ "$(file_mode "$DST/redis.crt")" = "644" ] || fail "redis.crt mode must be 644"
[ "$(file_mode "$DST/redis.key")" = "600" ] || fail "redis.key mode must be 600"
[ "$(file_mode "$DST/ca.crt")" = "644" ] || fail "ca.crt mode must be 644"
[ "$(file_mode "$DST/valkey-tls.conf")" = "644" ] || fail "config mode must be 644"
cat > "$WORK/expected.conf" <<'EOF'
port 0
tls-port 6380
tls-cert-file /etc/marula/tls/redis.crt
tls-key-file /etc/marula/tls/redis.key
tls-ca-cert-file /etc/marula/tls/ca.crt
tls-auth-clients no
tls-protocols "TLSv1.3"
EOF
cmp -s "$WORK/expected.conf" "$DST/valkey-tls.conf" ||
  fail "unexpected TLS config contents: $(cat "$DST/valkey-tls.conf")"

echo "== repeated switch on retains the previous published generation"
first_generation="$(basename "$(readlink "$DST/current")")"
printf 'redis-cert-2\n' > "$SRC/redis.crt"
run_script on
second_generation="$(basename "$(readlink "$DST/current")")"
[ "$first_generation" != "$second_generation" ] || fail "second run must publish a new generation"
[ -d "$DST/generations/$first_generation" ] || fail "the previous published generation is retained"
[ "$(cat "$DST/redis.crt")" = "redis-cert-2" ] || fail "the active leaf is the new one"
mkdir -p "$DST/generations/gen-incomplete"
printf 'redis-cert-3\n' > "$SRC/redis.crt"
run_script on
third_generation="$(basename "$(readlink "$DST/current")")"
[ "$third_generation" != "$second_generation" ] || fail "third run must publish a new generation"
[ -d "$DST/generations/$second_generation" ] ||
  fail "the retained predecessor is the previous published generation"
[ ! -e "$DST/generations/$first_generation" ] || fail "older complete generations are pruned"
[ ! -e "$DST/generations/gen-incomplete" ] ||
  fail "an incomplete newer attempt is not retained as the predecessor"

echo "== switch on with a missing leaf: fails legibly and writes nothing"
for missing in redis.crt redis.key ca.crt; do
  rm -rf "$SRC" "$DST"
  mkdir -p "$SRC" "$DST"
  for name in redis.crt redis.key ca.crt; do
    [ "$name" = "$missing" ] || printf '%s\n' "$name" > "$SRC/$name"
  done
  if out="$(run_script on 2>&1)"; then
    fail "MARULA_REDIS_SSL=on with $missing missing must fail"
  fi
  case "$out" in
    *"$SRC holds no redis leaf"*) ;;
    *) fail "the error must name the source directory: $out" ;;
  esac
  case "$out" in
    *"marula tls init"*) ;;
    *) fail "the error must name the command that mints a leaf: $out" ;;
  esac
  for name in redis.crt redis.key ca.crt valkey-tls.conf; do
    [ ! -e "$DST/$name" ] || fail "a failed run must not write $DST/$name"
  done
done

echo "valkey-tls script: ok"
