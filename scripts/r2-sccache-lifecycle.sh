#!/usr/bin/env bash
# The lifecycle policy for the CI sccache bucket, applied and checked from here.
#
# marula-ci-sccache holds sccache objects written by .github/workflows/ci.yml
# and .github/workflows/release-installer.yml. sccache objects are immutable and
# content-addressed, a remote backend evicts nothing, and sccache has no notion
# of an object being superseded, so age (per key prefix) is the only deletion
# cut available. docs/ci-cache.md records the policy and the numbers behind it.
#
# The prefixes are not uniform because the two workflows use different jobs:
#   - PR preview builds are disposable; their objects exist for the next PR.
#   - Tagged release builds only ever hit an earlier tag, and tags can be
#     weeks apart, so they keep a longer window.
#   - The CI test cache sits between the two.
#
# Usage:
#   scripts/r2-sccache-lifecycle.sh check    # read-only; exits 1 on drift
#   scripts/r2-sccache-lifecycle.sh apply    # replace the rules, then check
#
# Environment:
#   SCCACHE_BUCKET                    bucket name (default: marula-ci-sccache)
#   SCCACHE_TEST_RETENTION_DAYS       sccache/linux-x64 (default: 14)
#   SCCACHE_PREVIEW_RETENTION_DAYS    ...-preview namespaces (default: 7)
#   SCCACHE_RELEASE_RETENTION_DAYS    ...-release namespaces (default: 30)
#   SCCACHE_MULTIPART_ABORT_DAYS      incomplete uploads (default: 7)
#
# The platform list and both prefixes are read from the workflow files rather
# than duplicated here: the `build` matrix in release-installer.yml supplies the
# platforms, and each workflow's SCCACHE_S3_KEY_PREFIX supplies its namespace.
# Windows is in that matrix although sccache is switched off there, so enabling
# it later cannot create objects with no expiry rule. A platform removed from
# the matrix keeps its objects until that prefix is deleted; the policy follows
# the matrix.
#
# Needs `wrangler` on PATH, authenticated against the account that owns the
# bucket (`wrangler login`, or CLOUDFLARE_API_TOKEN in CI). The check half reads
# the workflow files and the bucket; only `apply` writes.
set -euo pipefail

# Help depends on nothing below this point: no wrangler, no workflow parse, no
# retention variables.
case "${1:-}" in
  -h | --help | help)
    sed -n '2,37p' "$0" | sed 's/^# \{0,1\}//'
    exit 0
    ;;
esac

BUCKET="${SCCACHE_BUCKET:-marula-ci-sccache}"
TEST_DAYS="${SCCACHE_TEST_RETENTION_DAYS:-14}"
PREVIEW_DAYS="${SCCACHE_PREVIEW_RETENTION_DAYS:-7}"
RELEASE_DAYS="${SCCACHE_RELEASE_RETENTION_DAYS:-30}"
ABORT_DAYS="${SCCACHE_MULTIPART_ABORT_DAYS:-7}"

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CI_WF="$REPO_ROOT/.github/workflows/ci.yml"
INSTALLER_WF="$REPO_ROOT/.github/workflows/release-installer.yml"

say() { printf '[r2-sccache] %s\n' "$*"; }
die() { printf '[r2-sccache] ERROR: %s\n' "$*" >&2; exit 1; }

TMP_JSON=""
cleanup_tmp() {
  if [ -n "$TMP_JSON" ]; then
    rm -f "$TMP_JSON"
    TMP_JSON=""
  fi
}
trap cleanup_tmp EXIT

for value in "$TEST_DAYS" "$PREVIEW_DAYS" "$RELEASE_DAYS" "$ABORT_DAYS"; do
  case "$value" in
    '' | *[!0-9]*) die "day counts must be positive integers, got '$value'" ;;
  esac
  [ "$value" -gt 0 ] || die "day counts must be positive integers, got '$value'"
done

