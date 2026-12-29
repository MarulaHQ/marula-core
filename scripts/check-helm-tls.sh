#!/usr/bin/env bash
# Renders the Helm chart for the internal TLS reference path (issue #386) and
# proves the gates: TLS-off defaults stay plaintext, TLS-on renders encrypted
# in-chart Postgres and Valkey with verified clients, app pods never mount a
# private key, external URLs stay whole, and bad configurations refuse.
#
# Needs only helm and python3; no cluster, no Rust build, no Docker.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

CHART="deploy/helm/marula"
HOSTED="deploy/helm/test/hosted-values.yaml"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/marula-helm-tls.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

assert_contains() {
  local file="$1" needle="$2"
  grep -Fq -- "$needle" "$file" || fail "expected '$needle' in $file"
}

# Assert a trimmed exact line inside one probe block, so a sibling probe's
# value (startup failureThreshold 60 vs liveness 6) cannot satisfy the check.
assert_probe_contains() {
  local file="$1" probe="$2" needle="$3"
  awk -v probe="$probe" -v needle="$needle" '
    $0 ~ "^[[:space:]]*" probe ":[[:space:]]*$" { in_block = 1; next }
    in_block && /^[[:space:]]*(startupProbe|livenessProbe|readinessProbe):[[:space:]]*$/ { exit }
    in_block {
      line = $0
      sub(/^[[:space:]]+/, "", line)
      sub(/[[:space:]]+$/, "", line)
      if (line == needle) found = 1
    }
    END { exit found ? 0 : 1 }
  ' "$file" || fail "expected '$needle' inside $probe in $file"
}

assert_not_contains() {
  local file="$1" needle="$2"
  if grep -Fq -- "$needle" "$file"; then
    fail "did not expect '$needle' in $file"
  fi
}

assert_absent_regex() {
  local file="$1" pattern="$2" why="$3"
  if grep -Eq -- "$pattern" "$file"; then
    fail "$why (matched '$pattern' in $file)"
  fi
}

render_hosted() {
  helm template tenant-acme "$CHART" -f "$HOSTED" "$@"
}

TLS_ARGS=(
  --set tls.enabled=true
  --set tls.secretName=tenant-acme-internal-tls
  --set-string tls.revision=2
  --set email.smtpTlsMode=starttls
  --set email.smtpTlsCa=/etc/marula/tls/bundle.crt
)

# Pull one rendered resource out of a helm template output by kind and metadata
# name. Plain text, no YAML library, so this runs on any Python 3.
extract_doc() {
  local rendered="$1" kind="$2" name="$3" out="$4"
  python3 - "$rendered" "$kind" "$name" >"$out" <<'PY'
import sys

text = open(sys.argv[1]).read()
kind, name = sys.argv[2], sys.argv[3]
for doc in text.split("\n---"):
    lines = doc.splitlines()
    if any(line.strip() == f"kind: {kind}" for line in lines) and any(
        line.strip() == f"name: {name}" for line in lines
    ):
        print(doc.lstrip("\n"))
        raise SystemExit(0)
raise SystemExit(f"no {kind}/{name} in {sys.argv[1]}")
PY
}

echo "== 1. TLS-off defaults and the hosted fixture stay plaintext"
if ! helm lint "$CHART" >"$WORK/lint.log" 2>&1; then
  cat "$WORK/lint.log" >&2
  fail "helm lint failed"
fi
helm template marula "$CHART" \
  --set digestPinningEnforced=false \
  --set postgresql.ownerPassword=local-owner \
  --set postgresql.appPassword=local-app >"$WORK/off-default.yaml"
