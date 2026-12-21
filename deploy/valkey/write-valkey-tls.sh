#!/bin/sh
# Resolve Valkey's TLS material and the config it starts with.
#
# Valkey 8 cannot expand an environment variable in its config, and the
# hardened image does not carry a shell to build command flags in, so the
# compose `valkey-tls` one-shot runs this script before the server starts:
# when `MARULA_REDIS_SSL=on` it copies the leaf into a volume only `redis`
# mounts and writes a TLS-only config: TLS 1.3 on 6380 with `port 0`, which
# closes the plaintext listener. When the switch is off it writes an empty
# config and Valkey starts plaintext on 6379 as before. With no leaf and the
# switch on it fails here, naming the command that mints one, before the
# server starts.
#
# Each switch-on run writes a new generation directory and swaps the `current`
# symlink atomically, so the running server never sees a new certificate beside
# an old key. The previous generation is kept for rollback.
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

# Replace a symlink without following it. Linux `mv -T` is atomic; on hosts
# whose mv lacks -T, fall back to removing the old link first.
swap_link() {
  target="$1"
  link="$2"
  tmp="$link.tmp.$$"
  rm -f "$tmp"
  ln -s "$target" "$tmp"
  if mv -Tf "$tmp" "$link" 2>/dev/null; then
    return 0
  fi
  rm -f "$link"
  mv -f "$tmp" "$link"
}

if [ "${MARULA_REDIS_SSL:-off}" = "on" ]; then
  if [ ! -f "$SRC/redis.crt" ] || [ ! -f "$SRC/redis.key" ] || [ ! -f "$SRC/ca.crt" ]; then
    echo "MARULA_REDIS_SSL is on but $SRC holds no redis leaf; run marula tls init --dir <install>/tls once, or marula tls rotate --dir <install>/tls when the CA is already there" >&2
    exit 1
  fi
  mkdir -p "$DST/generations"
  if [ ! -e "$DST/current" ] && [ ! -L "$DST/current" ]; then
    if [ -e "$DST/ca.crt" ] || [ -e "$DST/redis.crt" ] || [ -e "$DST/redis.key" ]; then
      old_dir="$(mktemp -d "$DST/generations/legacy-XXXXXX")"
      chmod 0755 "$old_dir"
      old="generations/$(basename "$old_dir")"
      for f in ca.crt redis.crt redis.key; do
        if [ -f "$DST/$f" ] && [ ! -L "$DST/$f" ]; then
          cp -p "$DST/$f" "$DST/$old/$f"
        fi
      done
      swap_link "$old" "$DST/current"
      for f in ca.crt redis.crt redis.key; do
        if [ -e "$DST/$f" ] && [ ! -L "$DST/$f" ]; then
          swap_link "current/$f" "$DST/$f"
        fi
      done
    fi
  fi
  new_dir="$(mktemp -d "$DST/generations/gen-XXXXXX")"
  chmod 0755 "$new_dir"
  new="generations/$(basename "$new_dir")"
  install -m 0644 -o "$OWNER_UID" -g "$OWNER_GID" "$SRC/redis.crt" "$DST/$new/redis.crt"
  install -m 0600 -o "$OWNER_UID" -g "$OWNER_GID" "$SRC/redis.key" "$DST/$new/redis.key"
  install -m 0644 "$SRC/ca.crt" "$DST/$new/ca.crt"
  printf '%s\n' \
    'port 0' \
    'tls-port 6380' \
    'tls-cert-file /etc/marula/tls/redis.crt' \
    'tls-key-file /etc/marula/tls/redis.key' \
    'tls-ca-cert-file /etc/marula/tls/ca.crt' \
    'tls-auth-clients no' \
    'tls-protocols "TLSv1.3"' > "$DST/$new/valkey-tls.conf"
  chmod 0644 "$DST/$new/valkey-tls.conf"
  # Retain the complete generation that was published before this swap, not
  # whichever directory has the newest timestamp: a failed attempt can leave a
  # newer incomplete one behind.
  previous="$(readlink "$DST/current" 2>/dev/null || true)"
  swap_link "$new" "$DST/current"
  for f in redis.crt redis.key ca.crt valkey-tls.conf; do
    if [ -e "$DST/$new/$f" ] && [ ! -L "$DST/$f" ]; then
      swap_link "current/$f" "$DST/$f"
    fi
  done
  current_name="$(basename "$new")"
  previous_name=""
  if [ -n "$previous" ]; then
    previous_name="$(basename "$previous")"
  fi
  for old_path in "$DST/generations"/*; do
    [ -e "$old_path" ] || continue
    old_name="$(basename "$old_path")"
    if [ "$old_name" != "$current_name" ] && [ "$old_name" != "$previous_name" ]; then
      rm -rf "$old_path"
    fi
  done
else
  rm -f "$DST/redis.crt" "$DST/redis.key" "$DST/ca.crt" "$DST/valkey-tls.conf" "$DST/current"
  rm -rf "$DST/generations"
  printf '' > "$DST/valkey-tls.conf"
  chmod 0644 "$DST/valkey-tls.conf"
fi
