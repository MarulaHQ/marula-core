#!/usr/bin/env bash
# Schemathesis contract sweep against a booted disposable stack.
#
# The OpenAPI document the server serves is the oracle: Schemathesis generates
# requests the example-based suites never wrote, then checks the responses
# against the schema and the HTTP contract. The checks that matter here are
# `not_a_server_error`, `status_code_conformance`, `response_schema_conformance`,
# `negative_data_rejection`, `positive_data_acceptance`, `ignored_auth` and
# `object_level_authorization`; 4.x runs them by default, so the script does not
# narrow the list unless a stage needs to.
#
# What this script will not do:
#   - point at anything that is not this machine's disposable stack. The API
#     host must be loopback and the database name must carry the `marula_e2e`
#     prefix the stack boots.
#   - mutate unless asked twice: `--widen` is the first key and
#     `MARULA_SCHEMATHESIS_WRITES=1` is the second. The default pass is
#     read-only.
#
# Stages, in order:
#   1. read-only, tenant A — GET/HEAD, examples + coverage + fuzzing.
#   2. gaps, tenant A — the read operations whose acceptance rule a schema
#      cannot state, run with every check except `positive_data_acceptance`.
#   3. read-only, tenant B — the same operations under a second organization.
#      A seeded row from tenant A leaking through a collection endpoint shows up
#      as a 200 here. ID-specific IDORs are the authorization matrix's job:
#      Schemathesis does not know tenant A's ids.
#   4. gaps, tenant B.
#   5. (only with --widen) full contract, tenant A — every method and phase,
#      stateful included, minus the gap operations. This one writes.
#   6. gaps widened, tenant A — the read gap operations with every phase,
#      skipping only `positive_data_acceptance`.
#   7. (only with --widen) write preconditions, tenant A — every operation that
#      publishes `x-marula-preconditions` in the served document, every phase,
#      skipping only `positive_data_acceptance`. The rule reads state, a second
#      member or fetched bytes, so no generated body can satisfy it; the
#      extension is the document's statement of what the operation requires.
#      The operation still runs every other check.
#   8. (only with --widen) full contract, tenant B.
#   9. gaps widened, tenant B.
#  10. write preconditions, tenant B.
#
# Every stage writes a JUnit + JSON report under
# design/qa-q4-contract/schemathesis/<utc-stamp>/ and one line in summary.tsv.
# The write-precondition rules are recorded in preconditions.tsv beside it, so a
# skipped check is named rather than silent. A failing stage does not stop the
# later stages: the point of a sweep is the whole list, and the script exits
# non-zero at the end if any stage failed.
#
# Usage:
#   scripts/schemathesis.sh                 # read-only, both tenants
#   scripts/schemathesis.sh --widen         # + full writes (needs the env key)
#   scripts/schemathesis.sh --read-only     # explicit default
#   MARULA_SCHEMATHESIS_MAX_TIME=300 scripts/schemathesis.sh
#   MARULA_SCHEMATHESIS_GAP_TIME=60  scripts/schemathesis.sh
#   MARULA_SCHEMATHESIS_WRITE_GAP_TIME=600 scripts/schemathesis.sh --widen
#
# Replaying a finding: pass `--seed <n>` to this script (it forwards the seed
# to every stage) and re-run with the same stack; Schemathesis is deterministic
# for a fixed seed and schema.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
ENV_FILE=${E2E_ENV_FILE:-$ROOT/e2e/.e2e-stack.env}
SCHEMATHESIS_VERSION=${SCHEMATHESIS_VERSION:-4.35.0}
MAX_TIME=${MARULA_SCHEMATHESIS_MAX_TIME:-600}
# Ten operations exhaust coverage in seconds; spending the full read budget on
# them only delays the run. Kept as its own knob so a deep local pass can raise
# it without changing every stage.
GAP_TIME=${MARULA_SCHEMATHESIS_GAP_TIME:-120}
# A write gap reads and writes real rows, and there are more of them than the
# read gaps, so they get their own budget. Each stage mints a fresh token
# first, so the budget still stays under the 15-minute access-token life.
# 600 s covers the current 29 published preconditions at the same per-operation
# cost the 18-operation list needed 301 s for; a shorter floor would stop the
# stage before every operation had been generated against.
WRITE_GAP_TIME=${MARULA_SCHEMATHESIS_WRITE_GAP_TIME:-600}
MAX_EXAMPLES=${MARULA_SCHEMATHESIS_MAX_EXAMPLES:-20}
MAX_FAILURES=${MARULA_SCHEMATHESIS_MAX_FAILURES:-25}
SEED=${MARULA_SCHEMATHESIS_SEED:-20261205}
OWNER_EMAIL=${MARULA_SCHEMATHESIS_OWNER_EMAIL:-owner@demo.local}
OWNER_PASSWORD=${MARULA_SCHEMATHESIS_OWNER_PASSWORD:-demo-password-123}
WRITES=0

