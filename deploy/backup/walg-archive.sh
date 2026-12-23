#!/bin/sh
# WAL archiver wrapper for the PITR override: normalize the shipped Garage
# destination and its trust defaults, then run `wal-g wal-push`.
#
# The Postgres container receives MARULA_S3_SSL and WALG_S3_ENDPOINT once at
# create. With the switch on, a shipped http://garage:3900 endpoint is
# rewritten to https://garage:3900 and an unset WALG_S3_CA_CERT_FILE defaults to
# the internal bundle. With the switch off, the shipped https form is rewritten
# back to http. A custom endpoint or an explicit CA path is kept whole; an
# unset CA for a custom endpoint stays unset so WAL-G's default trust applies.
set -eu

endpoint="${WALG_S3_ENDPOINT:-}"
case "$endpoint" in
  http://garage:3900|http://garage:3900/|https://garage:3900|https://garage:3900/)
    garage_endpoint=1
    ;;
  *)
    garage_endpoint=0
    ;;
esac

if [ "${MARULA_S3_SSL:-off}" = "on" ]; then
  if [ "$garage_endpoint" = "1" ]; then
    case "$endpoint" in
      http://garage:3900|http://garage:3900/)
        WALG_S3_ENDPOINT=https://garage:3900
        export WALG_S3_ENDPOINT
        ;;
    esac
    if [ -z "${WALG_S3_CA_CERT_FILE:-}" ]; then
      WALG_S3_CA_CERT_FILE=/etc/marula/tls/bundle.crt
      export WALG_S3_CA_CERT_FILE
    fi
  fi
else
  case "$endpoint" in
    https://garage:3900|https://garage:3900/)
      WALG_S3_ENDPOINT=http://garage:3900
      export WALG_S3_ENDPOINT
      ;;
  esac
fi

if [ -f /pgarch/skip ]; then
  exit 1
fi

if [ -z "${WALG_LIBSODIUM_KEY:-}" ] && [ -z "${WALG_LIBSODIUM_KEY_PATH:-}" ] \
  && [ -z "${WALG_PGP_KEY:-}" ] && [ -z "${WALG_PGP_KEY_PATH:-}" ] \
  && [ -z "${WALG_CSE_KMS_ID:-}" ]; then
  case "${WALG_S3_SSE:-}" in
    AES256|aws:kms|aws:kms:dsse) ;;
    *)
      echo "walg-archive: no WAL-G encryption at rest configured; refusing to ship plaintext WAL (set WALG_LIBSODIUM_KEY, WALG_LIBSODIUM_KEY_PATH, WALG_PGP_KEY, WALG_PGP_KEY_PATH, WALG_CSE_KMS_ID or WALG_S3_SSE)" >&2
      exit 1
      ;;
  esac
fi

exec wal-g wal-push "$1"
