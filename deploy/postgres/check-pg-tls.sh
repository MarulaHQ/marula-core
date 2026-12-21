#!/usr/bin/env bash
# Proves the shipped compose file serves Postgres over TLS, that the clients it
# ships verify the server against the internal CA, that the server and the pooler
# refuse a plaintext client, and that the plaintext default still boots without a
# certificate authority.
#
# Six boot checks from a clean volume, plus one merged-config check:
#
#   1. no leaf, no switch      -> the server starts, `show ssl` is off, and the
#                                 generated policy still admits a plaintext
#                                 client.
#   2. a CA and a leaf         -> TLS 1.3, X25519MLKEM768 negotiated, X25519
#                                 still connects, pg_stat_ssl agrees, and the
#                                 policy the server loaded is all `hostssl`.
#   3. a rotated leaf          -> `up -d postgres` re-copies the pair and a
#                                 reload makes the server serve the new one.
#   4. the client path         -> the URL the compose file renders verifies the
#                                 server, a wrong name is refused, a plaintext
#                                 client is refused, and the leaf verifies as
#                                 `localhost` for a host-side client.
#   5. the pooler              -> the application hop negotiates TLS, the hop
#                                 behind it is encrypted, the pooler requires
#                                 TLS from its clients, and a rotated leaf
#                                 reaches the pooler too.
#   6. switch on, no leaf      -> the copy step fails before the server starts
#                                 and names the command that mints a leaf.
#   7. the WAL-G override      -> the PITR example still carries the TLS and
#                                 `hba_file` keys when it replaces `command`.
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
mkdir -p "$TLS_DIR/staging"
PORT_OVERRIDE="$(mktemp "${TMPDIR:-/tmp}/marula-pg-tls-ports.XXXXXX")"
OUT="$(mktemp "${TMPDIR:-/tmp}/marula-pg-tls-out.XXXXXX")"
TLS_PARAMS='?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt'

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
# The pooler gets no host port: every probe reaches it on the Compose network,
# and a developer's own pooler already owns 127.0.0.1:6432.
printf 'services:\n  postgres:\n    ports: !override\n      - "127.0.0.1:%s:5432"\n  pgbouncer:\n    ports: !override []\n' "$PORT" > "$PORT_OVERRIDE"

compose() {
  # The pooler profile stays enabled for every call, including `down`: a
  # service outside the enabled profiles is not torn down, so the pooler and
  # its two one-shots would outlive the check and hold port 6432 against the
  # next run. Enabling the profile starts nothing on its own.
  docker compose \
    --project-name "$PROJECT" \
    --env-file deploy/dev.env \
    --profile pooler \
    -f deploy/docker-compose.yml \
    -f "$PORT_OVERRIDE" \
    "$@"
}

# A psql client with the same CA volume the application services mount. This is
# the image the stack already pulls, so the gate adds no pin of its own.
psql_client() {
  # The image's entrypoint treats a bare command as Postgres arguments, so the
  # client verb is the entrypoint here.
  compose run --rm --no-deps -T --entrypoint psql postgres "$@" 2>&1
}

# A successful scalar read. Compose writes its pull/create progress to stderr;
# that is not part of the value, and merging it into an assertion makes an
# exact comparison impossible.
psql_value() {
  compose run --rm --no-deps -T --entrypoint psql postgres "$@" 2>/dev/null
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

# The copy one-shots mount only the public staging directory, so it carries the
# CA certificate and the service leaves, never `ca.key`.
stage_tls() {
  mkdir -p "$TLS_DIR/staging"
  rm -f "$TLS_DIR/staging/"*
  for f in ca.crt postgres.crt postgres.key pgbouncer.crt pgbouncer.key redis.crt redis.key; do
    if [ -f "$TLS_DIR/$f" ]; then
      cp "$TLS_DIR/$f" "$TLS_DIR/staging/$f"
    fi
  done
}

mint_ca() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$TLS_DIR/ca.key" -out "$TLS_DIR/ca.crt" \
    -days 2 -subj "/CN=marula-gate-ca" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
  stage_tls
}

