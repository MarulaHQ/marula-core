#!/bin/sh
# Resolve Valkey's TLS material and the config it starts with.
#
# Valkey 8 cannot expand an environment variable in its config, and the
# hardened image does not carry a shell to build command flags in, so the
# compose `valkey-tls` one-shot runs this script before the server starts:
# when `MARULA_REDIS_SSL=on` it copies the leaf into a volume only `redis`
# mounts and writes a config that listens for TLS on 6380; when it is off it
# writes an empty config and Valkey starts exactly as before. With no leaf and
# the switch on it fails here, naming the command that mints one, before the
# server starts.
#
# The container paths are the defaults. `VALKEY_TLS_SRC_DIR`,
# `VALKEY_TLS_DST_DIR` and `VALKEY_TLS_OWNER` let the host test point the same
# script at temporary directories without Docker
# (deploy/valkey/test-write-valkey-tls.sh).
set -eu

SRC="${VALKEY_TLS_SRC_DIR:-/src}"
DST="${VALKEY_TLS_DST_DIR:-/tls}"
OWNER="${VALKEY_TLS_OWNER:-65532:65532}"
OWNER_UID="${OWNER%%:*}"
OWNER_GID="${OWNER#*:}"

if [ "${MARULA_REDIS_SSL:-off}" = "on" ]; then
  if [ ! -f "$SRC/redis.crt" ] || [ ! -f "$SRC/redis.key" ] || [ ! -f "$SRC/ca.crt" ]; then
    echo "MARULA_REDIS_SSL is on but $SRC holds no redis leaf; run marula tls init --dir <install>/tls once, or marula tls rotate --dir <install>/tls when the CA is already there" >&2
    exit 1
  fi
  install -m 0644 -o "$OWNER_UID" -g "$OWNER_GID" "$SRC/redis.crt" "$DST/redis.crt"
  install -m 0600 -o "$OWNER_UID" -g "$OWNER_GID" "$SRC/redis.key" "$DST/redis.key"
  install -m 0644 "$SRC/ca.crt" "$DST/ca.crt"
  printf '%s\n' \
    'tls-port 6380' \
    'tls-cert-file /etc/marula/tls/redis.crt' \
    'tls-key-file /etc/marula/tls/redis.key' \
    'tls-ca-cert-file /etc/marula/tls/ca.crt' \
    'tls-auth-clients no' \
    'tls-protocols "TLSv1.3"' > "$DST/valkey-tls.conf"
else
  rm -f "$DST/redis.crt" "$DST/redis.key" "$DST/ca.crt" "$DST/valkey-tls.conf"
  printf '' > "$DST/valkey-tls.conf"
fi
chmod 0644 "$DST/valkey-tls.conf"
