#!/usr/bin/env bash
# Exercises backupd.sh's S3 TLS environment and the WAL archiver wrapper
# without Docker, restic or wal-g. For the shipped Garage destination it proves
# the endpoint follows MARULA_S3_SSL in both directions and the CA bundle is
# defaulted only when the switch is on; an explicit CA path is kept and a
# custom destination keeps its URL and trust settings. Each tool gets its own
# captured environment so a skipped tool cannot pass on the other's values.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BACKUP_SH="$ROOT/deploy/backup/backupd.sh"
ARCHIVE_SH="$ROOT/deploy/backup/walg-archive.sh"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/marula-backup-s3-tls.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

mkdir -p "$WORK/bin" "$WORK/dumps"
# A psql stub that answers the one preflight query, and tool stubs that record
# the environment each tool received; nothing here touches a database or a
# bucket.
cat > "$WORK/bin/psql" <<'EOF'
#!/bin/sh
printf '%s\n' 1
EOF
cat > "$WORK/bin/wal-g" <<'EOF'
#!/bin/sh
env | grep -E '^(WALG_S3_CA_CERT_FILE|WALG_S3_ENDPOINT|RESTIC_CACERT|RESTIC_REPOSITORY|PGSSLMODE|PGSSLROOTCERT)=' \
  | sort > "$WALG_ENV_DUMP"
case "$1 $2" in
  "wal-verify integrity") printf '%s\n' '[wal-verify] integrity check status: OK' ;;
esac
exit 0
EOF
cat > "$WORK/bin/restic" <<'EOF'
#!/bin/sh
env | grep -E '^(WALG_S3_CA_CERT_FILE|WALG_S3_ENDPOINT|RESTIC_CACERT|RESTIC_REPOSITORY|PGSSLMODE|PGSSLROOTCERT)=' \
  | sort > "$RESTIC_ENV_DUMP"
exit 0
EOF
chmod 0755 "$WORK/bin/psql" "$WORK/bin/wal-g" "$WORK/bin/restic"

run_pass() {
  label="$1"
  shift
  rm -f "$WORK/$label.walg.env" "$WORK/$label.restic.env"
  env PATH="$WORK/bin:$PATH" \
    BACKUP_RUN_ONCE=1 \
    BACKUP_STAMP_FILE="$WORK/$label.stamp" \
    PGDUMPS_DIR="$WORK/dumps" \
    DRILL_EVERY_DAYS=0 \
    WALG_S3_PREFIX=s3://check/pg \
    AWS_ACCESS_KEY_ID=check-access \
    AWS_SECRET_ACCESS_KEY=check-secret \
    RESTIC_PASSWORD=check-pass \
    WALG_LIBSODIUM_KEY=0000000000000000000000000000000000000000000000000000000000000000 \
    WALG_LIBSODIUM_KEY_TRANSFORM=hex \
    WALG_ENV_DUMP="$WORK/$label.walg.env" \
    RESTIC_ENV_DUMP="$WORK/$label.restic.env" \
    "$@" sh "$BACKUP_SH" > "$WORK/$label.log" 2>&1
}

require_captures() {
  label="$1"
  [ -f "$WORK/$label.walg.env" ] || fail "$label never ran wal-g"
  [ -f "$WORK/$label.restic.env" ] || fail "$label never ran restic"
}

walg_env() { cat "$WORK/$1.walg.env"; }
restic_env() { cat "$WORK/$1.restic.env"; }

run_archive() {
  label="$1"
  shift
  rm -f "$WORK/$label.walg.env"
  env PATH="$WORK/bin:$PATH" \
    WALG_ENV_DUMP="$WORK/$label.walg.env" \
    WALG_LIBSODIUM_KEY=0000000000000000000000000000000000000000000000000000000000000000 \
    WALG_LIBSODIUM_KEY_TRANSFORM=hex \
    "$@" sh "$ARCHIVE_SH" /pgarch/000000010000000000000001 \
    > "$WORK/$label.walg.log" 2>&1
}

require_archive() {
  label="$1"
  [ -f "$WORK/$label.walg.env" ] || fail "$label did not call wal-g"
}

echo "== switch off: no S3 CA variables are exported and the https default follows the http listener"
if ! run_pass off MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=https://garage:3900 \
  RESTIC_REPOSITORY=s3:https://garage:3900/marula-backups; then
  fail "the switch-off pass failed: $(cat "$WORK/off.log")"
fi
require_captures off
if walg_env off | grep -q 'WALG_S3_CA_CERT_FILE'; then
  fail "the switch off exported a WAL-G CA variable: $(walg_env off)"
fi
if restic_env off | grep -q 'RESTIC_CACERT'; then
  fail "the switch off exported a restic CA variable: $(restic_env off)"
