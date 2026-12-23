#!/usr/bin/env bash
# Restore an encrypted fleet issuer backup into an empty step-ca directory.
#
# Refuses a wrong passphrase, a damaged archive, an intermediate key that does
# not match its certificate, a chain that does not verify under root.crt, an
# unexpected archive entry, or a non-empty target. Writes only after the whole
# payload validates, keeps intermediate.key mode 0600, preserves an encrypted
# intermediate key's bytes, and never prints key material. If intermediate.key
# is encrypted, set MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE for validation;
# leave it unset for an unencrypted key.
set -euo pipefail

die() {
  printf 'restore-issuer: %s\n' "$*" >&2
  exit 1
}

usage() {
  printf 'usage: %s --input FILE --issuer-dir DIR\n' "$0" >&2
  exit 2
}

INPUT=""
TARGET=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --input)
      [ "$#" -ge 2 ] || usage
      INPUT="$2"
      shift 2
      ;;
    --issuer-dir)
      [ "$#" -ge 2 ] || usage
      TARGET="$2"
      shift 2
      ;;
    *)
      usage
      ;;
  esac
done
[ -n "$INPUT" ] && [ -n "$TARGET" ] || usage
[ -f "$INPUT" ] || die "backup file $INPUT does not exist"
[ -n "${MARULA_FLEET_BACKUP_PASSPHRASE:-}" ] || die "MARULA_FLEET_BACKUP_PASSPHRASE is not set"
if [ -e "$TARGET" ]; then
  [ -d "$TARGET" ] || die "target $TARGET exists and is not a directory"
  [ -z "$(ls -A "$TARGET")" ] || die "target $TARGET is not empty; refusing to overwrite"
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/marula-issuer-restore.XXXXXX")"
cleanup() {
  rm -rf "$TMP"
}
trap cleanup EXIT
chmod 700 "$TMP"
umask 077

if ! openssl enc -d -aes-256-cbc -pbkdf2 -iter 200000 \
  -pass env:MARULA_FLEET_BACKUP_PASSPHRASE -in "$INPUT" -out "$TMP/backup.tar" 2>/dev/null; then
  die "cannot decrypt $INPUT; wrong passphrase or damaged backup"
fi
mkdir -p "$TMP/extract"
tar -xf "$TMP/backup.tar" -C "$TMP/extract" 2>/dev/null ||
  die "backup payload is not a readable archive"
if find "$TMP/extract" -type l | grep -q .; then
  die "backup archive contains a symlink"
fi
while IFS= read -r entry; do
  relative="${entry#"$TMP/extract"/}"
  case "$relative" in
    config | certs | secrets) ;;
    config/ca.json | certs/root.crt | certs/intermediate.crt | secrets/intermediate.key) ;;
    *) die "backup archive contains an unexpected entry: $relative" ;;
  esac
done < <(find "$TMP/extract" -mindepth 1)
for file in config/ca.json certs/root.crt certs/intermediate.crt secrets/intermediate.key; do
  [ -f "$TMP/extract/$file" ] && [ ! -L "$TMP/extract/$file" ] ||
    die "backup archive is missing $file"
done
[ -s "$TMP/extract/config/ca.json" ] || die "backup archive carries an empty ca.json"

openssl verify -CAfile "$TMP/extract/certs/root.crt" "$TMP/extract/certs/intermediate.crt" >/dev/null 2>&1 ||
  die "intermediate.crt does not verify against root.crt"
openssl x509 -in "$TMP/extract/certs/intermediate.crt" -noout -pubkey >"$TMP/cert.pub" 2>/dev/null ||
  die "intermediate.crt is not a readable certificate"
if [ -n "${MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE:-}" ]; then
  openssl pkey -in "$TMP/extract/secrets/intermediate.key" -pubout \
    -passin env:MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE </dev/null >"$TMP/key.pub" 2>/dev/null ||
    die "intermediate.key could not be decrypted with MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE"
else
  openssl pkey -in "$TMP/extract/secrets/intermediate.key" -pubout </dev/null >"$TMP/key.pub" 2>/dev/null ||
    die "intermediate.key is not an unencrypted PEM private key (set MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE if it is encrypted)"
fi
cmp -s "$TMP/cert.pub" "$TMP/key.pub" || die "intermediate.key does not match intermediate.crt"

mkdir -p "$TARGET/config" "$TARGET/certs" "$TARGET/secrets"
chmod 700 "$TARGET" "$TARGET/secrets"
chmod 755 "$TARGET/config" "$TARGET/certs"
install -m 0644 "$TMP/extract/config/ca.json" "$TARGET/config/ca.json"
install -m 0644 "$TMP/extract/certs/root.crt" "$TARGET/certs/root.crt"
install -m 0644 "$TMP/extract/certs/intermediate.crt" "$TARGET/certs/intermediate.crt"
install -m 0600 "$TMP/extract/secrets/intermediate.key" "$TARGET/secrets/intermediate.key"
printf 'restored issuer material into %s (intermediate.key mode 0600)\n' "$TARGET"