render_hosted >"$WORK/off-hosted.yaml"
for rendered in "$WORK/off-default.yaml" "$WORK/off-hosted.yaml"; do
  assert_not_contains "$rendered" "ssl=on"
  assert_not_contains "$rendered" "tls-port"
  assert_not_contains "$rendered" "MARULA_REQUIRE_TRANSPORT_TLS"
  assert_not_contains "$rendered" "marula.io/tls-revision"
  assert_not_contains "$rendered" "name: tls-ca"
  assert_not_contains "$rendered" "rediss://"
  assert_contains "$rendered" "containerPort: 6379"
  assert_contains "$rendered" "redis://marula-redis:6379/0"
  assert_contains "$rendered" "mountPath: /data"
  assert_contains "$rendered" "name: marula-redis-data"
  assert_contains "$rendered" "claimName: marula-redis-data"
  assert_contains "$rendered" "accessModes: [\"ReadWriteOncePod\"]"
  assert_contains "$rendered" "name: INTERNAL_API_URL"
  assert_contains "$rendered" "key: MARULA_RESTORE_KEY"
done
if grep -Fq "sslmode=verify-full" "$WORK/off-default.yaml"; then
  fail "TLS-off default render appended Postgres TLS parameters"
fi
echo "   default and hosted renders stay plaintext"

echo "== 2. TLS-on render: Postgres, Valkey, apps and migrations"
if ! helm lint "$CHART" -f "$HOSTED" "${TLS_ARGS[@]}" >"$WORK/lint-on.log" 2>&1; then
  cat "$WORK/lint-on.log" >&2
  fail "helm lint failed with tls.enabled=true"
fi
render_hosted "${TLS_ARGS[@]}" >"$WORK/on.yaml"

extract_doc "$WORK/on.yaml" StatefulSet marula-postgres "$WORK/postgres.yaml"
assert_contains "$WORK/postgres.yaml" "marula.io/tls-revision: \"2\""
assert_contains "$WORK/postgres.yaml" "ssl=on"
assert_contains "$WORK/postgres.yaml" "ssl_cert_file=/etc/marula/tls/postgres.crt"
assert_contains "$WORK/postgres.yaml" "ssl_key_file=/etc/marula/tls/postgres.key"
assert_contains "$WORK/postgres.yaml" "ssl_min_protocol_version=TLSv1.3"
assert_contains "$WORK/postgres.yaml" "ssl_groups=X25519MLKEM768:X25519:prime256v1"
assert_contains "$WORK/postgres.yaml" "hba_file=/etc/marula/tls/pg_hba.conf"
assert_contains "$WORK/postgres.yaml" "restartPolicy: Always"
assert_contains "$WORK/postgres.yaml" "startupProbe:"
assert_probe_contains "$WORK/postgres.yaml" "startupProbe" "failureThreshold: 60"
assert_probe_contains "$WORK/postgres.yaml" "startupProbe" "[ \"\$rc\" -eq 0 ] || [ \"\$rc\" -eq 1 ]"
assert_contains "$WORK/postgres.yaml" "livenessProbe:"
assert_probe_contains "$WORK/postgres.yaml" "livenessProbe" "failureThreshold: 6"
assert_probe_contains "$WORK/postgres.yaml" "livenessProbe" "[ \"\$rc\" -eq 0 ] || [ \"\$rc\" -eq 1 ]"
assert_contains "$WORK/postgres.yaml" 'pg_isready -h 127.0.0.1 -p 5432 -U "$POSTGRES_USER" -d "$POSTGRES_DB"'
assert_contains "$WORK/postgres.yaml" "\"-h\", \"127.0.0.1\", \"-p\", \"5432\""
assert_contains "$WORK/postgres.yaml" "pg_uid=\"\$(id -u postgres)\""
assert_contains "$WORK/postgres.yaml" "install -m 0600 -o \"\$pg_uid\" -g \"\$pg_gid\" /tls-src/postgres.key /etc/marula/tls/postgres.key"
assert_contains "$WORK/postgres.yaml" "path: postgres.key"
assert_contains "$WORK/postgres.yaml" "path: postgres.crt"
assert_contains "$WORK/postgres.yaml" "mountPath: /etc/marula/tls"
assert_not_contains "$WORK/postgres.yaml" "redis.key"
assert_not_contains "$WORK/postgres.yaml" "redis.crt"
assert_not_contains "$WORK/postgres.yaml" "ca.key"

