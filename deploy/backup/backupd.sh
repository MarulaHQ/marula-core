#!/bin/sh
# Marula backup runner — nightly loop.
#   BACKUP_AT  cron-ish spec in "HH:MM" (default 03:00 UTC)
#   WAL env file present  -> WAL-G continuous backup (PITR-capable)
#   RESTIC env file present -> restic snapshot over restic-unset-specified sources
#   BACKUP_VERIFY=0 -> skip the archive-integrity reads (default: verify)
#   BACKUP_RUN_ONCE=1 -> run a single pass and exit, instead of scheduling
#   DRILL_EVERY_DAYS=N -> rehearse the restore every N days (default 7; 0 = off)
#   WALG_RETENTION_DRY_RUN=1 -> list what retention would delete, delete nothing
#
# The connection is libpq's: PGHOST, PGPORT, PGUSER, PGDATABASE, PGPASSWORD (or
# PGPASSFILE). Every tool below — pg_dump, psql, wal-g — reads those names, so
# this script exports the defaults once rather than keeping a private copy that
# can drift. That is exactly how the old PG_USER spelling failed: wal-g read
# PGUSER, this runner set PG_USER, and the two halves of one pass could address
# different roles. Transport TLS is the same contract: `MARULA_POSTGRES_SSL=on`
# exports PGSSLMODE and PGSSLROOTCERT once, and every tool in the pass inherits
# them; `MARULA_S3_SSL=on` defaults each tool's CA to the bundle for the shipped
# Garage destination when no explicit CA is set. WAL-G also refuses to ship a
# base backup or WAL without encryption at rest (libsodium, CSE KMS or SSE).
#
# Every layer records its own outcome instead of continuing quietly, and a pass
# with any failed layer does not advance the stamp the worker's backup-age gauge
# reads — so a broken backup shows up as a growing age, not as a fresh success.
# The drill is the second half of the same claim: nightly backup is not evidence,
# a restored backup is.
# Value: schedule is naive UTC — container restarts don't lose the schedule
# (the loop is `wait until next date`, not `sleep`).
#
# Integrity, in three places:
#   * the logical dump gets a `.sha256` sidecar written next to it and read back
#     on the same pass. restore.sh refuses a dump without one, so truncation or
#     bit-rot fails the restore instead of producing a partial database.
#   * wal-g verifies data page checksums during `backup-push --verify`. That
#     only detects corruption when the cluster runs with data_checksums on
#     (PostgreSQL 18 initialises with it on); otherwise wal-g disables the
#     check, and this script says so rather than logging a green pass.
#   * `wal-verify integrity` proves the WAL archive behind the fresh base
#     backup is contiguous, which is what makes point-in-time recovery
#     possible. It prints FAILURE and still exits 0, so the status line is the
#     signal here — see verify_wal_archive().
set -ue
BACKUP_AT="${BACKUP_AT:-03:00}"
# One connection, shared by every tool. Exporting matters as much as
# defaulting: wal-g is a separate binary and sees only the environment.
PGHOST="${PGHOST:-postgres}"; export PGHOST
PGPORT="${PGPORT:-5432}"; export PGPORT
PGUSER="${PGUSER:-marula}"; export PGUSER
PGDATABASE="${PGDATABASE:-marula}"; export PGDATABASE
# Transport TLS follows the server's switch. Forced, not defaulted: a stale
# PGSSLMODE=prefer in the operator's env file would otherwise let a TLS install
# fall back to plaintext on the one client that runs unattended, and the pass
# would still report success. With the switch off these stay unset and the same
# tools connect as before. The CA is the volume mounted by the compose backup
# service; the leaf names `postgres` on the network and `localhost` on the
# published port.
if [ "${MARULA_POSTGRES_SSL:-off}" = "on" ]; then
  PGSSLMODE=verify-full; export PGSSLMODE
  PGSSLROOTCERT=/etc/marula/tls/ca.crt; export PGSSLROOTCERT
