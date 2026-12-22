#!/usr/bin/env bash
# Proves the shipped compose file serves the S3 API over TLS 1.3 with the
# hybrid X25519MLKEM768 group when `MARULA_S3_SSL=on`, that the terminator
# verifies against the internal CA, that the plaintext Garage backend is off
# the default network and unpublished, that the plaintext default still boots
# without a certificate authority, and that the switch fails before the
# terminator or Garage starts when the leaf is missing.
#
# The certificates are throwaway, made in a temporary directory this script
# owns, so this needs no `marula` binary, no Rust build, and cannot touch a
# developer's `deploy/tls`. The compose port mapping is removed: every probe
# reaches the project network from a container in it.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

PROJECT="marula-garage-tls-gate"
TLS_DIR="$(mktemp -d "${TMPDIR:-/tmp}/marula-garage-tls.XXXXXX")"
export MARULA_TLS_DIR="$TLS_DIR"
mkdir -p "$TLS_DIR/staging"
PORT_OVERRIDE="$(mktemp "${TMPDIR:-/tmp}/marula-garage-tls-ports.XXXXXX")"
OUT="$(mktemp "${TMPDIR:-/tmp}/marula-garage-tls-out.XXXXXX")"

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

assert_not_contains() {
  case "$1" in
    *"$2"*) fail "expected '$2' absent from:"$'\n'"$1" ;;
  esac
}

printf 'services:\n  garage:\n    ports: !override []\n  s3-tls:\n    ports: !override []\n' \
  > "$PORT_OVERRIDE"

compose() {
  docker compose \
    --project-name "$PROJECT" \
    --env-file deploy/dev.env \
    --profile stage2 \
    -f deploy/docker-compose.yml \
    -f "$PORT_OVERRIDE" \
    "$@"
}

config_json() {
  docker compose \
    --project-name "$PROJECT" \
    --env-file deploy/dev.env \
    --profile stage2 \
    -f deploy/docker-compose.yml \
    config --format json
}

cleanup() {
  compose down -v --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$TLS_DIR"
  rm -f "$PORT_OVERRIDE" "$OUT"
}
trap cleanup EXIT

stage_tls() {
  mkdir -p "$TLS_DIR/staging"
  rm -f "$TLS_DIR/staging/"*
  for f in ca.crt bundle.crt garage.crt garage.key; do
    if [ -f "$TLS_DIR/$f" ]; then
      cp "$TLS_DIR/$f" "$TLS_DIR/staging/$f"
    fi
  done
}

mint_ca() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$TLS_DIR/ca.key" -out "$TLS_DIR/ca.crt" \
    -days 2 -subj "/CN=marula-garage-gate-ca" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null
  cat "$TLS_DIR/ca.crt" > "$TLS_DIR/bundle.crt"
  stage_tls
}

# Signs a leaf: `mint <subject> <file base>`. The leaf covers `garage`,
# `marula-garage` and the host-published `localhost`, the names the shipped
# inventory names.
mint() {
  cn="$1"
  name="$2"
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$TLS_DIR/$name.key" -out "$TLS_DIR/.$name.csr" \
    -subj "/CN=$cn" >/dev/null
  printf 'subjectAltName=DNS:garage,DNS:marula-garage,DNS:localhost\n' > "$TLS_DIR/.$name.ext"
  openssl x509 -req -in "$TLS_DIR/.$name.csr" \
    -CA "$TLS_DIR/ca.crt" -CAkey "$TLS_DIR/ca.key" -CAcreateserial \
    -out "$TLS_DIR/$name.crt" -days 2 \
    -extfile "$TLS_DIR/.$name.ext" >/dev/null
  rm -f "$TLS_DIR/.$name.csr" "$TLS_DIR/.$name.ext"
  stage_tls
}

# Openssl comes from the pgvector image the stack already pulls. The Postgres
# service mounts the shared CA volume the application clients mount too.
openssl_tls() {
  hostname="${1:-garage}"
  shift || true
  compose run --rm --no-deps -T --entrypoint openssl postgres \
    s_client -connect garage:3900 -servername "$hostname" \
    -verify_hostname "$hostname" -CAfile /etc/marula/tls/ca.crt \
    -verify_return_error "$@" -brief </dev/null 2>&1 || true
}

