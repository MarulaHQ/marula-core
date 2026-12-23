#!/usr/bin/env bash
# Encrypted offline backup of an online fleet issuer directory.
#
# Expected step-ca layout:
#   config/ca.json  certs/root.crt  certs/intermediate.crt
#   secrets/intermediate.key
#
# The backup passphrase comes from MARULA_FLEET_BACKUP_PASSPHRASE, never from
# argv. If intermediate.key is itself encrypted, its passphrase comes from
# MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE (or leave it unset for an
# unencrypted key); the encrypted key bytes are preserved in the archive.
# The output is mode 0600, refuses to overwrite an existing file, and never
# prints private key material. For a KMS/HSM-held intermediate key use the
# provider's key backup instead; this script handles a PEM key file on the
# issuer host.
set -euo pipefail

die() {
  printf 'backup-issuer: %s\n' "$*" >&2
  exit 1
}

usage() {
  printf 'usage: %s --issuer-dir DIR --out FILE\n' "$0" >&2
  exit 2
}

ISSUER=""
OUT=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --issuer-dir)
      [ "$#" -ge 2 ] || usage
      ISSUER="$2"
      shift 2
      ;;
    --out)
      [ "$#" -ge 2 ] || usage
      OUT="$2"
      shift 2
      ;;
    *)
      usage
      ;;
  esac
done
[ -n "$ISSUER" ] && [ -n "$OUT" ] || usage
[ -d "$ISSUER" ] || die "issuer directory $ISSUER does not exist"
CA_JSON="$ISSUER/config/ca.json"
ROOT_CERT="$ISSUER/certs/root.crt"
INTER_CERT="$ISSUER/certs/intermediate.crt"
INTER_KEY="$ISSUER/secrets/intermediate.key"
for file in "$CA_JSON" "$ROOT_CERT" "$INTER_CERT" "$INTER_KEY"; do
  [ -f "$file" ] && [ ! -L "$file" ] || die "$ISSUER is missing ${file#"$ISSUER"/}"
done
[ -n "${MARULA_FLEET_BACKUP_PASSPHRASE:-}" ] || die "MARULA_FLEET_BACKUP_PASSPHRASE is not set"
if [ -e "$OUT" ] || [ -L "$OUT" ]; then
  die "$OUT already exists; refusing to overwrite a backup"
fi

TMP="$(mktemp -d "${TMPDIR:-/tmp}/marula-issuer-backup.XXXXXX")"
TMP_OUT="$OUT.tmp.$$"
cleanup() {
  rm -rf "$TMP"
  rm -f "$TMP_OUT"
}
trap cleanup EXIT
chmod 700 "$TMP"
umask 077

openssl verify -CAfile "$ROOT_CERT" "$INTER_CERT" >/dev/null 2>&1 ||
  die "intermediate.crt does not verify against root.crt"
openssl x509 -in "$INTER_CERT" -noout -pubkey >"$TMP/cert.pub" 2>/dev/null ||
  die "intermediate.crt is not a readable certificate"
if [ -n "${MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE:-}" ]; then
  openssl pkey -in "$INTER_KEY" -pubout \
    -passin env:MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE </dev/null >"$TMP/key.pub" 2>/dev/null ||
    die "intermediate.key could not be decrypted with MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE"
else
  openssl pkey -in "$INTER_KEY" -pubout </dev/null >"$TMP/key.pub" 2>/dev/null ||
    die "intermediate.key is not an unencrypted PEM private key (set MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE if it is encrypted)"
fi
cmp -s "$TMP/cert.pub" "$TMP/key.pub" || die "intermediate.key does not match intermediate.crt"

tar -C "$ISSUER" -cf - \
  config/ca.json certs/root.crt certs/intermediate.crt secrets/intermediate.key |
  openssl enc -aes-256-cbc -salt -pbkdf2 -iter 200000 \
    -pass env:MARULA_FLEET_BACKUP_PASSPHRASE -out "$TMP/backup.enc" ||
  die "could not encrypt the issuer backup"

mkdir -p "$(dirname "$OUT")"
cp "$TMP/backup.enc" "$TMP_OUT"
chmod 600 "$TMP_OUT"
# Publish atomically without replacing an existing archive: two concurrent
# invocations can both pass the early existence check, but only one hard link
# can create the final name.
if ! ln "$TMP_OUT" "$OUT" 2>/dev/null; then
  die "$OUT already exists; refusing to overwrite a backup"
fi
rm -f "$TMP_OUT"
printf 'backed up issuer %s to %s (mode 0600)\n' "$ISSUER" "$OUT"
