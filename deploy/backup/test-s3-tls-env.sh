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
env | grep -E '^(WALG_S3_CA_CERT_FILE|RESTIC_CACERT|PGSSLMODE|PGSSLROOTCERT)=' \
  | sort > "$ENV_DUMP"
case "$1 $2" in
  "wal-verify integrity") printf '%s\n' '[wal-verify] integrity check status: OK' ;;
esac
exit 0
EOF
chmod 0755 "$WORK/bin/psql" "$WORK/bin/wal-g"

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
    ENV_DUMP="$WORK/$label.env" \
    "$@" sh "$BACKUP_SH" > "$WORK/$label.log" 2>&1
}

echo "== switch off: no S3 CA variables are exported"
if ! run_pass off MARULA_S3_SSL=off; then
  fail "the switch-off pass failed: $(cat "$WORK/off.log")"
fi
if grep -q 'WALG_S3_CA_CERT_FILE\|RESTIC_CACERT' "$WORK/off.env"; then
  fail "the switch off exported an S3 CA variable: $(cat "$WORK/off.env")"
fi
grep -q 'wal-g backup-push' "$WORK/off.log" || fail "the WAL-G layer did not run"

echo "== switch on: both tools get the internal bundle"
if ! run_pass on MARULA_S3_SSL=on; then
  fail "the switch-on pass failed: $(cat "$WORK/on.log")"
fi
grep -qx 'WALG_S3_CA_CERT_FILE=/etc/marula/tls/bundle.crt' "$WORK/on.env" ||
  fail "WAL-G did not receive the bundle: $(cat "$WORK/on.env")"
grep -qx 'RESTIC_CACERT=/etc/marula/tls/bundle.crt' "$WORK/on.env" ||
  fail "restic did not receive the bundle: $(cat "$WORK/on.env")"

echo "backup S3 TLS env: ok"