fi
PGDUMPS_DIR="${PGDUMPS_DIR:-/pgdumps}"

until_next_run() {
  now=$(date +%s)
  h=$(printf '%s' "$BACKUP_AT" | cut -d: -f1)
  m=$(printf '%s' "$BACKUP_AT" | cut -d: -f2)
  tod=$(date -d "$h:$m" +%s 2>/dev/null || date -j -f "%H:%M" "$BACKUP_AT" +%s 2>/dev/null)
  [ "$tod" -le "$now" ] && tod=$((tod + 86400))
  echo $((tod - now))
}

log() { echo "[backup $(date -u +%FT%TZ)] $*"; }
# S3 transport TLS follows the stack switch. The shipped Garage destination
# tracks the listener in both directions: with MARULA_S3_SSL=on the runner
# rewrites http://garage:3900 to https://garage:3900 (same bucket/path) and
# defaults the tool's CA to the internal bundle; with the switch off it
# rewrites the https form back to plaintext. WAL-G and restic take separate CA
# settings, and the bundle carries public roots followed by the internal CA so
# a public destination keeps verifying beside Garage. A custom endpoint
# outside garage:3900 keeps its URL and its CA settings exactly as written: a
# custom private CA stays in place, and an unset CA is left unset so the tool's
# default trust applies. A CA the operator set for Garage is kept too; only an
# unset or empty value takes the shipped bundle.
if [ "${MARULA_S3_SSL:-off}" = "on" ]; then
  case "${WALG_S3_ENDPOINT:-}" in
    http://garage:3900|http://garage:3900/|https://garage:3900|https://garage:3900/)
      case "${WALG_S3_ENDPOINT:-}" in
        http://garage:3900|http://garage:3900/)
          WALG_S3_ENDPOINT=https://garage:3900
          export WALG_S3_ENDPOINT
          ;;
      esac
      if [ -z "${WALG_S3_CA_CERT_FILE:-}" ]; then
        WALG_S3_CA_CERT_FILE=/etc/marula/tls/bundle.crt
        export WALG_S3_CA_CERT_FILE
      fi
      ;;
  esac
  case "${RESTIC_REPOSITORY:-}" in
    s3:http://garage:3900/*|s3:https://garage:3900/*)
      case "${RESTIC_REPOSITORY:-}" in
        s3:http://garage:3900/*)
          RESTIC_REPOSITORY="s3:https://garage:3900/${RESTIC_REPOSITORY#s3:http://garage:3900/}"
          export RESTIC_REPOSITORY
          ;;
      esac
      if [ -z "${RESTIC_CACERT:-}" ]; then
        RESTIC_CACERT=/etc/marula/tls/bundle.crt
        export RESTIC_CACERT
      fi
      ;;
  esac
else
  case "${WALG_S3_ENDPOINT:-}" in
    https://garage:3900|https://garage:3900/)
      WALG_S3_ENDPOINT=http://garage:3900
      export WALG_S3_ENDPOINT
      ;;
  esac
  case "${RESTIC_REPOSITORY:-}" in
    s3:https://garage:3900/*)
      RESTIC_REPOSITORY="s3:http://garage:3900/${RESTIC_REPOSITORY#s3:https://garage:3900/}"
      export RESTIC_REPOSITORY
      ;;
  esac
fi

BACKUP_VERIFY="${BACKUP_VERIFY:-1}"
DRILL_EVERY_DAYS="${DRILL_EVERY_DAYS:-7}"
BACKUP_SCRIPTS_DIR="${BACKUP_SCRIPTS_DIR:-/opt/backup}"
DRILL_STAMP_FILE="${DRILL_STAMP_FILE:-${PGDUMPS_DIR:-/pgdumps}/.last_drill_epoch}"

# Variables a layer cannot run without, each named on its own line so an
# operator does not have to know which variable belongs to which tool.
require_vars() {
  _missing=""
  for _name in "$@"; do
    eval "_value=\${$_name:-}"
    [ -n "$_value" ] || _missing="$_missing $_name"
  done
  if [ -n "$_missing" ]; then
    log "ERROR: required variable(s) not set:$_missing"
    return 1
  fi
  return 0
}