# Normalise leading zeros: bash reads 014 as octal in arithmetic, which would
# write a 12-day expiry for a value the operator wrote as 14.
TEST_DAYS=$((10#$TEST_DAYS))
PREVIEW_DAYS=$((10#$PREVIEW_DAYS))
RELEASE_DAYS=$((10#$RELEASE_DAYS))
ABORT_DAYS=$((10#$ABORT_DAYS))

command -v wrangler >/dev/null 2>&1 ||
  die "wrangler is not on PATH (brew install wrangler, or npm i -g wrangler)"

# Platforms from the `build` job's matrix: one os/arch pair per list item,
# in either field order. A partial item fails the parse rather than dropping a
# platform, because `apply` replaces the whole rule set.
matrix_platforms() {
  awk '
    function flush() {
      if (os != "" && arch != "") print os "-" arch
      else if (os != "" || arch != "") incomplete = 1
      os = ""; arch = ""
    }
    /^  build:$/ { in_job = 1; next }
    in_job && /^  [A-Za-z0-9_-]+:$/ { in_job = 0 }
    in_job && /^        include:$/ { in_include = 1; next }
    in_include && /^          - / {
      flush()
      line = $0
      sub(/^ *- /, "", line)
      if (line ~ /^os:/) { sub(/^os: */, "", line); os = line }
      else if (line ~ /^arch:/) { sub(/^arch: */, "", line); arch = line }
      next
    }
    in_include && /^            os:/ { os = $0; sub(/^ *os: */, "", os); next }
    in_include && /^            arch:/ { arch = $0; sub(/^ *arch: */, "", arch); next }
    in_include && /^      [A-Za-z]/ { in_include = 0; flush() }
    END { flush(); if (incomplete) exit 2 }
  ' "$INSTALLER_WF"
}

# Normalise one SCCACHE_S3_KEY_PREFIX value the way YAML would read it: drop a
# trailing comment and matching outer quotes, so the script compares the value
# the workflow actually uses rather than a substring of its line.
normalize_prefix() {
  sed -e 's/[[:space:]]#.*$//' \
      -e 's/[[:space:]]*$//' \
      -e 's/^"\(.*\)"$/\1/' \
      -e "s/^'\(.*\)'$/\1/"
}

ci_prefixes="$(sed -n 's/^[[:space:]]*SCCACHE_S3_KEY_PREFIX:[[:space:]]*//p' "$CI_WF" | normalize_prefix | sort -u)"
[ -n "$ci_prefixes" ] || die "no SCCACHE_S3_KEY_PREFIX in $CI_WF"
[ "$(printf '%s\n' "$ci_prefixes" | grep -c .)" -eq 1 ] ||
  die "expected one SCCACHE_S3_KEY_PREFIX in $CI_WF, found: $ci_prefixes"
case "$ci_prefixes" in
  'sccache/'*[!a-zA-Z0-9._/-]*)
    die "ci.yml sccache prefix must be literal and under sccache/, got '$ci_prefixes'" ;;
  'sccache/'?*) ;;
  *) die "ci.yml sccache prefix must be literal and under sccache/, got '$ci_prefixes'" ;;
esac
TEST_PREFIX="$ci_prefixes"

installer_template="$(sed -n 's/^[[:space:]]*SCCACHE_S3_KEY_PREFIX:[[:space:]]*//p' "$INSTALLER_WF" | normalize_prefix | head -1)"
[ -n "$installer_template" ] || die "no SCCACHE_S3_KEY_PREFIX in $INSTALLER_WF"
# Pin the shape through the ref-type condition, then take both suffixes from
# the expression itself: a changed suffix must change the rules rather than
# slip past a check that only knows the static part of the prefix.
RELEASE_BASE="sccache/release-"
template_shape="sccache/release-\${{ matrix.os }}-\${{ matrix.arch }}-\${{ github.ref_type == 'tag' && "
case "$installer_template" in
  "$template_shape"*) ;;
  *) die "release-installer.yml sccache prefix changed shape, update this script: $installer_template" ;;
esac
# Prefix rules match by string prefix, so the test namespace and the release
# base must not contain one another in either direction.
case "$TEST_PREFIX" in
  "$RELEASE_BASE"*) die "ci.yml prefix '$TEST_PREFIX' overlaps the release namespaces" ;;
esac
case "$RELEASE_BASE" in
  "$TEST_PREFIX"*) die "ci.yml prefix '$TEST_PREFIX' contains the release namespaces" ;;
esac
suffixes="$(printf '%s\n' "$installer_template" |
  sed -n "s/.*&& '\([a-z0-9-]\{1,\}\)' || '\([a-z0-9-]\{1,\}\)'.*/\1 \2/p")"
