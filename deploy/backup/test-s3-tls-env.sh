#!/usr/bin/env bash
# Exercises backupd.sh's S3 TLS environment without Docker, restic or wal-g:
# with MARULA_S3_SSL=on it exports the internal CA bundle to WALG_S3_CA_CERT_FILE
# and RESTIC_CACERT, and with the switch off it exports neither so a checkout
# and the test stack keep using plaintext http://garage:3900.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BACKUP_SH="$ROOT/deploy/backup/backupd.sh"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/marula-backup-s3-tls.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

mkdir -p "$WORK/bin" "$WORK/dumps"
# A psql stub that answers the one preflight query, and a wal-g stub that
# records the environment it received; nothing here touches a database or a
# bucket.
cat > "$WORK/bin/psql" <<'EOF'
#!/bin/sh
printf '%s\n' 1
EOF
cat > "$WORK/bin/wal-g" <<'EOF'
#!/bin/sh
env | grep -E '^(WALG_S3_CA_CERT_FILE|WALG_S3_ENDPOINT|RESTIC_CACERT|RESTIC_REPOSITORY|PGSSLMODE|PGSSLROOTCERT)=' \
  | sort > "$ENV_DUMP"
case "$1 $2" in
  "wal-verify integrity") printf '%s\n' '[wal-verify] integrity check status: OK' ;;
esac
exit 0
EOF
cat > "$WORK/bin/restic" <<'EOF'
#!/bin/sh
env | grep -E '^(WALG_S3_CA_CERT_FILE|WALG_S3_ENDPOINT|RESTIC_CACERT|RESTIC_REPOSITORY|PGSSLMODE|PGSSLROOTCERT)=' \
  | sort > "$ENV_DUMP"
exit 0
EOF
chmod 0755 "$WORK/bin/psql" "$WORK/bin/wal-g" "$WORK/bin/restic"

run_pass() {
  label="$1"
  shift
  : > "$WORK/$label.env"
  env PATH="$WORK/bin:$PATH" \
    BACKUP_RUN_ONCE=1 \
    BACKUP_STAMP_FILE="$WORK/$label.stamp" \
    PGDUMPS_DIR="$WORK/dumps" \
    DRILL_EVERY_DAYS=0 \
    WALG_S3_PREFIX=s3://check/pg \
    AWS_ACCESS_KEY_ID=check-access \
    AWS_SECRET_ACCESS_KEY=check-secret \
    RESTIC_PASSWORD=check-pass \
    ENV_DUMP="$WORK/$label.env" \
    "$@" sh "$BACKUP_SH" > "$WORK/$label.log" 2>&1
}

echo "== switch off: no S3 CA variables are exported and the https default follows the http listener"
if ! run_pass off MARULA_S3_SSL=off \
  WALG_S3_ENDPOINT=https://garage:3900 \
  RESTIC_REPOSITORY=s3:https://garage:3900/marula-backups; then
  fail "the switch-off pass failed: $(cat "$WORK/off.log")"
fi
if grep -q 'WALG_S3_CA_CERT_FILE\|RESTIC_CACERT' "$WORK/off.env"; then
  fail "the switch off exported an S3 CA variable: $(cat "$WORK/off.env")"
fi
grep -qx 'WALG_S3_ENDPOINT=http://garage:3900' "$WORK/off.env" ||
  fail "the switch off left the https endpoint: $(cat "$WORK/off.env")"
grep -qx 'RESTIC_REPOSITORY=s3:http://garage:3900/marula-backups' "$WORK/off.env" ||
  fail "the switch off left the https repository: $(cat "$WORK/off.env")"
grep -q 'wal-g backup-push' "$WORK/off.log" || fail "the WAL-G layer did not run"

echo "== switch on: both tools get the internal bundle and the https garage endpoint"
if ! run_pass on MARULA_S3_SSL=on \
  WALG_S3_ENDPOINT=http://garage:3900 \
  RESTIC_REPOSITORY=s3:http://garage:3900/marula-backups; then
  fail "the switch-on pass failed: $(cat "$WORK/on.log")"
fi
grep -qx 'WALG_S3_CA_CERT_FILE=/etc/marula/tls/bundle.crt' "$WORK/on.env" ||
  fail "WAL-G did not receive the bundle: $(cat "$WORK/on.env")"
grep -qx 'RESTIC_CACERT=/etc/marula/tls/bundle.crt' "$WORK/on.env" ||
  fail "restic did not receive the bundle: $(cat "$WORK/on.env")"
grep -qx 'WALG_S3_ENDPOINT=https://garage:3900' "$WORK/on.env" ||
  fail "the switch on left the http endpoint: $(cat "$WORK/on.env")"
grep -qx 'RESTIC_REPOSITORY=s3:https://garage:3900/marula-backups' "$WORK/on.env" ||
  fail "the switch on left the http repository: $(cat "$WORK/on.env")"

echo "== custom destinations are left untouched"
if ! run_pass custom MARULA_S3_SSL=on \
  WALG_S3_ENDPOINT=https://r2.example.invalid/bucket \
  RESTIC_REPOSITORY=s3:https://r2.example.invalid/bucket; then
  fail "the custom pass failed: $(cat "$WORK/custom.log")"
fi
grep -qx 'WALG_S3_ENDPOINT=https://r2.example.invalid/bucket' "$WORK/custom.env" ||
  fail "the custom WAL-G endpoint was rewritten: $(cat "$WORK/custom.env")"
grep -qx 'RESTIC_REPOSITORY=s3:https://r2.example.invalid/bucket' "$WORK/custom.env" ||
  fail "the custom restic repository was rewritten: $(cat "$WORK/custom.env")"

echo "backup S3 TLS env: ok"