# One cheap query before a pass begins. Without it, a missing PGPASSWORD shows
# up as `pg_dump: error: connection ... password authentication failed` buried
# in a nightly log, or (worse) as pg_dump writing nothing while the pass still
# looks like it ran. The message names the variable that fixes it, and the
# check costs one round trip per pass.
database_connection_ok() {
  if _err=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$PGDATABASE" \
    -tAc "select 1" 2>&1); then
    return 0
  fi
  log "ERROR: cannot connect to $PGUSER@$PGHOST:$PGPORT/$PGDATABASE: $(printf '%s\n' "$_err" | head -3)"
  log "       Set PGPASSWORD or PGPASSFILE (or a passwordless pg_hba rule)."
  log "       The compose backup slot takes them from deploy/backup/wal-g.env."
  return 1
}

# WAL-G needs something to authenticate to the destination with. Static keys
# are the shipped shape; a credentials file and a cloud instance profile are
# the two honest alternatives. A missing credential fails the layer here, by
# name, instead of surfacing as a storage error from inside wal-g.
walg_credentials_ok() {
  if [ -n "${AWS_ACCESS_KEY_ID:-}" ] && [ -n "${AWS_SECRET_ACCESS_KEY:-}" ]; then
    return 0
  fi
  if [ -n "${AWS_SHARED_CREDENTIALS_FILE:-}" ]; then
    if [ -r "$AWS_SHARED_CREDENTIALS_FILE" ]; then
      return 0
    fi
    log "ERROR: AWS_SHARED_CREDENTIALS_FILE=$AWS_SHARED_CREDENTIALS_FILE is not readable"
    return 1
  fi
  if [ "${WALG_USE_IAM_ROLE:-0}" = "1" ]; then
    return 0
  fi
  log "ERROR: no WAL-G destination credentials: set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY"
  log "       (or AWS_SHARED_CREDENTIALS_FILE, or WALG_USE_IAM_ROLE=1 on a cloud instance profile)."
  log "       deploy/backup/wal-g.env is ignored and must never be committed; supply them there."
  return 1
}

# WAL-G encrypts backups and WAL at rest before anything leaves the database:
# either client-side with WALG_LIBSODIUM_KEY / WALG_LIBSODIUM_KEY_PATH (optionally
# WALG_LIBSODIUM_KEY_TRANSFORM=base64|hex), WALG_PGP_KEY / WALG_PGP_KEY_PATH
# (OpenPGP), or WALG_CSE_KMS_ID, or server-side
# with WALG_S3_SSE=AES256 / aws:kms (WALG_S3_SSE_KMS_ID names the KMS key).
# Restic encrypts natively with RESTIC_PASSWORD. A missing WAL-G encryption
# setting fails the WAL-G layer before wal-g can ship plaintext.
walg_encryption_ok() {
  if [ -n "${WALG_LIBSODIUM_KEY:-}" ] || [ -n "${WALG_LIBSODIUM_KEY_PATH:-}" ] \
    || [ -n "${WALG_PGP_KEY:-}" ] || [ -n "${WALG_PGP_KEY_PATH:-}" ]; then
    return 0
  fi
  if [ -n "${WALG_CSE_KMS_ID:-}" ]; then
    return 0
  fi
  case "${WALG_S3_SSE:-}" in
    AES256|aws:kms|aws:kms:dsse)
      return 0
      ;;
  esac
  log "ERROR: no WAL-G encryption at rest configured: set WALG_LIBSODIUM_KEY"
  log "       (or WALG_LIBSODIUM_KEY_PATH, WALG_PGP_KEY, WALG_PGP_KEY_PATH,"
  log "       WALG_CSE_KMS_ID, or WALG_S3_SSE=AES256/aws:kms)."
  log "       WAL-G will not ship unencrypted backups or WAL; supply the setting in wal-g.env."
  return 1
}