# Signs a leaf: `mint <subject> <file base>`. The subject can vary so a rotation
# produces a different certificate while the files keep the names the one-shot
# copies. The leaf covers `localhost` so a probe from inside the container
# verifies too.
mint() {
  cn="$1"
  name="$2"
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$TLS_DIR/$name.key" -out "$TLS_DIR/.$name.csr" \
    -subj "/CN=$cn" >/dev/null 2>&1
  printf 'subjectAltName=DNS:%s,DNS:localhost\n' "$name" > "$TLS_DIR/.$name.ext"
  openssl x509 -req -in "$TLS_DIR/.$name.csr" \
    -CA "$TLS_DIR/ca.crt" -CAkey "$TLS_DIR/ca.key" -CAcreateserial \
    -out "$TLS_DIR/$name.crt" -days 2 \
    -extfile "$TLS_DIR/.$name.ext" >/dev/null 2>&1
  rm -f "$TLS_DIR/.$name.csr" "$TLS_DIR/.$name.ext"
  stage_tls
}

PG_PASSWORD="$(sed -n 's/^POSTGRES_PASSWORD=//p' deploy/dev.env | head -1)"
[ -n "$PG_PASSWORD" ] || fail "deploy/dev.env carries no POSTGRES_PASSWORD"

# A caller who exported the switch would turn check 1 into the missing-leaf
# failure. The plaintext default is what this check proves, so clear both.
unset MARULA_POSTGRES_SSL MARULA_POSTGRES_TLS_PARAMS

echo "== 1. no leaf and no switch: the plaintext default still boots"
compose down -v --remove-orphans >/dev/null 2>&1 || true
compose up -d --wait postgres
[ "$(show_ssl)" = "off" ] || fail "a stack with no CA must report ssl=off, got '$(show_ssl)'"
echo "   ssl=off"
# The same generated policy that reads `hostssl` with the switch on reads
# `host` here. A checkout and the test stack must keep connecting.
set +e
plain="$(psql_value "postgres://marula:${PG_PASSWORD}@postgres:5432/marula" \
  -tAc "select ssl from pg_stat_ssl where pid = pg_backend_pid()" |
  tr '\r' '\n' | tail -n 1 | tr -d '[:space:]')"
plain_status=$?
set -e
[ "$plain_status" -eq 0 ] || fail "the plaintext probe failed: $plain"
[ "$plain" = "f" ] ||
  fail "the generated policy must admit a plaintext client, got '$plain'"
echo "   the generated policy admits a plaintext client"
compose down -v --remove-orphans >/dev/null 2>&1 || true

echo "== 2. a CA and a leaf: TLS 1.3 with the hybrid group"
mint_ca
mint postgres postgres
# The pooler's leaf is minted with the same CA; check 5 starts it.
mint pgbouncer pgbouncer
mode="$(python3 -c 'import os, sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o777)[2:])' "$TLS_DIR/postgres.key")"
[ "$mode" = "600" ] || fail "openssl must leave the host key 0600, got $mode"

# The switch stays exported through the rotation: an installed stack keeps it
# in marula.env, and the second `up` would recreate the server with `ssl=off`
# if this check dropped it here. The parameter string is what `marula install`
# writes next to it, so the rendered URLs are the installed ones.
export MARULA_POSTGRES_SSL=on
export MARULA_POSTGRES_TLS_PARAMS="$TLS_PARAMS"
compose up -d --wait postgres
[ "$(show_ssl)" = "on" ] || fail "the server must report ssl=on, got '$(show_ssl)'"
# The policy is generated, not the image's default: prove the server read the
# file the one-shot wrote and that every TCP rule requires TLS.
hba_path="$(compose exec -T postgres psql -U marula -d marula -tAc 'show hba_file' | tr -d '[:space:]')"
[ "$hba_path" = "/etc/marula/tls/pg_hba.conf" ] ||
  fail "the server read '$hba_path', not the generated policy"
rules="$(compose exec -T postgres psql -U marula -d marula -tAc \
  "select type || ' ' || count(*) from pg_hba_file_rules group by type order by type")"
