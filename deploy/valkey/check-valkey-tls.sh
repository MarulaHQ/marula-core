#!/usr/bin/env bash
# Proves the shipped compose file serves Valkey over TLS 1.3 with the hybrid
# X25519MLKEM768 group when `MARULA_REDIS_SSL=on`, that a `rediss://` client
# verifies the leaf against the internal CA, that the plaintext listener is
# closed while the healthcheck still passes over TLS, that the plaintext
# default still boots without a certificate authority, and that the switch
# fails before the server starts when the leaf is missing.
#
# The certificates are throwaway, made in a temporary directory this script
# owns, so this needs no `marula` binary, no Rust build, and cannot touch a
# developer's `deploy/tls`. The compose port mapping is removed: every probe
# reaches the project network from a container in it.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

PROJECT="marula-valkey-tls-gate"
TLS_DIR="$(mktemp -d "${TMPDIR:-/tmp}/marula-valkey-tls.XXXXXX")"
export MARULA_TLS_DIR="$TLS_DIR"
mkdir -p "$TLS_DIR/staging"
PORT_OVERRIDE="$(mktemp "${TMPDIR:-/tmp}/marula-valkey-tls-ports.XXXXXX")"
OUT="$(mktemp "${TMPDIR:-/tmp}/marula-valkey-tls-out.XXXXXX")"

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

printf 'services:\n  redis:\n    ports: !override []\n' > "$PORT_OVERRIDE"

compose() {
  docker compose \
    --project-name "$PROJECT" \
    --env-file deploy/dev.env \
    -f deploy/docker-compose.yml \
    -f "$PORT_OVERRIDE" \
    "$@"
}

# The same file without the port override, for the rendered port and volume
# checks: `config` reads the file and binds nothing.
config_json() {
  docker compose \
    --project-name "$PROJECT" \
    --env-file deploy/dev.env \
    -f deploy/docker-compose.yml \
    config --format json
}

cleanup() {
  compose down -v --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$TLS_DIR"
  rm -f "$PORT_OVERRIDE" "$OUT"
}
trap cleanup EXIT

# The copy one-shots mount only the public staging directory, so it carries the
# CA certificate and the service leaves, never `ca.key`.
stage_tls() {
  mkdir -p "$TLS_DIR/staging"
  rm -f "$TLS_DIR/staging/"*
  for f in ca.crt redis.crt redis.key; do
    if [ -f "$TLS_DIR/$f" ]; then
      cp "$TLS_DIR/$f" "$TLS_DIR/staging/$f"
    fi
  done
}

mint_ca() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$TLS_DIR/ca.key" -out "$TLS_DIR/ca.crt" \
    -days 2 -subj "/CN=marula-valkey-gate-ca" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
  stage_tls
}

# Signs a leaf: `mint <subject> <file base>`. The leaf covers `redis` and
# `localhost` so both the service name and the host-side port verify.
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

redis_tls() {
  # valkey-cli runs inside the server container, which mounts the leaf, CA and
  # config the one-shot wrote. `--cacert` makes it verify the host name, not
  # only encrypt.
  compose exec -T redis valkey-cli --tls --cacert /etc/marula/tls/ca.crt \
    -h "$1" -p 6380 ping 2>&1
}

# Openssl 3.5 comes from the pgvector image the stack already pulls. It is not
# part of the valkey service, so a connection is made from a one-off container
# on the same project network with the temporary CA mounted. The host name is
# checked against the leaf, not only the chain.
openssl_tls() {
  hostname="${1:-redis}"
  shift || true
  compose run --rm --no-deps -T --entrypoint openssl \
    -v "$TLS_DIR/ca.crt:/tmp/ca.crt:ro" postgres \
    s_client -connect redis:6380 -servername redis -verify_hostname "$hostname" \
    -CAfile /tmp/ca.crt -verify_return_error "$@" -brief </dev/null 2>&1 || true
}