restic_credentials_ok() {
  require_vars RESTIC_REPOSITORY || return 1
  if [ -z "${RESTIC_PASSWORD:-}" ] && [ -z "${RESTIC_PASSWORD_FILE:-}" ]; then
    log "ERROR: restic has no passphrase: set RESTIC_PASSWORD or RESTIC_PASSWORD_FILE"
    return 1
  fi
  if [ -n "${RESTIC_PASSWORD_FILE:-}" ] && [ ! -r "$RESTIC_PASSWORD_FILE" ]; then
    log "ERROR: RESTIC_PASSWORD_FILE=$RESTIC_PASSWORD_FILE is not readable"
    return 1
  fi
  return 0
}

# Writes the SHA-256 sidecar next to an archive, from the bytes on disk, after
# the archive has been renamed into place. The sidecar is a plain `sha256sum`
# line, so an operator can re-check it by hand; restore.sh compares the digest
# rather than the recorded filename, so a dump verified from a different mount
# path still checks out.
write_checksum() {
  _file="$1"
  if sha256sum "$_file" > "$_file.sha256.partial" && mv "$_file.sha256.partial" "$_file.sha256"; then
    log "checksum: wrote $(cut -d' ' -f1 "$_file.sha256") for $(basename "$_file")"
    return 0
  fi
  log "ERROR: could not write the checksum sidecar for $_file"
  rm -f "$_file.sha256.partial"
  return 1
}

verify_checksum() {
  _file="$1"
  if [ "$BACKUP_VERIFY" != "1" ]; then
    log "checksum verify skipped (BACKUP_VERIFY=0)"
    return 0
  fi
  if [ ! -f "$_file.sha256" ]; then
    log "ERROR: no checksum sidecar for $_file — the archive's integrity is unproven"
    return 1
  fi
  _expected=$(cut -d' ' -f1 "$_file.sha256" 2>/dev/null)
  _actual=$(sha256sum "$_file" | cut -d' ' -f1)
  if [ -n "$_expected" ] && [ "$_expected" = "$_actual" ]; then
    log "checksum: sha256 matches ($_actual)"
    return 0
  fi
  log "ERROR: checksum mismatch for $_file (sidecar ${_expected:-none}, archive $_actual)"
  return 1
}

# `--verify` degrades to a warning when the cluster has data checksums off:
# wal-g turns the check off rather than pretend. Say so once per pass, because
# a silent no-op is the failure mode worth avoiding.
warn_if_page_checksums_off() {
  _dc=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$PGDATABASE" \
    -tAc "SHOW data_checksums" 2>/dev/null || echo unknown)
  case "$_dc" in
    on) log "data_checksums=on: wal-g --verify can detect corrupt pages" ;;
    *) log "WARNING: data_checksums=$_dc — wal-g --verify cannot detect corrupt pages (initdb --data-checksums; PostgreSQL 18 defaults it on)" ;;
  esac
}

# The WAL archive is the half of a PITR claim no base backup proves on its own.
# `wal-verify` prints FAILURE and still exits 0, so the status line is the
# signal; WARNING means delayed or in-flight segments, which is normal on a live
# cluster and is not a failed pass.
verify_wal_archive() {
  if [ "${WALG_SKIP_WAL_VERIFY:-0}" = "1" ]; then
    log "wal-verify skipped (WALG_SKIP_WAL_VERIFY=1)"
    return 0
  fi
  log "wal-verify integrity"
  if ! _out=$(wal-g wal-verify integrity 2>&1); then
    log "ERROR: wal-g wal-verify could not run: $(printf '%s\n' "$_out" | head -5)"
    return 1
  fi
  case "$_out" in
    *"integrity check status: OK"*)
      log "wal-verify: integrity OK"
      return 0
      ;;
    *"integrity check status: WARNING"*)
      log "wal-verify: integrity WARNING (delayed or in-flight segments)"
      return 0
      ;;
    *"integrity check status: FAILURE"*)
      log "ERROR: wal-verify: WAL segments are missing — point-in-time recovery is not possible"
      return 1
      ;;
    *)
      log "ERROR: wal-verify produced no status line: $(printf '%s\n' "$_out" | head -5)"
      return 1
      ;;
  esac
}