[ -n "$suffixes" ] ||
  die "could not read the ref-type suffixes from $INSTALLER_WF: $installer_template"
TAG_SUFFIX="${suffixes%% *}"
PREVIEW_SUFFIX="${suffixes##* }"
if [[ "$TAG_SUFFIX" == "$PREVIEW_SUFFIX"* || "$PREVIEW_SUFFIX" == "$TAG_SUFFIX"* ]]; then
  die "tag and preview suffixes overlap in $INSTALLER_WF: '$TAG_SUFFIX', '$PREVIEW_SUFFIX'"
fi

if ! PLATFORMS="$(matrix_platforms | sort -u)"; then
  die "could not parse every entry of the build matrix in $INSTALLER_WF"
fi
[ -n "$PLATFORMS" ] || die "could not read the build matrix from $INSTALLER_WF"
for platform in $PLATFORMS; do
  case "$platform" in
    '' | *[!a-z0-9-]*) die "unexpected platform '$platform' in $INSTALLER_WF" ;;
  esac
done

# prefix:days, one entry per rule this bucket should have.
RULE_PAIRS=()
RULE_PAIRS+=("$TEST_PREFIX:$TEST_DAYS")
for platform in $PLATFORMS; do
  RULE_PAIRS+=("sccache/release-$platform-$PREVIEW_SUFFIX:$PREVIEW_DAYS")
  RULE_PAIRS+=("sccache/release-$platform-$TAG_SUFFIX:$RELEASE_DAYS")
done

list_rules() {
  local out
  if ! out="$(wrangler r2 bucket lifecycle list "$BUCKET" 2>&1)"; then
    printf '%s\n' "$out" >&2
    die "could not read lifecycle rules for '$BUCKET'"
  fi
  # Strip ANSI colour so the field greps below match under a TTY too.
  printf '%s\n' "$out" | sed $'s/\x1b\\[[0-9;]*m//g'
}

# One TSV line per rule: prefix<TAB>enabled<TAB>action.
rules_as_tsv() {
  awk '
    BEGIN { RS = ""; FS = "\n" }
    {
      prefix = ""; enabled = ""; action = ""
      for (i = 1; i <= NF; i++) {
        line = $i
        if (line ~ /^prefix:/)  { sub(/^prefix:[ \t]*/, "", line);  prefix = line }
        if (line ~ /^enabled:/) { sub(/^enabled:[ \t]*/, "", line); enabled = line }
        if (line ~ /^action:/)  { sub(/^action:[ \t]*/, "", line);  action = line }
      }
      if (action != "") print prefix "\t" enabled "\t" action
    }
  '
}

count_lines() { wc -l | tr -d ' '; }

