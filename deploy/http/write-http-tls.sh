#!/bin/sh
# Copy the internal HTTP seam leaves into the volume the TLS terminator mounts.
#
# The `http-tls` one-shot runs before `http-proxy` and mounts only
# `${MARULA_TLS_DIR}/staging` (never `ca.key`). When `MARULA_HTTP_TLS=on` it
# copies the core-api, worker, ollama and otel-collector leaves into per-service
# destination directories owned by the Caddy user (uid 65532), with keys at
# 0600. A missing leaf fails here, naming the command that mints one, before
# the proxy starts. When the switch is off it removes any stale material so a
# checkout and the test stack keep running without a certificate authority.
#
# The container paths are the defaults. `HTTP_TLS_SRC_DIR`, `HTTP_TLS_OUT_DIR`
# and `HTTP_TLS_OWNER` let the host test point the same script at temporary
# directories without Docker (deploy/http/test-write-http-tls.sh). An empty
# owner skips the chown so a non-root host test can check the file contents and
# modes.
set -eu

SRC="${HTTP_TLS_SRC_DIR:-/src}"
OUT="${HTTP_TLS_OUT_DIR:-/out}"
OWNER="${HTTP_TLS_OWNER-65532:65532}"
OWNER_UID="${OWNER%%:*}"
OWNER_GID="${OWNER#*:}"

install_leaf() {
  mode="$1"
  source="$2"
  target="$3"
  if [ -n "$OWNER" ]; then
    install -m "$mode" -o "$OWNER_UID" -g "$OWNER_GID" "$source" "$target"
  else
    install -m "$mode" "$source" "$target"
  fi
}

if [ "${MARULA_HTTP_TLS:-off}" = "on" ]; then
  for name in core-api worker ollama otel-collector; do
    if [ ! -f "$SRC/$name.crt" ] || [ ! -f "$SRC/$name.key" ]; then
      echo "MARULA_HTTP_TLS is on but $SRC holds no $name leaf; run marula tls init --dir <install>/tls once, or marula tls rotate --dir <install>/tls when the CA is already there" >&2
      exit 1
    fi
  done
  for name in core-api worker ollama otel-collector; do
    mkdir -p "$OUT/$name"
    chmod 0755 "$OUT/$name"
    install_leaf 0644 "$SRC/$name.crt" "$OUT/$name/$name.crt"
    install_leaf 0600 "$SRC/$name.key" "$OUT/$name/$name.key"
  done
else
  for name in core-api worker ollama otel-collector; do
    rm -f "$OUT/$name/$name.crt" "$OUT/$name/$name.key"
  done
fi