extract_doc "$WORK/on.yaml" ConfigMap marula-postgres-tls-hba "$WORK/pg-hba.yaml"
assert_contains "$WORK/pg-hba.yaml" "hostssl     all             all             0.0.0.0/0               scram-sha-256"
assert_contains "$WORK/pg-hba.yaml" "local       all             all                                     trust"
assert_absent_regex "$WORK/pg-hba.yaml" '^[[:space:]]*host[[:space:]]' \
  "the Postgres policy must not admit a plaintext TCP client"

extract_doc "$WORK/on.yaml" Deployment marula-redis "$WORK/redis.yaml"
assert_contains "$WORK/redis.yaml" "marula.io/tls-revision: \"2\""
assert_contains "$WORK/redis.yaml" "valkey-cli\", \"--tls\", \"--cacert\", \"/etc/marula/tls/ca.crt\", \"-h\", \"localhost\", \"-p\", \"6380\", \"ping\""
assert_contains "$WORK/redis.yaml" "command: [\"valkey-server\"]"
assert_contains "$WORK/redis.yaml" "args: [\"/etc/marula/valkey-tls.conf\"]"
assert_contains "$WORK/redis.yaml" "containerPort: 6380"
assert_contains "$WORK/redis.yaml" "mountPath: /data"
assert_contains "$WORK/redis.yaml" "claimName: marula-redis-data"
assert_contains "$WORK/redis.yaml" "type: Recreate"
assert_contains "$WORK/redis.yaml" "install -m 0600 /tls-src/redis.key /etc/marula/tls/redis.key"
assert_contains "$WORK/redis.yaml" "path: redis.key"
assert_not_contains "$WORK/redis.yaml" "postgres.key"
assert_not_contains "$WORK/redis.yaml" "postgres.crt"
assert_not_contains "$WORK/redis.yaml" "ca.key"

extract_doc "$WORK/on.yaml" ConfigMap marula-redis-tls "$WORK/redis-conf.yaml"
assert_contains "$WORK/redis-conf.yaml" "port 0"
assert_contains "$WORK/redis-conf.yaml" "tls-port 6380"
assert_contains "$WORK/redis-conf.yaml" "tls-cert-file /etc/marula/tls/redis.crt"
assert_contains "$WORK/redis-conf.yaml" "tls-key-file /etc/marula/tls/redis.key"
assert_contains "$WORK/redis-conf.yaml" "tls-ca-cert-file /etc/marula/tls/ca.crt"
assert_contains "$WORK/redis-conf.yaml" "tls-auth-clients no"
assert_contains "$WORK/redis-conf.yaml" "tls-protocols \"TLSv1.3\""
assert_contains "$WORK/redis-conf.yaml" "bind 0.0.0.0"
assert_contains "$WORK/redis-conf.yaml" "protected-mode no"
extract_doc "$WORK/on.yaml" NetworkPolicy marula-redis "$WORK/redis-netpol.yaml"
assert_contains "$WORK/redis-netpol.yaml" "port: 6380"

extract_doc "$WORK/on.yaml" Service marula-redis "$WORK/redis-svc.yaml"
assert_contains "$WORK/redis-svc.yaml" "port: 6380"

for component in core-api worker; do
  extract_doc "$WORK/on.yaml" Deployment "marula-$component" "$WORK/$component.yaml"
  assert_contains "$WORK/$component.yaml" "marula.io/tls-revision: \"2\""
  assert_contains "$WORK/$component.yaml" "mountPath: /etc/marula/tls"
  assert_contains "$WORK/$component.yaml" "path: ca.crt"
  assert_contains "$WORK/$component.yaml" "path: bundle.crt"
  assert_contains "$WORK/$component.yaml" "name: MARULA_REQUIRE_TRANSPORT_TLS"
  assert_contains "$WORK/$component.yaml" "value: \"1\""
  assert_contains "$WORK/$component.yaml" "name: MARULA_REDIS_TLS_CA"
  assert_contains "$WORK/$component.yaml" "value: /etc/marula/tls/ca.crt"
  assert_contains "$WORK/$component.yaml" "name: SMTP_TLS_MODE"
  assert_contains "$WORK/$component.yaml" "value: \"starttls\""
  assert_contains "$WORK/$component.yaml" "name: SMTP_TLS_CA"
  assert_contains "$WORK/$component.yaml" "value: \"/etc/marula/tls/bundle.crt\""
  assert_contains "$WORK/$component.yaml" "value: \"rediss://marula-redis:6380/0\""
  assert_contains "$WORK/$component.yaml" "?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt"
  assert_not_contains "$WORK/$component.yaml" "path: postgres"
  assert_not_contains "$WORK/$component.yaml" "path: redis"
  assert_not_contains "$WORK/$component.yaml" "postgres.key"
  assert_not_contains "$WORK/$component.yaml" "redis.key"
  assert_not_contains "$WORK/$component.yaml" "ca.key"
