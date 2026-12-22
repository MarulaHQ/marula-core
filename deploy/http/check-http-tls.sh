#!/usr/bin/env bash
# Proves the shipped compose file serves the internal HTTP seams over TLS 1.3
# with the hybrid X25519MLKEM768 group, verifies the leaf against the internal
# CA with hostname checking, keeps the plaintext default bootable without a
# certificate authority, and fails a missing leaf before the proxy starts.
#
# Throwaway certificates are made in a temporary directory this script owns, so
# no `marula` binary and no Rust build is needed.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

PROJECT="marula-http-tls-gate"
TLS_DIR="$(mktemp -d "${TMPDIR:-/tmp}/marula-http-tls.XXXXXX")"
EMPTY_TLS="$(mktemp -d "${TMPDIR:-/tmp}/marula-http-tls-empty.XXXXXX")"
PORT_OVERRIDE="$(mktemp "${TMPDIR:-/tmp}/marula-http-tls-ports.XXXXXX")"
OUT="$(mktemp "${TMPDIR:-/tmp}/marula-http-tls-out.XXXXXX")"
mkdir -p "$TLS_DIR/staging"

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

cat > "$PORT_OVERRIDE" <<'EOF'
services:
  otel-collector:
    ports: !override []
EOF

compose() {
  docker compose \
    --project-name "$PROJECT" \
    --profile observability \
    --env-file deploy/dev.env \
    -f deploy/docker-compose.yml \
    -f "$PORT_OVERRIDE" \
    "$@"
}

config_json() {
  docker compose \
    --project-name "$PROJECT" \
    --profile observability \
    --env-file deploy/dev.env \
    -f deploy/docker-compose.yml \
    -f "$PORT_OVERRIDE" \
    config --format json
}

cleanup() {
  compose down -v --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$TLS_DIR" "$EMPTY_TLS"
  rm -f "$PORT_OVERRIDE" "$OUT"
}
trap cleanup EXIT

LEAVES="core-api worker ollama otel-collector"

stage_tls() {
  mkdir -p "$TLS_DIR/staging"
  rm -f "$TLS_DIR/staging/"*
  if [ -f "$TLS_DIR/ca.crt" ]; then
    cp "$TLS_DIR/ca.crt" "$TLS_DIR/staging/ca.crt"
  fi
  for name in $LEAVES; do
    if [ -f "$TLS_DIR/$name.crt" ]; then
      cp "$TLS_DIR/$name.crt" "$TLS_DIR/staging/$name.crt"
    fi
    if [ -f "$TLS_DIR/$name.key" ]; then
      cp "$TLS_DIR/$name.key" "$TLS_DIR/staging/$name.key"
    fi
  done
}

mint_ca() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$TLS_DIR/ca.key" -out "$TLS_DIR/ca.crt" \
    -days 2 -subj "/CN=marula-http-gate-ca" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" >/dev/null 2>&1
  stage_tls
}

mint() {
  name="$1"
  openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$TLS_DIR/$name.key" -out "$TLS_DIR/.$name.csr" \
    -subj "/CN=$name" >/dev/null 2>&1
  printf 'subjectAltName=DNS:%s,DNS:%s-tls\n' "$name" "$name" > "$TLS_DIR/.$name.ext"
  openssl x509 -req -in "$TLS_DIR/.$name.csr" \
    -CA "$TLS_DIR/ca.crt" -CAkey "$TLS_DIR/ca.key" -CAcreateserial \
    -out "$TLS_DIR/$name.crt" -days 2 \
    -extfile "$TLS_DIR/.$name.ext" >/dev/null 2>&1
  rm -f "$TLS_DIR/.$name.csr" "$TLS_DIR/.$name.ext"
  stage_tls
}

probe_otel() {
  compose run --rm --no-deps -T --entrypoint openssl \
    -v "$TLS_DIR/ca.crt:/tmp/ca.crt:ro" postgres \
    s_client -connect otel-collector-tls:8443 -servername otel-collector-tls \
    -CAfile /tmp/ca.crt -verify_hostname otel-collector-tls -verify_return_error \
    -brief "$@" </dev/null 2>&1 || true
}

served_fingerprint() {
  compose run --rm --no-deps -T --entrypoint openssl \
    -v "$TLS_DIR/ca.crt:/tmp/ca.crt:ro" postgres \
    s_client -connect otel-collector-tls:8443 -servername otel-collector-tls \
    -CAfile /tmp/ca.crt -verify_hostname otel-collector-tls \
    </dev/null 2>/dev/null |
    openssl x509 -noout -fingerprint -sha256 || true
}