fi
walg_env off | grep -qx 'WALG_S3_ENDPOINT=http://garage:3900' ||
  fail "the switch off left the https WAL-G endpoint: $(walg_env off)"
restic_env off | grep -qx 'RESTIC_REPOSITORY=s3:http://garage:3900/marula-backups' ||
  fail "the switch off left the https restic repository: $(restic_env off)"
grep -q 'wal-g backup-push' "$WORK/off.log" || fail "the WAL-G layer did not run"

echo "== switch on: shipped Garage gets the bundle and the https endpoint"
if ! run_pass on MARULA_S3_SSL=on \
  WALG_S3_ENDPOINT=http://garage:3900 \
  RESTIC_REPOSITORY=s3:http://garage:3900/marula-backups; then
  fail "the switch-on pass failed: $(cat "$WORK/on.log")"
fi
require_captures on
walg_env on | grep -qx 'WALG_S3_CA_CERT_FILE=/etc/marula/tls/bundle.crt' ||
  fail "WAL-G did not receive the bundle: $(walg_env on)"
restic_env on | grep -qx 'RESTIC_CACERT=/etc/marula/tls/bundle.crt' ||
  fail "restic did not receive the bundle: $(restic_env on)"
walg_env on | grep -qx 'WALG_S3_ENDPOINT=https://garage:3900' ||
  fail "the switch on left the http WAL-G endpoint: $(walg_env on)"
restic_env on | grep -qx 'RESTIC_REPOSITORY=s3:https://garage:3900/marula-backups' ||
  fail "the switch on left the http restic repository: $(restic_env on)"

echo "== custom destinations keep their URL and explicit CA"
if ! run_pass custom MARULA_S3_SSL=on \
  WALG_S3_ENDPOINT=https://r2.example.invalid/bucket \
  RESTIC_REPOSITORY=s3:https://r2.example.invalid/bucket \
  WALG_S3_CA_CERT_FILE=/etc/private/walg-ca.pem \
  RESTIC_CACERT=/etc/private/restic-ca.pem; then
  fail "the custom pass failed: $(cat "$WORK/custom.log")"
fi
require_captures custom
walg_env custom | grep -qx 'WALG_S3_ENDPOINT=https://r2.example.invalid/bucket' ||
  fail "the custom WAL-G endpoint was rewritten: $(walg_env custom)"
restic_env custom | grep -qx 'RESTIC_REPOSITORY=s3:https://r2.example.invalid/bucket' ||
  fail "the custom restic repository was rewritten: $(restic_env custom)"
walg_env custom | grep -qx 'WALG_S3_CA_CERT_FILE=/etc/private/walg-ca.pem' ||
  fail "the custom WAL-G CA was replaced: $(walg_env custom)"
restic_env custom | grep -qx 'RESTIC_CACERT=/etc/private/restic-ca.pem' ||
  fail "the custom restic CA was replaced: $(restic_env custom)"

echo "== custom destinations without a CA do not inherit the Garage bundle"
if ! run_pass custom-no-ca MARULA_S3_SSL=on \
  WALG_S3_ENDPOINT=https://r2.example.invalid/bucket \
  RESTIC_REPOSITORY=s3:https://r2.example.invalid/bucket; then
  fail "the custom pass without a CA failed: $(cat "$WORK/custom-no-ca.log")"
fi
require_captures custom-no-ca
if walg_env custom-no-ca | grep -q 'WALG_S3_CA_CERT_FILE'; then
  fail "a custom WAL-G destination inherited the Garage bundle: $(walg_env custom-no-ca)"
fi
if restic_env custom-no-ca | grep -q 'RESTIC_CACERT'; then
  fail "a custom restic destination inherited the Garage bundle: $(restic_env custom-no-ca)"
fi

echo "== custom destinations keep explicit trust with the switch off too"
if ! run_pass custom-ca-off MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=https://r2.example.invalid/bucket \
  RESTIC_REPOSITORY=s3:https://r2.example.invalid/bucket \
  WALG_S3_CA_CERT_FILE=/etc/private/walg-ca.pem \
  RESTIC_CACERT=/etc/private/restic-ca.pem; then
  fail "the custom pass with the switch off failed: $(cat "$WORK/custom-ca-off.log")"
fi
require_captures custom-ca-off
walg_env custom-ca-off | grep -qx 'WALG_S3_CA_CERT_FILE=/etc/private/walg-ca.pem' ||
  fail "the switch off dropped the custom WAL-G CA: $(walg_env custom-ca-off)"
restic_env custom-ca-off | grep -qx 'RESTIC_CACERT=/etc/private/restic-ca.pem' ||
  fail "the switch off dropped the custom restic CA: $(restic_env custom-ca-off)"