usage() {
  sed -n '2,60p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
  exit "${1:-0}"
}

while [ $# -gt 0 ]; do
  case "$1" in
    --widen) WRITES=1 ;;
    --read-only) WRITES=0 ;;
    --max-time) MAX_TIME=${2:?--max-time needs a value}; shift ;;
    --seed) SEED=${2:?--seed needs a value}; shift ;;
    -h|--help) usage 0 ;;
    *) echo "[schemathesis] unknown argument: $1" >&2; usage 1 ;;
  esac
  shift
done

if [ ! -f "$ENV_FILE" ]; then
  echo "[schemathesis] error: $ENV_FILE is missing." >&2
  echo "[schemathesis] boot a disposable stack first: ./scripts/e2e-stack.sh up" >&2
  exit 1
fi
set -a
# shellcheck disable=SC1090 # the path is intentional (E2E_ENV_FILE)
. "$ENV_FILE"
set +a

API_URL=${E2E_API_URL:?E2E_API_URL missing from the stack env}
API_URL=${API_URL%/}
RUN_ID=${MARULA_RUN_ID:-}

host_of() {
  python3 - "$1" <<'PY'
import sys
from urllib.parse import urlsplit
print(urlsplit(sys.argv[1]).hostname or "")
PY
}

db_name_of() {
  python3 - "$1" <<'PY'
import sys
from urllib.parse import urlsplit
print(urlsplit(sys.argv[1]).path.lstrip("/") or "")
PY
}

api_host=$(host_of "$API_URL")
db_url=${E2E_DATABASE_URL:-${DATABASE_URL:-}}
db_name=$(db_name_of "$db_url")

# Disposable-stack guard. A loopback API on an e2e-named database is the shape
# `scripts/e2e-stack.sh up` produces; anything else is not the target this
# script is allowed to fuzz.
refuse_disposable() {
  echo "[schemathesis] error: $1" >&2
  echo "[schemathesis] refusing to fuzz a stack that is not this machine's disposable one." >&2
  echo "[schemathesis] set MARULA_SCHEMATHESIS_ALLOW_NON_E2E=1 only if you truly mean it." >&2
  exit 1
}
if [ "${MARULA_SCHEMATHESIS_ALLOW_NON_E2E:-0}" != "1" ]; then
  case "$api_host" in
    localhost|127.0.0.1|::1) ;;
    *) refuse_disposable "E2E_API_URL host is ${api_host:-unparseable}, not loopback" ;;
  esac
  case "$db_name" in
    marula_e2e*) ;;
    *) refuse_disposable "database name is ${db_name:-missing}, not a marula_e2e stack database" ;;
  esac
  case "$RUN_ID" in
    e2e-*) ;;
    *) refuse_disposable "MARULA_RUN_ID is ${RUN_ID:-missing}, not a run the stack recorded" ;;
  esac
fi

if [ "$WRITES" = "1" ] && [ "${MARULA_SCHEMATHESIS_WRITES:-0}" != "1" ]; then
  echo "[schemathesis] --widen also needs MARULA_SCHEMATHESIS_WRITES=1." >&2
  echo "[schemathesis] The write/stateful phases create, update and delete rows; the read-only pass is the default." >&2
  exit 1
fi

if ! command -v uvx >/dev/null 2>&1; then
  echo "[schemathesis] error: uvx is not on PATH (install uv: https://docs.astral.sh/uv/)" >&2
  exit 1
fi
if ! command -v jq >/dev/null 2>&1 && ! command -v python3 >/dev/null 2>&1; then
  echo "[schemathesis] error: need python3 (or jq) to read login responses" >&2
  exit 1