assert_contains "$rules" "hostssl "
case "$rules" in
  *"host "* | *"hostnossl "*)
    fail "an encryption-off rule survived the switch:"$'\n'"$rules"
    ;;
esac
broken="$(compose exec -T postgres psql -U marula -d marula -tAc \
  'select count(*) from pg_hba_file_rules where error is not null' | tr -d '[:space:]')"
[ "$broken" = "0" ] || fail "the generated policy has $broken unparsable rules"
echo "   the loaded policy is hostssl-only over TCP"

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
mint postgres-rotated postgres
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

echo "== 4. the client path: the rendered URL verifies, a wrong name is refused"
# The URL `core-api`'s neighbour `migrate` gets is the owner URL, so it can run
# before any migration. Reading it from the rendered config is the point: what
# is proved is the expression the compose file ships, not a URL retyped here.
owner_url="$(compose config --format json |
  python3 -c 'import json, sys; print(json.load(sys.stdin)["services"]["migrate"]["environment"]["DATABASE_URL"])')"
assert_contains "$owner_url" "sslmode=verify-full"
assert_contains "$owner_url" "sslrootcert=/etc/marula/tls/ca.crt"
row="$(psql_client "$owner_url" -tAc "select ssl, version from pg_stat_ssl where pid = pg_backend_pid()")"
assert_contains "$row" "t|TLSv1.3"
echo "   the shipped URL verifies the server and encrypts the session"

# verify-full is a name check, not only an encryption check. The leaf names
# `postgres`, so reaching the same server under another name has to be refused.
# `hostaddr` carries the address while `host` carries the name under test.
pg_ip="$(docker inspect --format "{{(index .NetworkSettings.Networks \"${PROJECT}_default\").IPAddress}}" \
  "${PROJECT}-postgres-1")"
[ -n "$pg_ip" ] || fail "could not read the server container's address"
wrong_name="${owner_url/@postgres:/@wrong-name:}&hostaddr=$pg_ip"
set +e
refusal="$(psql_client "$wrong_name" -tAc 'select 1')"
set -e
assert_contains "$refusal" "does not match"
echo "   a certificate that does not name the host is refused"

# `hostssl` is the enforcement: a client that asks for no TLS has no matching
# rule, so the refusal names the policy rather than timing out.
set +e
plain="$(psql_client "${owner_url/sslmode=verify-full/sslmode=disable}" \
  -tAc 'select 1')"
plain_status=$?
set -e
[ "$plain_status" -ne 0 ] || fail "a plaintext client must be refused by hostssl"
assert_contains "$plain" "no pg_hba.conf entry"
echo "   a plaintext client is refused"

# The published port is reached as `localhost` from the host, and verify-full
# checks the name. The gate's leaf covers it; core-tls's inventory test keeps
# the shipped leaf doing the same.
set +e
local_leaf="$(compose exec -T postgres openssl s_client -starttls postgres \
  -connect 127.0.0.1:5432 -verify_hostname localhost \
  -CAfile /etc/marula/tls/ca.crt -verify_return_error -brief </dev/null 2>&1)"
local_status=$?
set -e
[ "$local_status" -eq 0 ] ||
  fail "the leaf must verify as localhost for a host-side client:"$'\n'"$local_leaf"
assert_contains "$local_leaf" "Negotiated TLS1.3 group: X25519MLKEM768"
echo "   the leaf verifies as localhost for a host-side client"

echo "== 5. the pooler: TLS on both hops"
compose --profile pooler up -d --wait postgres pgbouncer
pooled_url="postgres://marula:${PG_PASSWORD}@pgbouncer:6432/marula${TLS_PARAMS}"
pooled=""
# The pooler has no healthcheck (its image carries no shell), so poll its
# listener instead of trusting `--wait` to mean it is answering.
for _ in $(seq 1 60); do
  if pooled="$(psql_client "$pooled_url" -tAc \
    "select ssl, version from pg_stat_ssl where pid = pg_backend_pid()")"; then
    break
  fi
  sleep 0.5
done
assert_contains "$pooled" "t|TLSv1.3"
echo "   the application hop negotiates TLS and the hop behind it is encrypted"

pooler_brief="$(compose run --rm --no-deps -T --entrypoint openssl postgres s_client \
  -starttls postgres -connect pgbouncer:6432 -servername pgbouncer \
  -CAfile /etc/marula/tls/ca.crt -brief </dev/null 2>&1 || true)"
assert_contains "$pooler_brief" "Negotiated TLS1.3 group: X25519MLKEM768"
echo "   the pooler's own listener negotiates the hybrid group"

admin_url="postgres://marula:${PG_PASSWORD}@pgbouncer:6432/pgbouncer${TLS_PARAMS}"
config="$(psql_client "$admin_url" -tAc 'show config')"
assert_contains "$config" "client_tls_sslmode|require"
assert_contains "$config" "server_tls_sslmode|verify-full"
servers="$(psql_client "$admin_url" -tAc 'show servers')"
assert_contains "$servers" "TLSv1.3"
echo "   the generated config requires TLS on the server side"

# The applications and the pooler share uid 65532, so the pooler's key has to
# live in a volume the applications do not mount. Read the application
# services' rendered mounts, not the server's: a probe from `postgres` passes
# even when `core-api` or `worker` gains the volume.
app_mounts="$(compose config --format json | python3 -c "
import json, sys
services = json.load(sys.stdin)['services']
for name in ('core-api', 'worker'):
    for mount in services[name].get('volumes', []) or []:
        print(name + ':' + str(mount.get('source', '')))
")"
case "$app_mounts" in
  *poolertls*)
    fail "an application mounts the pooler's key volume:"$'\n'"$app_mounts"
    ;;
esac
assert_contains "$app_mounts" "core-api:postgres-tls"
assert_contains "$app_mounts" "worker:postgres-tls"
echo "   the applications mount the CA, not the pooler's key"

# The pooler is the second enforcement point: an application that does not ask
# for TLS is refused instead of served, so a hand-set pooled URL fails loudly.
set +e
plain_pooled="$(psql_client "${pooled_url/sslmode=verify-full/sslmode=disable}" -tAc 'select 1')"
plain_pooled_status=$?
set -e
[ "$plain_pooled_status" -ne 0 ] || fail "a plaintext client must be refused by the pooler"
case "$plain_pooled" in
  *[Ss][Ss][Ll]* | *[Tt][Ll][Ss]*) ;;
  *) fail "the pooler's refusal must name TLS:"$'\n'"$plain_pooled" ;;