# Reads the archive back with pg_restore's table-of-contents walker.
#
# Why this and not "the file exists": pg_dump exits 0 on a truncated write more
# often than anyone expects (a full disk mid-stream, an OOM kill of the child
# with the parent still reporting wait status). `pg_restore --list` parses the
# whole archive header and every TOC entry, which is the cheapest read that
# proves the artifact is an archive at all. It is not a restore — that is the
# drill's job — and the doc says so.
verify_dump() {
  _dump="$1"
  if [ "$BACKUP_VERIFY" != "1" ]; then
    log "verify skipped (BACKUP_VERIFY=0)"
    return 0
  fi
  if pg_restore --list "$_dump" >/dev/null 2>&1; then
    log "verify: pg_restore reads the archive ($(du -h "$_dump" 2>/dev/null | cut -f1))"
    return 0
  fi
  log "ERROR: pg_dump produced an archive pg_restore cannot read: $_dump"
  return 1
}

# Rehearses the restore on a cadence, in this container, with no operator.
#
# A drill failure does NOT poison the backup stamp: the backup may be perfect and
# the drill may have failed for its own reason (no scratch space, a lock), and
# conflating the two would send an operator to the wrong problem. The drill keeps
# its own evidence in `ops.backup_drill_runs` (deploy/backup/drill.sh writes
# one row per run, with the duration the written RTO is checked against).
maybe_drill() {
  case "$DRILL_EVERY_DAYS" in
    ''|*[!0-9]*)
      log "ERROR: DRILL_EVERY_DAYS=$DRILL_EVERY_DAYS is not a number; drill skipped"
      return 0
      ;;
  esac
  if [ "$DRILL_EVERY_DAYS" -eq 0 ]; then
    log "drill disabled (DRILL_EVERY_DAYS=0)"
    return 0
  fi
  _now=$(date +%s)
  _last=0
  if [ -f "$DRILL_STAMP_FILE" ]; then
    _last=$(cat "$DRILL_STAMP_FILE" 2>/dev/null || echo 0)
    case "$_last" in ''|*[!0-9]*) _last=0 ;; esac
  fi
  if [ $((_now - _last)) -lt $((DRILL_EVERY_DAYS * 86400)) ]; then
    log "drill not due (last run $(( (_now - _last) / 3600 ))h ago)"
    return 0
  fi
  log "restore drill starting"
  if sh "$BACKUP_SCRIPTS_DIR/drill.sh"; then
    if date -u +%s > "$DRILL_STAMP_FILE" 2>/dev/null; then
      log "restore drill passed; stamp written"
    else
      log "WARNING: drill passed but $DRILL_STAMP_FILE could not be written"
    fi
  else
    log "ERROR: restore drill FAILED — this pass has not been proven restorable"
    log "       see ops.backup_drill_runs where outcome = 'failed'"
  fi
}

# Freshness stamp for the worker's backup-age gauge (the private build tracker R7a).
#
# One line, UNIX epoch seconds — what `date +%s` prints — written ONLY after a
# pass in which no layer reported an error. It is the only breadcrumb this
# container can leave for a Rust process: there is no OTLP exporter in this
# image and no shared table for it, so the file is the interface. The worker
# reads it when MARULA_BACKUP_STAMP_PATH points here.
BACKUP_STAMP_FILE="${BACKUP_STAMP_FILE:-${PGDUMPS_DIR:-/pgdumps}/.last_success_epoch}"

