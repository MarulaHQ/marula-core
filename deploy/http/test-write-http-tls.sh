#!/usr/bin/env bash
# Exercises deploy/http/write-http-tls.sh without Docker: the same script the
# compose `http-tls` one-shot runs, pointed at temporary directories. It proves
# the switch off clears stale material, the switch on copies each seam leaf
# with a 0600 key and never touches ca.key, and a missing leaf fails before
# writing anything while naming the command that mints one.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
SCRIPT="$ROOT/deploy/http/write-http-tls.sh"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/marula-write-http-tls.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

file_mode() {
  python3 -c 'import os, sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o777)[2:])' "$1"
}

SRC="$WORK/src"
OUT="$WORK/out"
NAMES="core-api worker ollama otel-collector"

run_script() {
  if [ "$1" = "unset" ]; then
    HTTP_TLS_SRC_DIR="$SRC" HTTP_TLS_OUT_DIR="$OUT" HTTP_TLS_OWNER="" \
      env -u MARULA_HTTP_TLS sh "$SCRIPT"
  else
    HTTP_TLS_SRC_DIR="$SRC" HTTP_TLS_OUT_DIR="$OUT" HTTP_TLS_OWNER="" \
      MARULA_HTTP_TLS="$1" sh "$SCRIPT"
  fi
}

seed_complete() {
  rm -rf "$SRC" "$OUT"
  mkdir -p "$SRC" "$OUT"
  for name in $NAMES; do
    printf '%s-cert\n' "$name" > "$SRC/$name.crt"
    printf '%s-key\n' "$name" > "$SRC/$name.key"
  done
  # Not a leaf this script may copy or need.
  printf 'ca-key\n' > "$SRC/ca.key"
  printf 'ca-cert\n' > "$SRC/ca.crt"
}

echo "== switch off (and unset): stale material is removed"
for switch in off unset; do
  seed_complete
  for name in $NAMES; do
    mkdir -p "$OUT/$name"
    printf 'stale\n' > "$OUT/$name/$name.crt"
    printf 'stale\n' > "$OUT/$name/$name.key"
  done
  run_script "$switch"
  for name in $NAMES; do
    [ ! -e "$OUT/$name/$name.crt" ] || fail "$switch must remove $OUT/$name/$name.crt"
    [ ! -e "$OUT/$name/$name.key" ] || fail "$switch must remove $OUT/$name/$name.key"
  done
done

echo "== switch on: copies each leaf with a 0600 key and never ca.key"
seed_complete
run_script on
for name in $NAMES; do
  [ "$(cat "$OUT/$name/$name.crt")" = "$name-cert" ] || fail "wrong cert for $name"
  [ "$(cat "$OUT/$name/$name.key")" = "$name-key" ] || fail "wrong key for $name"
  [ "$(file_mode "$OUT/$name/$name.crt")" = "644" ] || fail "$name cert mode must be 644"
  [ "$(file_mode "$OUT/$name/$name.key")" = "600" ] || fail "$name key mode must be 600"
done
[ ! -e "$OUT/ca.key" ] || fail "the CA private key must not be copied"
[ ! -e "$OUT/ca.crt" ] || fail "the CA certificate is not a seam leaf"

echo "== switch on with a missing leaf: fails legibly and writes nothing"
for missing in core-api.crt worker.key ollama.crt otel-collector.key; do
  seed_complete
  rm -f "$SRC/$missing"
  rm -rf "${OUT:?}"
  mkdir -p "$OUT"
  if out="$(run_script on 2>&1)"; then
    fail "MARULA_HTTP_TLS=on with $missing missing must fail"
  fi
  case "$out" in
    *"$SRC holds no "*) ;;
    *) fail "the error must name the source directory: $out" ;;
  esac
  case "$out" in
    *"marula tls init"*) ;;
    *) fail "the error must name the command that mints a leaf: $out" ;;
  esac
  for name in $NAMES; do
    [ ! -e "$OUT/$name/$name.crt" ] || fail "nothing is written when a leaf is missing"
    [ ! -e "$OUT/$name/$name.key" ] || fail "nothing is written when a leaf is missing"
  done
done

echo "http-tls renderer: ok"