served_fingerprint() {
  compose run --rm --no-deps -T --entrypoint openssl postgres \
    s_client -connect garage:3900 -servername garage \
    -CAfile /etc/marula/tls/ca.crt </dev/null 2>/dev/null |
    openssl x509 -noout -fingerprint -sha256 || true
}

# A client on the compose network. The Caddy image is already pinned and
# carries curl; using `docker run` keeps the probe off the terminator's own
# service alias. Mount the CA only once it exists: Docker creates a missing
# bind source as a directory, which would then block the certificate step.
network_probe() {
  local args=(--rm --network "${PROJECT}_default")
  if [ -f "$TLS_DIR/ca.crt" ]; then
    args+=(-v "$TLS_DIR/ca.crt:/tmp/ca.crt:ro")
  fi
  docker run "${args[@]}" --entrypoint curl caddy:2.11.9-alpine "$@"
}

unset MARULA_S3_SSL MARULA_S3_TLS_URL S3_ENDPOINT MARULA_S3_TLS_CA
unset MARULA_POSTGRES_SSL MARULA_REDIS_SSL MARULA_REQUIRE_TRANSPORT_TLS
unset OBJECT_STORE

echo "== 1. no leaf and no switch: the plaintext default still boots"
compose down -v --remove-orphans >/dev/null 2>&1 || true
compose up -d --wait garage
plain_code="$(network_probe -sS -o /dev/null -w '%{http_code}' http://garage:3900/)"
[ "$plain_code" != "000" ] || fail "the plaintext default must answer through the terminator"
echo "   plaintext HTTP to garage:3900 answers ($plain_code) through the terminator"
if openssl_tls garage >/dev/null 2>&1 && openssl_tls garage | grep -q 'Protocol version'; then
  fail "no TLS listener may exist with the switch unset"
fi
echo "   TLS on 3900 does not answer with the switch unset"
rendered="$(config_json | python3 -c 'import json, sys
services = json.load(sys.stdin)["services"]
for name in ("core-api", "worker"):
    env = services[name]["environment"]
    print(name, env["S3_ENDPOINT"], env["MARULA_S3_TLS_CA"])
print("garage", services["garage"].get("environment", {}).get("MARULA_S3_SSL", "n/a"))
print("garage_networks", sorted((services["garage"].get("networks") or {}).keys()))
print("garage_ports", [(str(p.get("published")), str(p.get("target"))) for p in (services["garage"].get("ports") or [])])
print("term_networks", sorted((services["s3-tls"].get("networks") or {}).keys()))
print("term_alias", sorted(((services["s3-tls"].get("networks") or {}).get("default") or {}).get("aliases") or []))
')"
assert_contains "$rendered" "core-api http://garage:3900 /etc/marula/tls/ca.crt"
assert_contains "$rendered" "worker http://garage:3900 /etc/marula/tls/ca.crt"
assert_contains "$rendered" "garage_networks ['garage-internal']"
assert_not_contains "$rendered" "('3900'"
assert_contains "$rendered" "term_networks ['default', 'garage-internal']"
assert_contains "$rendered" "term_alias ['garage', 'marula-garage']"
echo "   the rendered clients dial http://garage:3900; the backend is private-only"
compose down -v --remove-orphans >/dev/null 2>&1 || true

echo "== 2. a CA and a leaf: TLS 1.3 with the hybrid group"
mint_ca
mint garage garage
mode="$(python3 -c 'import os, sys; print(oct(os.stat(sys.argv[1]).st_mode & 0o777)[2:])' "$TLS_DIR/garage.key")"
[ "$mode" = "600" ] || fail "openssl must leave the host key 0600, got $mode"

export MARULA_S3_SSL=on
export MARULA_S3_TLS_URL="https://garage:3900"
compose up -d --wait garage
compose run --rm --no-deps -T postgres-tls >/dev/null 2>&1

handshake="$(openssl_tls)"
assert_contains "$handshake" "Protocol version: TLSv1.3"
assert_contains "$handshake" "Negotiated TLS1.3 group: X25519MLKEM768"
assert_contains "$handshake" "Verification: OK"
echo "   X25519MLKEM768 negotiated"

fallback="$(openssl_tls garage -groups X25519)"
assert_contains "$fallback" "Protocol version: TLSv1.3"
echo "   X25519 fallback still connects"

localhost_names="$(openssl_tls localhost)"
assert_contains "$localhost_names" "Verification: OK"
echo "   localhost also verifies for host-side restore"