fi

STAMP=$(date -u +%Y%m%dT%H%M%SZ)
EVIDENCE=${MARULA_EVIDENCE_DIR:-$ROOT/design/qa-q4-contract}
case "$EVIDENCE" in
  /*) ;;
  *) EVIDENCE=$ROOT/$EVIDENCE ;;
esac
OUT=$EVIDENCE/schemathesis/$STAMP
mkdir -p "$OUT"
SUMMARY="$OUT/summary.tsv"
printf 'stage\ttenant\texit\tmax_time\tseed\n' >"$SUMMARY"

# JSON field reader, preferring jq when present.
json_field() {
  local field=$1
  if command -v jq >/dev/null 2>&1; then
    jq -r --arg f "$field" '.[$f] // empty'
  else
    python3 -c 'import json,sys; print(json.load(sys.stdin).get(sys.argv[1], ""))' "$field"
  fi
}

login() {
  local email=$1 password=$2
  local body
  body=$(curl -sS -X POST "$API_URL/api/v1/auth/login" \
    -H 'content-type: application/json' \
    --data "$(python3 - "$email" "$password" <<'PY'
import json, sys
print(json.dumps({"email": sys.argv[1], "password": sys.argv[2]}))
PY
)")
  printf '%s' "$body" | json_field access_token
}

# Sets TENANT_B_TOKEN, TENANT_B_EMAIL and TENANT_B_PASSWORD. It cannot print the
# token and have the caller keep the credentials: command substitution runs in a
# subshell, so the assignments would be lost with it.
register_tenant_b() {
  local slug
  slug="schemathesis-$(date +%s)-$RANDOM"
  TENANT_B_EMAIL="owner@$slug.test"
  TENANT_B_PASSWORD="schemathesis-probe-password"
  local body
  body=$(curl -sS -X POST "$API_URL/api/auth/register" \
    -H 'content-type: application/json' \
    --data "$(python3 - "$slug" "$TENANT_B_EMAIL" "$TENANT_B_PASSWORD" <<'PY'
import json, sys
slug, email, password = sys.argv[1:4]
print(json.dumps({
    "org_name": f"Schemathesis {slug}",
    "org_slug": slug,
    "email": email,
    "password": password,
    "display_name": "Schemathesis owner",
}))
PY
)")
  TENANT_B_TOKEN=$(printf '%s' "$body" | json_field access_token)
  if [ -z "$TENANT_B_TOKEN" ]; then
    echo "[schemathesis] tenant B registration failed: $body" >&2
    return 1
  fi
}

# One stage: a fresh token (the access token lives 15 minutes; each stage is
# budgeted below that), a fresh report dir, and its exit recorded.
run_stage() {
  local stage=$1 tenant=$2 token=$3 budget=$4
  shift 4
  local dir="$OUT/$stage-$tenant"
  mkdir -p "$dir"
  echo "[schemathesis] $stage / $tenant — $MAX_TIME s budget, seed $SEED"
  local rc=0
  uvx --from "schemathesis==$SCHEMATHESIS_VERSION" schemathesis run \
    "$API_URL/openapi.json" \
    --header "Authorization: Bearer $token" \
    --max-time "$budget" \
    --max-examples "$MAX_EXAMPLES" \
    --max-failures "$MAX_FAILURES" \
    --seed "$SEED" \
    --request-timeout 30 \
    --request-retries 1 \
    --rate-limit "60/m" \
    --report junit,json \
    --report-dir "$dir" \
    "$@" 2>&1 | tee "$dir/output.log" || rc=$?
  printf '%s\t%s\t%s\t%s\t%s\n' "$stage" "$tenant" "$rc" "$budget" "$SEED" >>"$SUMMARY"
  return 0
}

if [ "$WRITES" = "1" ]; then
  echo "[schemathesis] WIDENED: full contract passes will write to $db_name (run $RUN_ID)."
else
  echo "[schemathesis] read-only passes only; --widen adds the write/stateful stages."
fi

token_a=$(login "$OWNER_EMAIL" "$OWNER_PASSWORD")
if [ -z "$token_a" ]; then
  echo "[schemathesis] error: owner login failed for $OWNER_EMAIL" >&2
  exit 1
fi

if [ "${MARULA_SCHEMATHESIS_SKIP_TENANT_B:-0}" = "1" ]; then
  echo "[schemathesis] tenant B skipped by MARULA_SCHEMATHESIS_SKIP_TENANT_B=1"
  token_b=""
else
  if ! register_tenant_b; then
    echo "[schemathesis] error: the two-tenant pass needs a second organization." >&2
    echo "[schemathesis] set MARULA_SCHEMATHESIS_SKIP_TENANT_B=1 to run tenant A alone." >&2
    exit 1
  fi
  token_b=$TENANT_B_TOKEN
fi

# shellcheck disable=SC2054 # the comma list is one --phases argument, not an array separator
read_only=(
  --include-method GET
  --include-method HEAD
  --phases examples,coverage,fuzzing
  --mode all
)
full=(
  --mode all
)

# Operations whose acceptance rule the schema cannot state.
#
# Each one decides validity from a value the server issued or from a pair of
# parameters: an opaque keyset cursor, two cursors that may not both be
# present, a 62-day window, ISO 4217 membership. OpenAPI 3.1 can describe each
# parameter's shape and nothing about those rules, so the generator produces a
# schema-valid request the API must refuse — a finding about the checker, not
# about the endpoint. These operations still run every other check; only
# `positive_data_acceptance` is skipped, and only for the ids named here.
#
# The list is read operations today because that is where the sweep found
# them. A write operation that needs the same treatment is added here by id;
# the gaps stage selects on ids alone.
ACCEPTED_INPUT_GAPS=(
  # opaque keyset cursors the server issues and validates
  agent_proposals_list
  directory_groups_list
  email_delivery_ledger_get
  migration_pull
  notifications_list
  report_schedules_list
  # `cursor` and `after` are mutually exclusive by design (400, documented)
  audit_list
  # a range longer than 62 days is refused; both bounds are valid alone
  calendar_deadlines
  calendar_team
  # the code must be a real ISO 4217 currency, not just three capitals
  fx_rates_resolve
)
gap_excludes=()
gap_includes=()
for id in "${ACCEPTED_INPUT_GAPS[@]}"; do
  gap_excludes+=(--exclude-operation-id "$id")
  gap_includes+=(--include-operation-id "$id")
done

# A misspelled id in ACCEPTED_INPUT_GAPS would drop that operation from the
# read-only stage (`--exclude-operation-id`) and select nothing in the gaps
# stage (`--include-operation-id`), and both stages would pass. Check the ids
# against the document the server publishes before any stage runs.
served_ids=$(curl -sS -m 10 "$API_URL/openapi.json" | python3 -c '
import json, sys
doc = json.load(sys.stdin)
methods = {"get", "post", "put", "patch", "delete", "head", "options", "trace"}
for item in doc.get("paths", {}).values():
    for method, op in item.items():
        if method in methods and isinstance(op, dict) and op.get("operationId"):
            print(op["operationId"])
')
if [ -z "$served_ids" ]; then
  echo "[schemathesis] error: could not read operation ids from $API_URL/openapi.json" >&2
  exit 1
fi
for id in "${ACCEPTED_INPUT_GAPS[@]}"; do
  if ! grep -qxF "$id" <<<"$served_ids"; then
    echo "[schemathesis] error: ACCEPTED_INPUT_GAPS names $id, which the served document does not define" >&2
    exit 1
  fi
done

# Write operations whose acceptance rule the document states as a precondition.
#
# The rule reads server state, a sibling member, fetched bytes or a byte
# length, so no generated body can satisfy it and `positive_data_acceptance`
# will keep reporting a correct refusal. The document is the source of truth:
# `x-marula-preconditions` on the operation carries a machine-readable `kind`,
# the `rule`, and the `status` the handler answers. The extension is validated
# here (shape, kind vocabulary, and a documented status) and the named
# operations run in their own widened stage. They keep every other check.
precondition_tsv=$(curl -sS -m 10 "$API_URL/openapi.json" | python3 -c '
import json, sys

doc = json.load(sys.stdin)
methods = {"get", "post", "put", "patch", "delete", "head", "options", "trace"}
kinds = {"server_state", "cross_field", "closed_vocabulary", "remote_content", "byte_length"}
failed = False

for item in doc.get("paths", {}).values():
    for method, op in item.items():
        if method not in methods or not isinstance(op, dict):
            continue
        if op.get("operationId") is None and "x-marula-preconditions" not in op:
            continue
        preconditions = op.get("x-marula-preconditions")
        if preconditions is None:
            continue
        op_id = op.get("operationId") or ""
        if not op_id:
            print("x-marula-preconditions on an operation without an id", file=sys.stderr)
            failed = True
            continue
        if not isinstance(preconditions, list) or not preconditions:
            print(f"{op_id}: x-marula-preconditions must be a non-empty array", file=sys.stderr)
            failed = True
            continue
        responses = op.get("responses") or {}
        for entry in preconditions:
            if not isinstance(entry, dict):
                print(f"{op_id}: a precondition must be an object", file=sys.stderr)
                failed = True
                continue
            kind = entry.get("kind")
            rule = entry.get("rule")
            status = entry.get("status")
            if kind not in kinds:
                print(f"{op_id}: precondition kind {kind!r} is not one of {sorted(kinds)}", file=sys.stderr)
                failed = True
                continue
            if not isinstance(rule, str) or not rule.strip() or "\t" in rule or "\n" in rule:
                print(f"{op_id}: a precondition needs a one-line rule", file=sys.stderr)
                failed = True
                continue
            if not isinstance(status, int) or isinstance(status, bool):
                print(f"{op_id}: precondition status {status!r} is not an integer", file=sys.stderr)
                failed = True
                continue
            if str(status) not in responses:
                print(f"{op_id}: precondition status {status} is not a documented response", file=sys.stderr)
                failed = True
                continue
            print(f"{op_id}\t{kind}\t{status}\t{rule}")

if failed:
    sys.exit(1)
')
write_gap_ids=()
write_gap_excludes=()
write_gap_includes=()
if [ -n "$precondition_tsv" ]; then
  printf 'operation\tkind\tstatus\trule\n' >"$OUT/preconditions.tsv"
  while IFS=$'\t' read -r id kind status rule; do
    [ -n "$id" ] || continue
    write_gap_ids+=("$id")
    write_gap_excludes+=(--exclude-operation-id "$id")
    write_gap_includes+=(--include-operation-id "$id")
    printf '%s\t%s\t%s\t%s\n' "$id" "$kind" "$status" "$rule" >>"$OUT/preconditions.tsv"
    echo "[schemathesis] documented precondition ($kind, $status): $id — $rule"
  done <<<"$precondition_tsv"
fi

run_stage read-only a "$token_a" "$MAX_TIME" "${read_only[@]}" "${gap_excludes[@]}"
# The access token lives 15 minutes and read-only can spend ten of them. Mint a
# fresh one for the gaps stage rather than let its last minutes test an expired
# bearer, which reads as an authentication refusal and hides the endpoint.
token_a=$(login "$OWNER_EMAIL" "$OWNER_PASSWORD")
if [ -z "$token_a" ]; then
  echo "[schemathesis] error: owner re-login failed before the gaps stage" >&2
  exit 1
fi
# The gaps stage names its operations by id only. Adding the GET filter would
# OR with the id list and sweep the whole document again — the filters of one
# type are alternatives, not conditions.
run_stage gaps a "$token_a" "$GAP_TIME" --phases examples,coverage,fuzzing --mode all \
  "${gap_includes[@]}" --exclude-checks positive_data_acceptance
if [ -n "$token_b" ]; then
  # Tenant B's token was minted before tenant A's stage, which may spend the
  # whole 600 s budget. The access token lives 15 minutes, so re-login here
  # rather than let an expired bearer look like a contract finding.
  token_b=$(login "$TENANT_B_EMAIL" "$TENANT_B_PASSWORD")
  if [ -z "$token_b" ]; then
    echo "[schemathesis] error: tenant B re-login failed" >&2
    exit 1
  fi
  run_stage read-only b "$token_b" "$MAX_TIME" "${read_only[@]}" "${gap_excludes[@]}"
  token_b=$(login "$TENANT_B_EMAIL" "$TENANT_B_PASSWORD")
  if [ -z "$token_b" ]; then
    echo "[schemathesis] error: tenant B re-login failed before the gaps stage" >&2
    exit 1
  fi
  run_stage gaps b "$token_b" "$GAP_TIME" --phases examples,coverage,fuzzing --mode all \
    "${gap_includes[@]}" --exclude-checks positive_data_acceptance
fi

if [ "$WRITES" = "1" ]; then
  # A fresh token per write stage: the stateful phase can outlast the 15-minute
  # access token if a previous stage spent the budget, and an expired bearer
  # would be reported as a finding it is not.
  token_a=$(login "$OWNER_EMAIL" "$OWNER_PASSWORD")
  if [ -z "$token_a" ]; then
    echo "[schemathesis] error: owner re-login failed before the widened stage" >&2
    exit 1
  fi
  run_stage widen a "$token_a" "$MAX_TIME" "${full[@]}" "${gap_excludes[@]}" \
    "${write_gap_excludes[@]+"${write_gap_excludes[@]}"}"
  # The gap operations were excluded above, so without this stage they would
  # never see the stateful phase the widened run promises. Run them with every
  # phase; the one check they cannot satisfy is the only one skipped.
  token_a=$(login "$OWNER_EMAIL" "$OWNER_PASSWORD")
  if [ -z "$token_a" ]; then
    echo "[schemathesis] error: owner re-login failed before the widened gaps stage" >&2
    exit 1
  fi
  run_stage gaps-widen a "$token_a" "$GAP_TIME" "${full[@]}" "${gap_includes[@]}" \
    --exclude-checks positive_data_acceptance
  if [ "${#write_gap_ids[@]}" -gt 0 ]; then
    # A published precondition is not an exclusion: the operation runs here
    # with every check but the one whose expectation is wrong, so a server
    # error, an undocumented status or a schema-violating body still reports.
    token_a=$(login "$OWNER_EMAIL" "$OWNER_PASSWORD")
    if [ -z "$token_a" ]; then
      echo "[schemathesis] error: owner re-login failed before the write-gap stage" >&2
      exit 1
    fi
    run_stage write-gaps a "$token_a" "$WRITE_GAP_TIME" "${full[@]}" "${write_gap_includes[@]}" \
      --exclude-checks positive_data_acceptance
  fi
  if [ -n "$token_b" ]; then
    token_b=$(login "$TENANT_B_EMAIL" "$TENANT_B_PASSWORD")
    if [ -z "$token_b" ]; then
      echo "[schemathesis] error: tenant B re-login failed before the widened stage" >&2
      exit 1
    fi
    run_stage widen b "$token_b" "$MAX_TIME" "${full[@]}" "${gap_excludes[@]}" \
      "${write_gap_excludes[@]+"${write_gap_excludes[@]}"}"
    token_b=$(login "$TENANT_B_EMAIL" "$TENANT_B_PASSWORD")
    if [ -z "$token_b" ]; then
      echo "[schemathesis] error: tenant B re-login failed before the widened gaps stage" >&2
      exit 1
    fi
    run_stage gaps-widen b "$token_b" "$GAP_TIME" "${full[@]}" "${gap_includes[@]}" \
      --exclude-checks positive_data_acceptance
    if [ "${#write_gap_ids[@]}" -gt 0 ]; then
      token_b=$(login "$TENANT_B_EMAIL" "$TENANT_B_PASSWORD")
      if [ -z "$token_b" ]; then
        echo "[schemathesis] error: tenant B re-login failed before the write-gap stage" >&2
        exit 1
      fi
      run_stage write-gaps b "$token_b" "$WRITE_GAP_TIME" "${full[@]}" "${write_gap_includes[@]}" \
        --exclude-checks positive_data_acceptance
    fi
  fi
fi

failures=$(awk -F'\t' 'NR > 1 && $3 != 0 { n++ } END { print n + 0 }' "$SUMMARY")
total=$(awk 'END { print NR - 1 }' "$SUMMARY")
echo "[schemathesis] $((total - failures))/$total stage(s) clean — reports in $OUT"
if [ "$failures" -ne 0 ]; then
  echo "[schemathesis] failing stages:"
  awk -F'\t' 'NR > 1 && $3 != 0 { printf "  %s / %s (exit %s)\n", $1, $2, $3 }' "$SUMMARY" >&2
  exit 1
fi