write_stamp() {
  _dir=$(dirname "$BACKUP_STAMP_FILE")
  if mkdir -p "$_dir" 2>/dev/null && date -u +%s > "$BACKUP_STAMP_FILE"; then
    log "stamp written: $BACKUP_STAMP_FILE"
  else
    log "ERROR: could not write backup stamp $BACKUP_STAMP_FILE"
  fi
}

# Retention, and why this runs with --confirm.
#
# `wal-g delete` is a DRY RUN unless --confirm is passed. The runner used to
# call it bare, so every nightly pass listed the same backups and deleted
# none: on a long-lived deployment the destination fills and the first
# backup-push that cannot write is the outage. Retention now culls, and the
# rehearsal is a switch an operator sets on purpose (WALG_RETENTION_DRY_RUN=1)
# rather than the shape of the command.
#
# --use-sentinel-time sorts by backup start time instead of by timeline and
# segment name. After a major-version upgrade the cluster timeline resets, and
# name ordering can then keep old backups and delete the newest ones (wal-g
# issue #636). Where a backup carries no sentinel, wal-g falls back to the name
# ordering this command used to have.
retention_cull() {
  case "$WALG_RETAIN_FULL" in
    ''|*[!0-9]*)
      log "ERROR: WALG_RETAIN_FULL=$WALG_RETAIN_FULL is not a number; retention skipped"
      return 1
      ;;
  esac
  if [ "${WALG_RETENTION_DRY_RUN:-0}" = "1" ]; then
    log "retention DRY RUN: wal-g delete retain FULL $WALG_RETAIN_FULL (no --confirm; nothing is deleted)"
    if ! wal-g delete retain FULL "$WALG_RETAIN_FULL" --use-sentinel-time; then
      log "ERROR: retention dry run failed (list of deletable backups unavailable)"
      return 1
    fi
    log "retention dry run complete; unset WALG_RETENTION_DRY_RUN to cull"
    return 0
  fi
  log "retention: wal-g delete retain FULL $WALG_RETAIN_FULL --confirm"
  if ! wal-g delete retain FULL "$WALG_RETAIN_FULL" --use-sentinel-time --confirm; then
    log "ERROR: wal-g delete retain FULL $WALG_RETAIN_FULL --confirm failed"
    return 1
  fi
}