wrong="$(openssl_tls wrong-name)"
assert_not_contains "$wrong" "Verification: OK"
echo "   a wrong server name is refused"

https_code="$(network_probe --cacert /tmp/ca.crt -sS -o /dev/null -w '%{http_code}' https://garage:3900/)"
[ "$https_code" != "000" ] || fail "HTTPS with the internal CA must answer the S3 API"
echo "   curl over HTTPS with the internal CA answers ($https_code)"
if network_probe --cacert /tmp/ca.crt -sS -o /dev/null https://marula-garage:3900/ 2>/dev/null; then
  echo "   marula-garage also verifies"
else
  fail "the leaf also names marula-garage"
fi
if network_probe -sS -o /dev/null http://garage-backend:3900/ >/dev/null 2>&1; then
  fail "the plaintext Garage backend must not be reachable from the default network"
fi
echo "   the backend is not reachable from the default network"
plain_refused="$(network_probe -sS -o /dev/null -w '%{http_code}' http://garage:3900/ || true)"
[ "$plain_refused" = "000" ] || [ "$plain_refused" = "400" ] ||
  fail "a plaintext client must be refused on the TLS port, got HTTP $plain_refused"
echo "   a plaintext client is refused on the TLS port"

rendered="$(config_json | python3 -c 'import json, sys
services = json.load(sys.stdin)["services"]
for name in ("core-api", "worker"):
    env = services[name]["environment"]
    print(name, env["S3_ENDPOINT"], env["MARULA_S3_TLS_CA"])
term = services["s3-tls"]
print("term_mounts", [v.get("source") for v in (term.get("volumes") or [])])
for name in ("core-api", "worker", "garage"):
    sources = [v.get("source") for v in (services[name].get("volumes") or [])]
    print(name + "_mounts", sources)
')"
assert_contains "$rendered" "core-api https://garage:3900 /etc/marula/tls/ca.crt"
assert_contains "$rendered" "worker https://garage:3900 /etc/marula/tls/ca.crt"
assert_contains "$rendered" "term_mounts ['garagetls']"
case "$rendered" in
  *"core-api_mounts"*garagetls*) fail "core-api mounts the terminator key volume"$'\n'"$rendered" ;;
esac
key_mode="$(docker run --rm -v "${PROJECT}_garagetls:/tls:ro" \
  --entrypoint stat caddy:2.11.9-alpine -L -c '%a' /tls/garage.key 2>/dev/null || true)"
[ "$key_mode" = "600" ] || fail "the served key must be mode 600, got ${key_mode:-nothing}"
echo "   the rendered clients dial https://garage:3900 and the key stays terminator-only"

echo "== 3. a rotated leaf reaches the running terminator"
[ -n "$(served_fingerprint | tr -d '[:space:]')" ] ||
  fail "could not read the served certificate before rotating"
mint garage-rotated garage
want="$(openssl x509 -in "$TLS_DIR/garage.crt" -noout -fingerprint -sha256 | tr -d '[:space:]')"
[ -n "$want" ] || fail "could not read the rotated certificate"
compose run --rm -T garage-tls >/dev/null 2>&1
compose restart s3-tls >/dev/null 2>&1
served=""
for _ in $(seq 1 50); do
  served="$(served_fingerprint | tr -d '[:space:]')"
  if [ "$served" = "$want" ]; then
    break
  fi
  sleep 0.2
done
[ "$served" = "$want" ] ||
  fail "the terminator serves ${served:-nothing}, not the rotated certificate $want"
echo "   the restart serves the new certificate"

compose down -v --remove-orphans >/dev/null 2>&1 || true
unset MARULA_S3_SSL MARULA_S3_TLS_URL
rm -f "$TLS_DIR/garage.crt" "$TLS_DIR/garage.key"
stage_tls

echo "== 4. the switch on with no leaf: the copy fails before the terminator"
export MARULA_S3_SSL=on
set +e
compose up -d --wait garage >"$OUT" 2>&1
status=$?
set -e
unset MARULA_S3_SSL
[ "$status" -ne 0 ] || fail "a stack with S3 TLS on and no leaf must not start"
logs="$(compose logs garage-tls 2>&1 || true)"
assert_contains "$logs" "holds no garage leaf"
assert_contains "$logs" "marula tls init"
echo "   the failure names the command that mints a leaf"

echo "garage TLS gate: ok"