done
assert_contains "$WORK/core-api.yaml" "postgres://marula_app:\$(POSTGRES_APP_PASSWORD)@marula-postgres:5432/tenant_acme?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt"
assert_contains "$WORK/worker.yaml" "postgres://tenant_acme:\$(POSTGRES_OWNER_PASSWORD)@marula-postgres:5432/tenant_acme?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt"
assert_contains "$WORK/worker.yaml" "name: CORE_API_URL"
assert_contains "$WORK/worker.yaml" "name: INTERNAL_API_URL"
assert_contains "$WORK/worker.yaml" "failureThreshold: 150"

extract_doc "$WORK/on.yaml" Job marula-migrate "$WORK/migrate.yaml"
assert_contains "$WORK/migrate.yaml" "marula.io/tls-revision: \"2\""
assert_contains "$WORK/migrate.yaml" "mountPath: /etc/marula/tls"
assert_contains "$WORK/migrate.yaml" "path: ca.crt"
assert_contains "$WORK/migrate.yaml" "path: bundle.crt"
assert_contains "$WORK/migrate.yaml" "name: MARULA_REQUIRE_TRANSPORT_TLS"
assert_contains "$WORK/migrate.yaml" "?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt"
assert_not_contains "$WORK/migrate.yaml" "path: postgres"
assert_not_contains "$WORK/migrate.yaml" "path: redis"
assert_not_contains "$WORK/migrate.yaml" "postgres.key"
assert_not_contains "$WORK/migrate.yaml" "redis.key"
assert_not_contains "$WORK/migrate.yaml" "ca.key"

extract_doc "$WORK/on.yaml" Job marula-pg-bootstrap "$WORK/pg-bootstrap.yaml"
assert_contains "$WORK/pg-bootstrap.yaml" "marula.io/tls-revision: \"2\""
assert_contains "$WORK/pg-bootstrap.yaml" "mountPath: /etc/marula/tls"
assert_contains "$WORK/pg-bootstrap.yaml" "path: ca.crt"
assert_contains "$WORK/pg-bootstrap.yaml" "path: bundle.crt"
assert_not_contains "$WORK/pg-bootstrap.yaml" "path: postgres"
assert_not_contains "$WORK/pg-bootstrap.yaml" "path: redis"
assert_not_contains "$WORK/pg-bootstrap.yaml" "postgres.key"
assert_not_contains "$WORK/pg-bootstrap.yaml" "redis.key"
assert_not_contains "$WORK/pg-bootstrap.yaml" "ca.key"
assert_contains "$WORK/pg-bootstrap.yaml" "name: PGSSLMODE"
assert_contains "$WORK/pg-bootstrap.yaml" "value: verify-full"
assert_contains "$WORK/pg-bootstrap.yaml" "name: PGSSLROOTCERT"
echo "   TLS-on render has Postgres TLS 1.3, TLS-only Valkey, CA-only app mounts"

echo "== 3. external and custom URLs stay whole under TLS"
render_hosted "${TLS_ARGS[@]}" \
  --set postgresql.deploy=false \
  --set-string 'postgresql.externalUrl=postgres://u:p@db.internal:5432/marula?sslmode=verify-full&sslrootcert=/custom/ca.crt' \
  --set-string 'postgresql.externalAppUrl=postgres://app:p@db.internal:5432/marula?sslmode=verify-full&sslrootcert=/custom/ca.crt' \
  --set redis.deploy=false \
  --set-string 'redis.externalUrl=rediss://cache.internal:6380/0' >"$WORK/external.yaml"