unset MARULA_HTTP_TLS MARULA_HTTP_TLS_CA MARULA_TLS_DIR
unset MARULA_CORE_API_TLS_URL MARULA_WORKER_INTERNAL_TLS_URL
unset MARULA_OLLAMA_TLS_URL MARULA_OTEL_TLS_ENDPOINT
unset WORKER_INTERNAL_URL CORE_API_URL INTERNAL_API_URL OLLAMA_BASE_URL
unset OTEL_EXPORTER_OTLP_ENDPOINT MARULA_REQUIRE_TRANSPORT_TLS

render_http_ca() {
  config_json | python3 -c 'import json, sys
services = json.load(sys.stdin)["services"]
print("core_api_ca", repr(services["core-api"]["environment"].get("MARULA_HTTP_TLS_CA")))
print("worker_ca", repr(services["worker"]["environment"].get("MARULA_HTTP_TLS_CA")))
'
}

echo "== 0. the rendered HTTP CA follows the switch and an explicit path"
export MARULA_HTTP_TLS=off
rendered="$(render_http_ca)"
assert_contains "$rendered" "core_api_ca ''"
assert_contains "$rendered" "worker_ca ''"
echo "   switch off leaves the HTTP CA empty so a public HTTPS collector uses public roots"

export MARULA_HTTP_TLS=on
unset MARULA_HTTP_TLS_CA
rendered="$(render_http_ca)"
assert_contains "$rendered" "core_api_ca ''"
assert_contains "$rendered" "worker_ca ''"
echo "   switch on without an explicit path stays empty; the processes default the in-container CA"

export MARULA_HTTP_TLS=on
export MARULA_HTTP_TLS_CA=/etc/marula/tls/ca.crt
rendered="$(render_http_ca)"
assert_contains "$rendered" "core_api_ca '/etc/marula/tls/ca.crt'"
assert_contains "$rendered" "worker_ca '/etc/marula/tls/ca.crt'"
echo "   the installer's switch-on CA path reaches both application containers"

export MARULA_HTTP_TLS=off
export MARULA_HTTP_TLS_CA=/etc/marula/public-bundle.pem
rendered="$(render_http_ca)"
assert_contains "$rendered" "core_api_ca '/etc/marula/public-bundle.pem'"
assert_contains "$rendered" "worker_ca '/etc/marula/public-bundle.pem'"
echo "   an explicit CA path reaches both application containers with the switch off"
unset MARULA_HTTP_TLS MARULA_HTTP_TLS_CA

echo "== 1. no leaf and no switch: the plaintext default still boots without a CA"
export MARULA_TLS_DIR="$EMPTY_TLS"
rendered="$(config_json | python3 -c 'import json, sys
services = json.load(sys.stdin)["services"]
print("worker_internal", services["core-api"]["environment"]["WORKER_INTERNAL_URL"])
print("core_api", services["worker"]["environment"]["CORE_API_URL"])
print("internal_api", services["worker"]["environment"]["INTERNAL_API_URL"])
print("ollama", services["core-api"]["environment"]["OLLAMA_BASE_URL"])
print("otlp", services["core-api"]["environment"]["OTEL_EXPORTER_OTLP_ENDPOINT"])
')"
assert_contains "$rendered" "worker_internal http://worker:8082"
assert_contains "$rendered" "core_api http://core-api:8080"
assert_contains "$rendered" "internal_api http://core-api:8080"
assert_contains "$rendered" "ollama http://localhost:11434"
assert_contains "$rendered" "otlp "
compose run --rm -T http-tls >/dev/null 2>&1 ||
  fail "the switch-off http-tls one-shot must exit 0 with no CA"
compose run --rm --no-deps -T http-proxy >/dev/null 2>&1 ||
  fail "the switch-off http-proxy must exit 0 with no CA"
echo "   plaintext defaults render and the switch-off containers exit 0"

echo "== 2. the switch on with no leaf: the copy fails before the proxy"
export MARULA_HTTP_TLS=on
set +e
compose run --rm -T http-tls >"$OUT" 2>&1
status=$?
set -e
[ "$status" -ne 0 ] || fail "http-tls with MARULA_HTTP_TLS=on and no leaf must fail"
assert_contains "$(cat "$OUT")" "holds no core-api leaf"
assert_contains "$(cat "$OUT")" "marula tls init"
echo "   the failure names the missing leaf and the command that mints one"

echo "== 3. switch on with leaves: TLS 1.3, hybrid group, hostname verification"
export MARULA_TLS_DIR="$TLS_DIR"
mint_ca
for name in $LEAVES; do
  mint "$name"
done
export MARULA_CORE_API_TLS_URL="https://core-api-tls:8443"
export MARULA_WORKER_INTERNAL_TLS_URL="https://worker-tls:8443"
export MARULA_OLLAMA_TLS_URL="https://ollama-tls:8443"
export MARULA_OTEL_TLS_ENDPOINT="https://otel-collector-tls:8443"
compose up -d --wait otel-collector http-proxy >/dev/null