served_fingerprint() {
  compose run --rm --no-deps -T --entrypoint openssl \
    -v "$TLS_DIR/ca.crt:/tmp/ca.crt:ro" postgres \
    s_client -connect redis:6380 -servername redis -CAfile /tmp/ca.crt \
    </dev/null 2>/dev/null |
    openssl x509 -noout -fingerprint -sha256 || true
}

wait_healthy() {
  for _ in $(seq 1 50); do
    status="$(docker inspect --format '{{.State.Health.Status}}' "$(compose ps -q redis)" 2>/dev/null || true)"
    if [ "$status" = "healthy" ]; then
      return 0
    fi
    sleep 0.2
  done
  return 1
}

unset MARULA_REDIS_SSL MARULA_REDIS_TLS_URL MARULA_REDIS_PUBLISH_PORT
unset MARULA_POSTGRES_SSL MARULA_POSTGRES_TLS_PARAMS MARULA_REQUIRE_TRANSPORT_TLS
unset REDIS_URL MARULA_REDIS_TLS_CA

echo "== 1. no leaf and no switch: the plaintext default still boots"
compose down -v --remove-orphans >/dev/null 2>&1 || true
compose up -d --wait redis
[ "$(compose exec -T redis valkey-cli -p 6379 ping | tr -d '[:space:]')" = "PONG" ] ||
  fail "Valkey must answer a plaintext PING with the switch unset"
echo "   plaintext 6379 answers PING"
if redis_tls redis >/dev/null 2>&1; then
  fail "no TLS listener may exist with the switch unset"
fi
echo "   6380 does not answer TLS"
rendered="$(config_json | python3 -c 'import json, sys
services = json.load(sys.stdin)["services"]
print(services["core-api"]["environment"]["REDIS_URL"])
print(services["worker"]["environment"]["REDIS_URL"])
print(services["redis"]["environment"].get("MARULA_REDIS_SSL"))
')"
[ "$rendered" = $'redis://redis:6379/0\nredis://redis:6379/0\noff' ] ||
  fail "the unset switch must render the plaintext URL and off:"$'\n'"$rendered"
echo "   the rendered clients dial redis://redis:6379/0"
compose down -v --remove-orphans >/dev/null 2>&1 || true

echo "== 2. a CA and a leaf: TLS 1.3 with the hybrid group, TLS only"
mint_ca
mint redis redis
mode="$(python3 -c 'import os, sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o777)[2:])' "$TLS_DIR/redis.key")"
[ "$mode" = "600" ] || fail "openssl must leave the host key 0600, got $mode"

export MARULA_REDIS_SSL=on
export MARULA_REDIS_TLS_URL="rediss://redis:6380/0"
export MARULA_REDIS_PUBLISH_PORT=6380
compose up -d --wait redis

handshake="$(openssl_tls)"
assert_contains "$handshake" "Protocol version: TLSv1.3"
assert_contains "$handshake" "Negotiated TLS1.3 group: X25519MLKEM768"
echo "   X25519MLKEM768 negotiated"

fallback="$(openssl_tls redis -groups X25519)"
assert_contains "$fallback" "Protocol version: TLSv1.3"
echo "   X25519 fallback still connects"

local_leaf="$(openssl_tls localhost)"
assert_contains "$local_leaf" "Protocol version: TLSv1.3"
echo "   the leaf verifies as localhost for a host-side client"

tls_pong="$(redis_tls redis)"
assert_contains "$tls_pong" "PONG"
tls_local="$(redis_tls localhost)"
assert_contains "$tls_local" "PONG"
echo "   valkey-cli verifies the leaf as redis and as localhost"

# The pinned DHI valkey image carries /usr/bin/cat; read the config the
# one-shot wrote to prove the runtime file closes the plaintext listener.
runtime_conf="$(compose exec -T redis cat /etc/marula/tls/valkey-tls.conf)"
assert_contains "$runtime_conf" "port 0"
assert_contains "$runtime_conf" "tls-port 6380"
echo "   the runtime config closes plaintext with port 0"

