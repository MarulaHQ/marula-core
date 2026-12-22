#!/bin/sh
# Resolve the S3 terminator's TLS material and the Caddyfile it starts with.
#
# The compose `garage-tls` one-shot runs this script before the terminator and
# Garage start: when `MARULA_S3_SSL=on` it copies the garage leaf into a
# volume only the terminator mounts and writes a Caddyfile that serves HTTPS on
# 3900; when it is off it writes the plaintext proxy Caddyfile so a checkout
# and the test stack keep `http://garage:3900` working without a CA. With no
# leaf and the switch on it fails here, naming the command that mints one,
# before the terminator or Garage starts.
#
# Each switch-on run writes a new generation directory and swaps the `current`
# symlink atomically, so a restart never reads a new certificate beside an old
# key. The previous generation is kept for rollback.
#
# The container paths are the defaults. `GARAGE_TLS_SRC_DIR`,
# `GARAGE_TLS_DST_DIR` and `GARAGE_TLS_OWNER` let the host test point the same
# script at temporary directories without Docker
# (deploy/garage/test-write-garage-tls.sh).
set -eu

SRC="${GARAGE_TLS_SRC_DIR:-/src}"
DST="${GARAGE_TLS_DST_DIR:-/tls}"
OWNER="${GARAGE_TLS_OWNER:-65532:65532}"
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

if [ "${MARULA_S3_SSL:-off}" = "on" ]; then
  if [ ! -f "$SRC/garage.crt" ] || [ ! -f "$SRC/garage.key" ]; then
    echo "MARULA_S3_SSL is on but $SRC holds no garage leaf; run marula tls init --dir <install>/tls once, or marula tls rotate --dir <install>/tls when the CA is already there" >&2
    exit 1
  fi
  mkdir -p "$DST/generations"
  if [ ! -e "$DST/current" ] && [ ! -L "$DST/current" ]; then
    if [ -e "$DST/garage.crt" ] || [ -e "$DST/garage.key" ] || [ -e "$DST/Caddyfile" ]; then
      old_dir="$(mktemp -d "$DST/generations/legacy-XXXXXX")"
      chmod 0755 "$old_dir"
      old="generations/$(basename "$old_dir")"
      for f in garage.crt garage.key Caddyfile; do
        if [ -f "$DST/$f" ] && [ ! -L "$DST/$f" ]; then
          cp -p "$DST/$f" "$DST/$old/$f"
        fi
      done
      swap_link "$old" "$DST/current"
      for f in garage.crt garage.key Caddyfile; do
        if [ -e "$DST/$f" ] && [ ! -L "$DST/$f" ]; then
          swap_link "current/$f" "$DST/$f"
        fi
      done
    fi
  fi
  new_dir="$(mktemp -d "$DST/generations/gen-XXXXXX")"
  chmod 0755 "$new_dir"
  new="generations/$(basename "$new_dir")"
  install -m 0644 -o "$OWNER_UID" -g "$OWNER_GID" "$SRC/garage.crt" "$DST/$new/garage.crt"
  install -m 0600 -o "$OWNER_UID" -g "$OWNER_GID" "$SRC/garage.key" "$DST/$new/garage.key"
  cat > "$DST/$new/Caddyfile" <<'EOF'
{
	admin off
	auto_https off
	persist_config off
}

https://:3900 {
	tls /etc/marula/s3/garage.crt /etc/marula/s3/garage.key {
		protocols tls1.3
	}
	reverse_proxy http://garage-backend:3900 {
		# Keep the signed Host header (`garage:3900`): SigV4 signs it, and
		# the backend would reject the signature if Caddy replaced it with the
		# internal alias.
		header_up Host {hostport}
	}
}
EOF
  chmod 0644 "$DST/$new/Caddyfile"
  # Retain the complete generation that was published before this swap, not
  # whichever directory has the newest timestamp: a failed attempt can leave a
  # newer incomplete one behind.
  previous="$(readlink "$DST/current" 2>/dev/null || true)"
  swap_link "$new" "$DST/current"
  for f in garage.crt garage.key Caddyfile; do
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
  rm -f "$DST/garage.crt" "$DST/garage.key" "$DST/Caddyfile" "$DST/current"
  rm -rf "$DST/generations"
  cat > "$DST/Caddyfile" <<'EOF'
{
	admin off
	auto_https off
	persist_config off
}

http://:3900 {
	reverse_proxy http://garage-backend:3900
}
EOF
  chmod 0644 "$DST/Caddyfile"
fi
