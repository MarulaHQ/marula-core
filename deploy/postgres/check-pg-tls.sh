#!/usr/bin/env bash
# Proves the shipped compose file serves Postgres over TLS and that the
# plaintext default still boots without a certificate authority.
#
# Four checks, each from a clean volume:
#
#   1. no leaf, no switch      -> the server starts and `show ssl` is off.
#   2. a leaf, switch on       -> TLS 1.3, X25519MLKEM768 negotiated, X25519
#                                 still connects, and pg_stat_ssl agrees.
#   3. a rotated leaf          -> `up -d postgres` re-copies the pair and a
#                                 reload makes the server serve the new one.
#   4. switch on, no leaf      -> the copy step fails before the server starts
#                                 and names the command that mints a leaf.
#
# Check 1 is the promise `scripts/e2e-stack.sh`, `scripts/gate-db.sh` and a
# checkout depend on: no CA, no change. The certificates are throwaway, made in
# a temporary directory this script owns, so this needs no `marula` binary, no
# Rust build, and cannot touch a developer's `deploy/tls`.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

PROJECT="marula-pg-tls-gate"
TLS_DIR="$(mktemp -d "${TMPDIR:-/tmp}/marula-pg-tls.XXXXXX")"
export MARULA_TLS_DIR="$TLS_DIR"
PORT_OVERRIDE="$(mktemp "${TMPDIR:-/tmp}/marula-pg-tls-ports.XXXXXX")"
OUT="$(mktemp "${TMPDIR:-/tmp}/marula-pg-tls-out.XXXXXX")"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

assert_contains() {
  case "$1" in
    *"$2"*) ;;
    *) fail "expected '$2' in:"$'\n'"$1" ;;
  esac
}

free_port() {
  python3 - "$1" <<'PY'
import socket, sys
lo = int(sys.argv[1])
for p in range(lo, lo + 2000):
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.bind(("127.0.0.1", p)); s.close()
        print(p); sys.exit(0)
    except OSError:
        continue
sys.exit(1)
PY
}

PORT="$(free_port 35432)"
printf 'services:\n  postgres:\n    ports: !override\n      - "127.0.0.1:%s:5432"\n' "$PORT" > "$PORT_OVERRIDE"

compose() {
  docker compose \
    --project-name "$PROJECT" \
    --env-file deploy/dev.env \
    -f deploy/docker-compose.yml \
    -f "$PORT_OVERRIDE" \
    "$@"
}

cleanup() {
  compose down -v --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$TLS_DIR"
  rm -f "$PORT_OVERRIDE" "$OUT"
}
trap cleanup EXIT

show_ssl() {
  compose exec -T postgres psql -U marula -d marula -tAc 'show ssl' | tr -d '[:space:]'
}

brief() {
  # The host OpenSSL on the runner is older than the image's; `-starttls
  # postgres` is newer than some of them. The image carries 3.5, so the
  # handshake is driven from inside it against its own listener.
  compose exec -T postgres openssl s_client -starttls postgres \
    -connect 127.0.0.1:5432 "$@" -brief </dev/null 2>&1 || true
}

served_fingerprint() {
  compose exec -T postgres openssl s_client -starttls postgres \
    -connect 127.0.0.1:5432 </dev/null 2>/dev/null |
    openssl x509 -noout -fingerprint -sha256 || true
}

mint() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$TLS_DIR/postgres.key" -out "$TLS_DIR/postgres.crt" \
    -days 1 -subj "/CN=$1" \
    -addext "subjectAltName=DNS:postgres,DNS:localhost" >/dev/null 2>&1
}

PG_PASSWORD="$(sed -n 's/^POSTGRES_PASSWORD=//p' deploy/dev.env | head -1)"
[ -n "$PG_PASSWORD" ] || fail "deploy/dev.env carries no POSTGRES_PASSWORD"

# A caller who exported the switch would turn check 1 into the missing-leaf
# failure. The plaintext default is what this check proves, so clear it.
unset MARULA_POSTGRES_SSL

echo "== 1. no leaf and no switch: the plaintext default still boots"
compose down -v --remove-orphans >/dev/null 2>&1 || true
compose up -d --wait postgres
[ "$(show_ssl)" = "off" ] || fail "a stack with no CA must report ssl=off, got '$(show_ssl)'"
echo "   ssl=off"
compose down -v --remove-orphans >/dev/null 2>&1 || true

echo "== 2. a leaf and the switch: TLS 1.3 with the hybrid group"
mint postgres
mode="$(python3 -c 'import os, sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o777)[2:])' "$TLS_DIR/postgres.key")"
[ "$mode" = "600" ] || fail "openssl must leave the host key 0600, got $mode"

# The switch stays exported through the rotation: an installed stack keeps it
# in marula.env, and the second `up` would recreate the server with `ssl=off`
# if this check dropped it here.
export MARULA_POSTGRES_SSL=on
compose up -d --wait postgres
[ "$(show_ssl)" = "on" ] || fail "the server must report ssl=on, got '$(show_ssl)'"

handshake="$(brief)"
assert_contains "$handshake" "Protocol version: TLSv1.3"
assert_contains "$handshake" "Negotiated TLS1.3 group: X25519MLKEM768"
echo "   X25519MLKEM768 negotiated"

fallback="$(brief -groups X25519)"
assert_contains "$fallback" "Protocol version: TLSv1.3"
echo "   X25519 fallback still connects"

stats="$(compose exec -T -e PGPASSWORD="$PG_PASSWORD" -e PGSSLMODE=require \
  postgres psql -h 127.0.0.1 -U marula -d marula \
  -tAc "select ssl || ' ' || version from pg_stat_ssl where pid=pg_backend_pid()" \
  | tr -d '[:space:]')"
assert_contains "$stats" "trueTLSv1.3"
echo "   pg_stat_ssl reports the encrypted connection"

echo "== 3. a rotated leaf reaches the running server"
[ -n "$(served_fingerprint | tr -d '[:space:]')" ] ||
  fail "could not read the served certificate before rotating"
mint postgres-rotated
want="$(openssl x509 -in "$TLS_DIR/postgres.crt" -noout -fingerprint -sha256 | tr -d '[:space:]')"
[ -n "$want" ] || fail "could not read the rotated certificate"
compose up -d postgres
compose exec -T postgres psql -U marula -d marula -tAc 'select pg_reload_conf()' >/dev/null
# pg_reload_conf reports the signal, not that the reload finished, so poll
# the served certificate rather than race the next handshake.
served=""
for _ in $(seq 1 50); do
  served="$(served_fingerprint | tr -d '[:space:]')"
  if [ "$served" = "$want" ]; then
    break
  fi
  sleep 0.2
done
[ "$served" = "$want" ] ||
  fail "the server serves ${served:-nothing}, not the rotated certificate $want"
echo "   the reload serves the new certificate"

compose down -v --remove-orphans >/dev/null 2>&1 || true
unset MARULA_POSTGRES_SSL
rm -f "$TLS_DIR/postgres.crt" "$TLS_DIR/postgres.key"

echo "== 4. the switch on with no leaf: the copy fails before the server"
export MARULA_POSTGRES_SSL=on
set +e
compose up -d --wait postgres >"$OUT" 2>&1
status=$?
set -e
unset MARULA_POSTGRES_SSL
[ "$status" -ne 0 ] || fail "a stack with ssl=on and no leaf must not start"
logs="$(compose logs postgres-tls 2>&1 || true)"
assert_contains "$logs" "holds no postgres leaf"
assert_contains "$logs" "marula tls init"
echo "   the failure names the command that mints a leaf"

echo "postgres TLS gate: ok"