if compose exec -T redis valkey-cli -p 6379 ping >/dev/null 2>&1; then
  fail "MARULA_REDIS_SSL=on must close the plaintext listener on 6379"
fi
echo "   plaintext 6379 is refused"

if compose exec -T redis valkey-cli -p 6380 ping >/dev/null 2>&1; then
  fail "a plaintext client must not be served on 6380"
fi
echo "   a plaintext client is refused on the TLS port"

if ! wait_healthy; then
  fail "the redis healthcheck did not pass over TLS with the switch on"
fi
echo "   the healthcheck passes over TLS"

rendered="$(config_json | python3 -c 'import json, sys
services = json.load(sys.stdin)["services"]
for name in ("core-api", "worker"):
    env = services[name]["environment"]
    print(name, env["REDIS_URL"], env["MARULA_REDIS_TLS_CA"])
ports = services["redis"]["ports"]
print("port", ports[0]["target"], ports[0]["published"])
print("redis_volumes", [v.get("source") for v in services["redis"].get("volumes") or []])
')"
assert_contains "$rendered" "core-api rediss://redis:6380/0 /etc/marula/tls/ca.crt"
assert_contains "$rendered" "worker rediss://redis:6380/0 /etc/marula/tls/ca.crt"
assert_contains "$rendered" "port 6380 16379"
assert_contains "$rendered" "redis_volumes ['redistls']"
echo "   the rendered clients dial rediss://redis:6380/0 and the host port targets 6380"

app_mounts="$(config_json | python3 -c "
import json, sys
services = json.load(sys.stdin)['services']
for name in ('core-api', 'worker'):
    for mount in services[name].get('volumes', []) or []:
        print(name + ':' + str(mount.get('source', '')))
")"
case "$app_mounts" in
  *redistls*) fail "an application mounts Valkey's private key volume:"$'\n'"$app_mounts" ;;
esac
assert_contains "$app_mounts" "core-api:postgres-tls"
assert_contains "$app_mounts" "worker:postgres-tls"
echo "   the applications mount the CA, not Valkey's key volume"

echo "== 3. a rotated leaf reaches the running server"
[ -n "$(served_fingerprint | tr -d '[:space:]')" ] ||
  fail "could not read the served certificate before rotating"
mint redis-rotated redis
want="$(openssl x509 -in "$TLS_DIR/redis.crt" -noout -fingerprint -sha256 | tr -d '[:space:]')"
[ -n "$want" ] || fail "could not read the rotated certificate"
compose run --rm -T valkey-tls >/dev/null 2>&1
compose restart redis >/dev/null 2>&1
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
if ! wait_healthy; then
  fail "the redis healthcheck did not pass after rotating the leaf"
fi
if compose exec -T redis valkey-cli -p 6379 ping >/dev/null 2>&1; then
  fail "a rotated TLS-only Valkey must keep plaintext 6379 closed"
fi
echo "   the restart serves the new certificate with plaintext still refused"

compose down -v --remove-orphans >/dev/null 2>&1 || true
unset MARULA_REDIS_SSL MARULA_REDIS_TLS_URL MARULA_REDIS_PUBLISH_PORT
rm -f "$TLS_DIR/redis.crt" "$TLS_DIR/redis.key"
stage_tls

echo "== 4. the switch on with no leaf: the copy fails before the server"
export MARULA_REDIS_SSL=on
set +e
compose up -d --wait redis >"$OUT" 2>&1
status=$?
set -e
unset MARULA_REDIS_SSL
[ "$status" -ne 0 ] || fail "a stack with Valkey TLS on and no leaf must not start"
logs="$(compose logs valkey-tls 2>&1 || true)"
assert_contains "$logs" "holds no redis leaf"
assert_contains "$logs" "marula tls init"
echo "   the failure names the command that mints a leaf"

echo "valkey TLS gate: ok"