handshake="$(probe_otel)"
assert_contains "$handshake" "Protocol version: TLSv1.3"
assert_contains "$handshake" "Negotiated TLS1.3 group: X25519MLKEM768"
echo "   X25519MLKEM768 negotiated on otel-collector-tls:8443"

fallback="$(probe_otel -groups X25519)"
assert_contains "$fallback" "Protocol version: TLSv1.3"
echo "   X25519 fallback still connects"

wrong_host="$(compose run --rm --no-deps -T --entrypoint openssl \
  -v "$TLS_DIR/ca.crt:/tmp/ca.crt:ro" postgres \
  s_client -connect otel-collector-tls:8443 -servername otel-collector-tls \
  -CAfile /tmp/ca.crt -verify_hostname core-api-tls -verify_return_error \
  -brief </dev/null 2>&1 || true)"
if printf '%s' "$wrong_host" | grep -q "Verification: OK"; then
  fail "a wrong hostname must not verify"
fi
echo "   a wrong hostname is refused"

tls12="$(probe_otel -tls1_2)"
if printf '%s' "$tls12" | grep -q "Protocol version: TLSv1.2"; then
  fail "TLS 1.2 must not be served"
fi
echo "   TLS 1.2 is refused"

response="$(printf 'GET /v1/traces HTTP/1.1\r\nHost: otel-collector-tls:8443\r\nConnection: close\r\n\r\n' |
  compose run --rm --no-deps -T --entrypoint openssl \
    -v "$TLS_DIR/ca.crt:/tmp/ca.crt:ro" postgres \
    s_client -connect otel-collector-tls:8443 -servername otel-collector-tls \
    -CAfile /tmp/ca.crt -verify_hostname otel-collector-tls -verify_return_error \
    -quiet 2>&1 || true)"
case "$response" in
  *"HTTP/1.1 405"*) ;;
  *) fail "expected the collector receiver's 405 for GET /v1/traces, got:"$'\n'"$response" ;;
esac
echo "   the proxy reaches the collector behind it"

rendered="$(config_json | python3 -c 'import json, sys
services = json.load(sys.stdin)["services"]
print("worker_internal", services["core-api"]["environment"]["WORKER_INTERNAL_URL"])
print("core_api", services["worker"]["environment"]["CORE_API_URL"])
print("internal_api", services["worker"]["environment"]["INTERNAL_API_URL"])
print("ollama", services["core-api"]["environment"]["OLLAMA_BASE_URL"])
print("otlp", services["core-api"]["environment"]["OTEL_EXPORTER_OTLP_ENDPOINT"])
proxy = services["http-proxy"]
print("aliases", sorted(proxy["networks"]["default"]["aliases"]))
print("proxy_volumes", [v.get("source") for v in proxy.get("volumes", [])])
print("proxy_has_leaf_volume", any(v.get("source") == "httptls" for v in proxy.get("volumes", [])))
print("proxy_extra_volumes", [v.get("source") for v in proxy.get("volumes", []) if v.get("source") != "httptls" and "Caddyfile" not in (v.get("source") or "")])
print("http_tls_volumes", [v.get("source") for v in services["http-tls"].get("volumes", [])])
')"
assert_contains "$rendered" "worker_internal https://worker-tls:8443"
assert_contains "$rendered" "core_api https://core-api-tls:8443"
assert_contains "$rendered" "internal_api https://core-api-tls:8443"
assert_contains "$rendered" "ollama https://ollama-tls:8443"
assert_contains "$rendered" "otlp https://otel-collector-tls:8443"
assert_contains "$rendered" "aliases ['core-api-tls', 'ollama-tls', 'otel-collector-tls', 'worker-tls']"
assert_contains "$rendered" "proxy_has_leaf_volume True"
assert_contains "$rendered" "proxy_extra_volumes []"
case "$rendered" in
  *"ca.key"*) fail "a container mounts ca.key:"$'\n'"$rendered" ;;
esac
echo "   the rendered clients dial https aliases and only the leaf volume is mounted"

echo "== 4. a rotated leaf reaches the running proxy"
mint otel-collector
want="$(openssl x509 -in "$TLS_DIR/otel-collector.crt" -noout -fingerprint -sha256 | tr -d '[:space:]')"
[ -n "$want" ] || fail "could not read the rotated certificate"
compose run --rm -T http-tls >/dev/null 2>&1
compose restart http-proxy >/dev/null 2>&1
served=""
for _ in $(seq 1 50); do
  served="$(served_fingerprint | tr -d '[:space:]')"
  if [ "$served" = "$want" ]; then
    break
  fi
  sleep 0.2
done
[ "$served" = "$want" ] ||
  fail "the proxy serves ${served:-nothing}, not the rotated certificate $want"
echo "   the restart serves the new certificate"

echo "http TLS gate: ok"