assert_contains "$WORK/external.yaml" "value: \"postgres://app:p@db.internal:5432/marula?sslmode=verify-full&sslrootcert=/custom/ca.crt\""
assert_contains "$WORK/external.yaml" "value: \"postgres://u:p@db.internal:5432/marula?sslmode=verify-full&sslrootcert=/custom/ca.crt\""
assert_contains "$WORK/external.yaml" "value: \"rediss://cache.internal:6380/0\""
assert_contains "$WORK/external.yaml" "name: MARULA_REQUIRE_TRANSPORT_TLS"
assert_contains "$WORK/external.yaml" "name: tls-ca"
assert_not_contains "$WORK/external.yaml" "kind: StatefulSet"
assert_not_contains "$WORK/external.yaml" "name: marula-redis-tls"
echo "   external URLs render unchanged with the CA still mounted"

render_hosted "${TLS_ARGS[@]}" \
  --set 'worker.extraEnv[0].name=INTERNAL_API_URL' \
  --set-string 'worker.extraEnv[0].value=https://core-api.internal.example' \
  --set 'worker.extraEnv[1].name=CORE_API_URL' \
  --set-string 'worker.extraEnv[1].value=https://core-api.internal.example' >"$WORK/worker-env.yaml"
extract_doc "$WORK/worker-env.yaml" Deployment marula-worker "$WORK/worker-env-worker.yaml"
for variable in INTERNAL_API_URL CORE_API_URL; do
  occurrences=$(awk -v name="$variable" '
    $0 ~ "^[[:space:]]*- name: " name "[[:space:]]*$" { count++ }
    END { print count + 0 }
  ' "$WORK/worker-env-worker.yaml")
  if [ "$occurrences" -ne 1 ]; then
    fail "expected one $variable env entry, found $occurrences"
  fi
done
assert_contains "$WORK/worker-env-worker.yaml" "value: https://core-api.internal.example"
assert_not_contains "$WORK/worker-env-worker.yaml" "http://marula-core-api:"
echo "   worker.extraEnv replaces, not duplicates, the two API URL defaults"

echo "== 4. refusal gates"
expect_refusal() {
  local description="$1" needle="$2"
  shift 2
  if out="$(render_hosted "$@" 2>&1)"; then
    fail "$description rendered, expected a refusal"
  fi
  case "$out" in
    *"$needle"*) ;;
    *) fail "$description refused, but did not name '$needle':"$'\n'"$out" ;;
  esac
}
expect_refusal "TLS without tls.secretName" "tls.secretName" \
  --set tls.enabled=true --set tls.secretName=
expect_refusal "TLS with an invalid Secret name" "tls/secretName" \
  --set tls.enabled=true --set tls.secretName=Bad_Name
expect_refusal "TLS with a blank required secret key" "tls.secretKeys.postgresKey" \
  --set tls.enabled=true --set tls.secretName=ok --set-string 'tls.secretKeys.postgresKey= '
expect_refusal "TLS with an empty required secret key" "tls/secretKeys/postgresKey" \
  --set tls.enabled=true --set tls.secretName=ok --set-string tls.secretKeys.postgresKey=
expect_refusal "TLS with an empty revision" "tls/revision" \
  --set tls.enabled=true --set tls.secretName=ok --set-string tls.revision=
expect_refusal "a misspelled tls key" "enabeld" \
  --set tls.enabled=true --set tls.secretName=ok --set tls.enabeld=true
expect_refusal "TLS with a plaintext SMTP transport" "email.smtpTlsMode" \
  --set tls.enabled=true --set tls.secretName=ok --set-string tls.revision=2
expect_refusal "TLS with an unrecognised SMTP TLS mode" "not recognised" \
  --set tls.enabled=true --set tls.secretName=ok --set-string tls.revision=2 --set email.smtpTlsMode=bogus
echo "   missing Secret name, bad name, blank/empty key, empty revision, unknown key and plaintext SMTP refuse"

echo "helm TLS check: ok"
