#!/usr/bin/env bash
# Synthetic verified-handshake probes for every enabled internal transport TLS
# link. Runs inside the Compose network from the migrate image (which already
# carries the `marula` CLI), so it reaches the Compose service names and the
# shared postgres-tls volume that holds the internal CA.
#
# Each probe uses the real process TLS provider, verifies the SNI name,
# runs the link's preamble (Postgres SSLRequest, SMTP STARTTLS, or a bare
# handshake) and requires the hybrid X25519MLKEM768 group. Internal links trust
# /etc/marula/tls/ca.crt; SMTP uses SMTP_TLS_CA when configured.
# It sends no credentials: no database user, Redis AUTH, S3 key or SMTP login.
#
# Usage:
#   deploy/tls/check-links.sh [--env-file marula.env] [--compose-file deploy/docker-compose.yml]
#                             [--project marula] [--link NAME] [--timeout SECS] [--json]
#
# `--link` probes one inventory link (postgres, pgbouncer, valkey, garage,
# core-api, worker, ollama, otel-collector, smtp); without it every link that
# the install's switches enable is probed, with SMTP included only when
# SMTP_TLS_MODE is starttls or implicit.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

ENV_FILE="${MARULA_ENV_FILE:-marula.env}"
COMPOSE_FILE="${MARULA_COMPOSE_FILE:-deploy/docker-compose.yml}"
PROJECT="${MARULA_COMPOSE_PROJECT:-marula}"
TIMEOUT_SECS=5
LINK=""
JSON=0
PROBE_ARGS=()

usage() {
  cat <<'USAGE'
Probe every enabled internal transport TLS link with a verified handshake.

Usage:
  deploy/tls/check-links.sh [--env-file marula.env] [--compose-file deploy/docker-compose.yml]
                            [--project marula] [--link NAME] [--timeout SECS] [--json]

--link probes one link: postgres, pgbouncer, valkey, garage, core-api, worker,
ollama, otel-collector or smtp. Without it every link the install's switches
enable is probed; SMTP is included only when SMTP_TLS_MODE is starttls or
implicit. Probes run in the migrate image on the Compose network, trust
/etc/marula/tls/ca.crt for internal links (SMTP uses SMTP_TLS_CA when set),
verify the SNI name and require X25519MLKEM768. They send no credentials.
USAGE
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --env-file)
      [ "$#" -ge 2 ] || { echo "FAIL: --env-file needs a path" >&2; exit 2; }
      ENV_FILE="$2"
      shift 2
      ;;
    --compose-file)
      [ "$#" -ge 2 ] || { echo "FAIL: --compose-file needs a path" >&2; exit 2; }
      COMPOSE_FILE="$2"
      shift 2
      ;;
    --project)
      [ "$#" -ge 2 ] || { echo "FAIL: --project needs a name" >&2; exit 2; }
      PROJECT="$2"
      shift 2
      ;;
    --link)
      [ "$#" -ge 2 ] || { echo "FAIL: --link needs a name" >&2; exit 2; }
      LINK="$2"
      shift 2
      ;;
    --timeout)
      [ "$#" -ge 2 ] || { echo "FAIL: --timeout needs seconds" >&2; exit 2; }
      TIMEOUT_SECS="$2"
      shift 2
      ;;
    --json)
      JSON=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "FAIL: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

[ -f "$ENV_FILE" ] || {
  echo "FAIL: env file $ENV_FILE not found; pass --env-file <install>/marula.env" >&2
  exit 2
}
[ -f "$COMPOSE_FILE" ] || {
  echo "FAIL: compose file $COMPOSE_FILE not found; pass --compose-file deploy/docker-compose.yml" >&2
  exit 2
}
case "$TIMEOUT_SECS" in
  ''|*[!0-9]*)
    echo "FAIL: --timeout must be a positive integer number of seconds" >&2
    exit 2
    ;;
esac

if [ -n "$LINK" ]; then
  PROBE_ARGS=(--link "$LINK")
else
  PROBE_ARGS=(--all)
fi
if [ "$JSON" = 1 ]; then
  PROBE_ARGS+=(--json)
fi

# Ask Compose for the interpolated values it would give the containers, so
# quoted values, inline comments and ${VAR} interpolation match the deployment.
# The env file is never sourced: Compose parses it as data.
RESOLVED_ENV="$(docker compose --project-name "$PROJECT" --env-file "$ENV_FILE" -f "$COMPOSE_FILE" config --environment)" || {
  echo "FAIL: could not resolve $ENV_FILE with $COMPOSE_FILE" >&2
  exit 2
}

env_value() {
  key="$1"
  printf '%s\n' "$RESOLVED_ENV" |
    sed -n "s/^[[:space:]]*${key}=//p" |
    tail -n 1 |
    tr -d '\r'
}

# The compose file defaults each switch to off; pass the env file's value (or
# off when the key is absent) so the CLI selects the same link set the stack
# serves. SMTP follows the compose defaults (mailpit:1025, mode none).
env_or() {
  key="$1"
  fallback="$2"
  value="$(env_value "$key")"
  printf '%s' "${value:-$fallback}"
}

# Whether this install's application URLs dial the bundled pooler service. The
# probe inventory uses this to keep pgbouncer out of --all for unpooled stacks.
pooler_enabled=off
for key in MARULA_APP_DATABASE_URL MARULA_WORKER_APP_DATABASE_URL; do
  url="$(env_value "$key")"
  [ -n "$url" ] || continue
  authority="${url#*://}"
  authority="${authority%%[/?#]*}"
  hostport="${authority##*@}"
  if [ "$hostport" = "pgbouncer:6432" ]; then
    pooler_enabled=on
  fi
done

docker compose \
  --project-name "$PROJECT" \
  --env-file "$ENV_FILE" \
  -f "$COMPOSE_FILE" \
  run --rm --no-deps -T \
  --entrypoint /usr/local/bin/marula \
  -e "MARULA_POSTGRES_SSL=$(env_or MARULA_POSTGRES_SSL off)" \
  -e "MARULA_REDIS_SSL=$(env_or MARULA_REDIS_SSL off)" \
  -e "MARULA_S3_SSL=$(env_or MARULA_S3_SSL off)" \
  -e "MARULA_HTTP_TLS=$(env_or MARULA_HTTP_TLS off)" \
  -e "MARULA_PGBOUNCER_ENABLED=$pooler_enabled" \
  -e "SMTP_TLS_MODE=$(env_or SMTP_TLS_MODE none)" \
  -e "SMTP_HOST=$(env_or SMTP_HOST mailpit)" \
  -e "SMTP_PORT=$(env_or SMTP_PORT 1025)" \
  -e "SMTP_TLS_CA=$(env_or SMTP_TLS_CA /etc/marula/tls/ca.crt)" \
  migrate tls probe \
  "${PROBE_ARGS[@]}" \
  --ca /etc/marula/tls/ca.crt \
  --timeout-secs "$TIMEOUT_SECS"