echo "== WAL archiver wrapper normalizes Garage and keeps custom trust"
run_archive archive-on MARULA_S3_SSL=on WALG_S3_ENDPOINT=http://garage:3900
require_archive archive-on
walg_env archive-on | grep -qx 'WALG_S3_ENDPOINT=https://garage:3900' ||
  fail "the archiver left plaintext Garage: $(walg_env archive-on)"
walg_env archive-on | grep -qx 'WALG_S3_CA_CERT_FILE=/etc/marula/tls/bundle.crt' ||
  fail "the archiver did not default the Garage CA: $(walg_env archive-on)"

run_archive archive-off MARULA_S3_SSL=off WALG_S3_ENDPOINT=https://garage:3900
require_archive archive-off
walg_env archive-off | grep -qx 'WALG_S3_ENDPOINT=http://garage:3900' ||
  fail "the archiver left https Garage with the switch off: $(walg_env archive-off)"

run_archive archive-custom MARULA_S3_SSL=on \
  WALG_S3_ENDPOINT=https://r2.example.invalid/bucket \
  WALG_S3_CA_CERT_FILE=/etc/private/walg-ca.pem
require_archive archive-custom
walg_env archive-custom | grep -qx 'WALG_S3_ENDPOINT=https://r2.example.invalid/bucket' ||
  fail "the archiver rewrote a custom endpoint: $(walg_env archive-custom)"
walg_env archive-custom | grep -qx 'WALG_S3_CA_CERT_FILE=/etc/private/walg-ca.pem' ||
  fail "the archiver replaced a custom CA: $(walg_env archive-custom)"

run_archive archive-custom-no-ca MARULA_S3_SSL=on \
  WALG_S3_ENDPOINT=https://r2.example.invalid/bucket
require_archive archive-custom-no-ca
if walg_env archive-custom-no-ca | grep -q 'WALG_S3_CA_CERT_FILE'; then
  fail "the archiver gave a custom endpoint the Garage bundle: $(walg_env archive-custom-no-ca)"
fi

echo "== WAL-G refuses plaintext backups and accepts PGP and server-side encryption"
# Every accepted selector is cleared before a single mode is enabled, so an
# inherited variable from the invoking shell cannot satisfy a case through
# another encryption mode.
clear_encryption='WALG_LIBSODIUM_KEY= WALG_LIBSODIUM_KEY_TRANSFORM= WALG_LIBSODIUM_KEY_PATH= WALG_PGP_KEY= WALG_PGP_KEY_PATH= WALG_CSE_KMS_ID= WALG_S3_SSE='
if run_pass unencrypted MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=http://garage:3900 \
  RESTIC_REPOSITORY=s3:http://garage:3900/marula-backups \
  $clear_encryption; then
  fail "WAL-G shipped without encryption at rest: $(cat "$WORK/unencrypted.log")"
fi
grep -q 'no WAL-G encryption at rest configured' "$WORK/unencrypted.log" ||
  fail "the refusal must name the missing encryption setting: $(cat "$WORK/unencrypted.log")"
if [ -e "$WORK/unencrypted.walg.env" ]; then
  fail "wal-g must not run when encryption at rest is missing"
fi

if ! run_pass sse MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=http://garage:3900 \
  RESTIC_REPOSITORY=s3:http://garage:3900/marula-backups \
  $clear_encryption WALG_S3_SSE=AES256; then
  fail "server-side SSE should satisfy encryption: $(cat "$WORK/sse.log")"
fi
require_captures sse

if ! run_pass pgp MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=http://garage:3900 \
  RESTIC_REPOSITORY=s3:http://garage:3900/marula-backups \
  $clear_encryption WALG_PGP_KEY_PATH=/run/secrets/walg-pgp.pub; then
  fail "WAL-G PGP encryption should satisfy the gate: $(cat "$WORK/pgp.log")"
fi
require_captures pgp

if run_archive archive-unencrypted MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=http://garage:3900 \
  $clear_encryption; then
  fail "the archiver shipped plaintext WAL: $(cat "$WORK/archive-unencrypted.walg.log")"
fi
grep -q 'no WAL-G encryption at rest configured' "$WORK/archive-unencrypted.walg.log" ||
  fail "the archiver refusal must name encryption: $(cat "$WORK/archive-unencrypted.walg.log")"
if [ -e "$WORK/archive-unencrypted.walg.env" ]; then
  fail "the archiver must not call wal-g without encryption at rest"
fi

run_archive archive-sse MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=http://garage:3900 \
  $clear_encryption WALG_S3_SSE=AES256
require_archive archive-sse

run_archive archive-pgp MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=http://garage:3900 \
  $clear_encryption WALG_PGP_KEY_PATH=/run/secrets/walg-pgp.pub
require_archive archive-pgp

echo "backup S3 TLS env: ok"