check() {
  local out tsv drift=0 pair prefix days matches total expiry_count abort_count rule_count
  out="$(list_rules)"
  tsv="$(printf '%s\n' "$out" | rules_as_tsv)"

  for pair in "${RULE_PAIRS[@]}"; do
    prefix="${pair%:*}"
    days="${pair##*:}"
    matches="$(printf '%s\n' "$tsv" |
      awk -F'\t' -v p="$prefix" -v a="Expire objects after $days days" \
        '$1 == p && $2 == "Yes" && $3 == a' | count_lines)"
    total="$(printf '%s\n' "$tsv" | awk -F'\t' -v p="$prefix" '$1 == p' | count_lines)"
    if [ "$matches" -ne 1 ] || [ "$total" -ne 1 ]; then
      printf '[r2-sccache] expected one enabled rule for %s (%s days), found %s at that prefix, %s matching the duration\n' \
        "$prefix" "$days" "$total" "$matches" >&2
      drift=1
    fi
  done

  expiry_count="$(printf '%s\n' "$tsv" | awk '/Expire objects (after|on)/ { n++ } END { print n + 0 }')"
  if [ "$expiry_count" -ne "${#RULE_PAIRS[@]}" ]; then
    printf '[r2-sccache] expected %s expiry rules, found %s; rules:\n' \
      "${#RULE_PAIRS[@]}" "$expiry_count" >&2
    printf '%s\n' "$tsv" | awk -F'\t' '$3 != "" { printf "  %-42s %s (%s)\n", $1, $3, $2 }' >&2
    drift=1
  fi

  abort_count="$(printf '%s\n' "$tsv" | awk -F'\t' -v a="Abort incomplete multipart uploads after $ABORT_DAYS days" \
    '($1 == "(all prefixes)" || $1 == "") && $2 == "Yes" && $3 == a { n++ } END { print n + 0 }')"
  if [ "$abort_count" -ne 1 ]; then
    printf '[r2-sccache] expected one enabled bucket-wide rule: Abort incomplete multipart uploads after %s days, found %s\n' \
      "$ABORT_DAYS" "$abort_count" >&2
    drift=1
  fi

  rule_count="$(printf '%s\n' "$tsv" | awk 'NF { n++ } END { print n + 0 }')"
  if [ "$rule_count" -ne $((${#RULE_PAIRS[@]} + 1)) ]; then
    printf '[r2-sccache] expected %s rules in total, found %s; rules:\n' \
      "$((${#RULE_PAIRS[@]} + 1))" "$rule_count" >&2
    printf '%s\n' "$tsv" | awk -F'\t' '$3 != "" { printf "  %-42s %s (%s)\n", $1, $3, $2 }' >&2
    drift=1
  fi

  if [ "$drift" -ne 0 ]; then
    die "'$BUCKET' does not match the policy; run: scripts/r2-sccache-lifecycle.sh apply"
  fi
  say "'$BUCKET' matches the policy (${#RULE_PAIRS[@]} expiry rules: test ${TEST_DAYS}d, preview ${PREVIEW_DAYS}d, release ${RELEASE_DAYS}d)"
}

apply() {
  local pair prefix days id first=1 index
  TMP_JSON="$(mktemp "${TMPDIR:-/tmp}/r2-lifecycle.XXXXXX")" ||
    die "could not create a temporary file"

  emit_rule() { # <id> <prefix> <days>
    if [ "$first" -eq 0 ]; then printf ',\n'; fi
    first=0
    cat <<JSON
    {
      "id": "$1",
      "enabled": true,
      "conditions": { "prefix": "$2" },
      "deleteObjectsTransition": {
        "condition": { "type": "Age", "maxAge": $(($3 * 86400)) }
      }
    }
JSON
  }

  # The API replaces the whole configuration, so every rule is written on every
  # apply: this is idempotent and cannot leave a stale rule behind. The index
  # keeps IDs unique across prefixes whose slugs collide ("/" and "." both
  # become "-"), which the API rejects.
  {
    printf '{\n  "rules": [\n'
    index=0
    for pair in "${RULE_PAIRS[@]}"; do
      index=$((index + 1))
      prefix="${pair%:*}"
      days="${pair##*:}"
      id="expire-$index-$(printf '%s' "$prefix" | tr '/.' '--')"
      emit_rule "$id" "$prefix" "$days"
    done
    printf ',\n'
    cat <<JSON
    {
      "id": "abort-incomplete-multipart",
      "enabled": true,
      "conditions": { "prefix": "" },
      "abortMultipartUploadsTransition": {
        "condition": { "type": "Age", "maxAge": $((ABORT_DAYS * 86400)) }
      }
    }
JSON
    printf '  ]\n}\n'
  } >"$TMP_JSON"

  say "setting lifecycle on '$BUCKET': ${#RULE_PAIRS[@]} expiry rules (test ${TEST_DAYS}d, preview ${PREVIEW_DAYS}d, release ${RELEASE_DAYS}d), ${ABORT_DAYS}d multipart abort"
  wrangler r2 bucket lifecycle set "$BUCKET" --file "$TMP_JSON" -y
  cleanup_tmp
  check
}

case "${1:-check}" in
  check) check ;;
  apply) apply ;;
  *) die "unknown command '${1:-}'; use: check | apply" ;;
esac