run_once() {
  log "backup pass starting"
  failed=0
  if ! database_connection_ok; then
    # Return 0 so `set -e` cannot kill the schedule loop; `failed` is what
    # BACKUP_RUN_ONCE=1 exits with and what keeps the stamp unwritten.
    failed=1
    log "backup pass finished with errors; stamp NOT advanced"
    log "backup pass done"
    return 0
  fi
  # PG dump layer: WAL-G when PITR is configured, else a nightly logical dump.
  if [ -n "${WALG_S3_PREFIX:-}" ]; then
    if ! walg_credentials_ok; then
      log "ERROR: wal-g layer skipped — the backup destination cannot be authenticated"
      failed=1
    elif ! walg_encryption_ok; then
      log "ERROR: wal-g layer skipped — backups would be unencrypted"
      failed=1
    else
      log "wal-g backup-push --verify (data page checksums)"
      warn_if_page_checksums_off
      if ! wal-g backup-push --verify; then log "ERROR: wal-g backup-push failed"; failed=1; fi
      # The WAL listing is the expensive read, so it has its own switch on top
      # of BACKUP_VERIFY; both are documented in the header.
      if [ "$failed" -eq 0 ]; then
        if [ "$BACKUP_VERIFY" = "1" ]; then
          if ! verify_wal_archive; then failed=1; fi
        else
          log "wal-verify skipped (BACKUP_VERIFY=0)"
        fi
      fi
      # Retention: cull stale full backups when configured (env template ships 4).
      # It runs even after a failed push: a destination that is full makes the
      # next push fail too, so refusing to cull because this one failed keeps
      # the deployment stuck.
      if [ -n "${WALG_RETAIN_FULL:-}" ]; then
        if ! retention_cull; then failed=1; fi
      fi
    fi
  else
    mkdir -p "${PGDUMPS_DIR:-/pgdumps}"
    log "pg_dump nightly"
    _dump="${PGDUMPS_DIR:-/pgdumps}/marula_$(date -u +%Y%m%d).dump"
    # Record the recovery point from the database clock at the start of the
    # dump. A Postgres restore does not roll back the retained Valkey stream;
    # the worker uses this value (via marula:restore:cutoff) to remove only
    # stream entries newer than the restored database. The dump transaction's
    # snapshot can begin a moment after this reading, so the worker also keeps
    # any newer entry whose outbox row is present in the restored database.
    _created_at=""
    if ! _created_at=$(psql -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" -d "$PGDATABASE" \
      -tAc "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')" \
      2>/dev/null); then
      _created_at=""
    fi
    # Dump to a staging name and rename on success: a half-written archive must
    # never sit at the name the drill picks as "the newest backup".
    if pg_dump -h "$PGHOST" -p "$PGPORT" -U "$PGUSER" \
      -Fc "$PGDATABASE" -f "$_dump.partial"; then
      # `set -e` would abort the whole runner on a failed rename, and the loop
      # is what keeps the schedule; a failed layer is recorded instead.
      if mv "$_dump.partial" "$_dump"; then
        # Replacing today's dump invalidates its previous recovery-point
        # sidecar. Remove the old one before writing the new value so a failed
        # clock read cannot leave last pass's timestamp beside this archive.
        rm -f "$_dump.created_at" "$_dump.created_at.partial"
        if [ -n "$_created_at" ]; then
          if printf '%s\n' "$_created_at" > "$_dump.created_at.partial" \
            && mv "$_dump.created_at.partial" "$_dump.created_at"; then
            log "recovery point recorded: $_created_at"
          else
            rm -f "$_dump.created_at.partial"
            log "WARNING: could not write $_dump.created_at; record the dump start time yourself for stream reconciliation"
          fi
        else
          log "WARNING: could not read the database clock for $_dump.created_at; record the dump start time yourself for stream reconciliation"
        fi
        # Checksum first: it reads the bytes that will be restored, and
        # pg_restore --list cannot see a truncated tail the way a digest can.
        if ! write_checksum "$_dump"; then failed=1; fi
        if ! verify_checksum "$_dump"; then failed=1; fi
        if ! verify_dump "$_dump"; then failed=1; fi
      else
        log "ERROR: could not rename $_dump.partial into place"
        failed=1
      fi
    else
      log "ERROR: pg_dump failed"
      rm -f "$_dump.partial"
      failed=1
    fi
  fi
  # restic layer: snapshot the object store (LocalFsStore dir or garage data) + dumps
  if [ -n "${RESTIC_REPOSITORY:-}" ]; then
    if restic_credentials_ok; then
      log "restic backup of ${BACKUP_SOURCES:-}"
      # shellcheck disable=SC2086 # BACKUP_SOURCES is an intentional word list
      if ! restic backup ${BACKUP_SOURCES:-}; then log "ERROR: restic backup failed"; failed=1; fi
      if ! restic forget --keep-daily "${RESTIC_KEEP_DAILY:-7}" --keep-weekly "${RESTIC_KEEP_WEEKLY:-4}" --prune; then
        log "ERROR: restic forget/prune failed"
        failed=1
      fi
    else
      log "ERROR: restic layer skipped — the repository or its passphrase is missing"
      failed=1
    fi
  fi
  # A stamp is a claim that a restore is possible. A pass with any failed
  # layer makes no such claim, so the previous stamp keeps its age and the
  # gauge reports the real gap instead of a fresh one.
  if [ "$failed" -eq 0 ]; then
    write_stamp
    maybe_drill
  else
    log "backup pass finished with errors; stamp NOT advanced"
  fi
  log "backup pass done"
}

if [ "${BACKUP_RUN_ONCE:-0}" = "1" ]; then
  run_once
  exit "$failed"
fi

while true; do
  sleep "$(until_next_run)"
  run_once
done