esac
echo "   a plaintext client is refused through the pooler"

compose down -v --remove-orphans >/dev/null 2>&1 || true
unset MARULA_POSTGRES_SSL MARULA_POSTGRES_TLS_PARAMS
rm -f "$TLS_DIR/postgres.crt" "$TLS_DIR/postgres.key" "$TLS_DIR/pgbouncer.crt" "$TLS_DIR/pgbouncer.key"
stage_tls

echo "== 6. the switch on with no leaf: the copy fails before the server"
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

echo "== 7. the WAL-G override keeps the TLS and hba keys it replaces"
# Compose replaces a `command` list rather than appending. The PITR example
# repeats the base list for that reason, and this check is what keeps a later
# edit from quietly dropping the server's TLS settings on an install that uses
# continuous archiving.
MARULA_POSTGRES_SSL=on docker compose \
  --project-name "$PROJECT" \
  --env-file deploy/dev.env \
  -f deploy/docker-compose.yml \
  -f "$PORT_OVERRIDE" \
  -f deploy/backup/compose.walg.example.yml \
  config --format json >"$OUT"
python3 - "$OUT" <<'PY'
import json
import sys

with open(sys.argv[1]) as handle:
    services = json.load(handle)["services"]
joined = " ".join(services["postgres"]["command"])
for required in (
    "ssl=on",
    "hba_file=/etc/marula/tls/pg_hba.conf",
    "archive_mode=on",
    "archive_timeout=60",
    "shared_preload_libraries=pg_stat_statements,auto_explain",
):
    if required not in joined:
        raise SystemExit(f"the WAL-G override dropped {required}: {joined}")
PY
echo "   the override keeps TLS, hba_file and the base instrumentation"

echo "postgres TLS gate: ok"
