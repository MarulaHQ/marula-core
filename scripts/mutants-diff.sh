#!/usr/bin/env bash
# Diff-scoped mutation pass: which tests would notice a change to this diff?
#
# `cargo-mutants --in-diff` narrows WHICH mutants run, not what gets built, so
# the build cost is the same as a full run. Three consequences shape this script:
#
#   - It runs one mutant at a time. `--jobs` is deliberately absent: this script
#     points every mutant at one shared CARGO_TARGET_DIR (below) and CI gives
#     every mutant the same MARULA_TEST_DATABASE_URL. Concurrent jobs would copy
#     the tree per job and then build the same path-package test executable into
#     the one target dir, so one job can relink while another is about to run
#     it; suites that reset the schema (connector_conformance drops `public`
#     CASCADE on bootstrap) would also delete each other's fixtures. Either race
#     records another mutant's outcome as this mutant's verdict. Parallelism
#     needs a target dir and a database per job first.
#   - It runs in a throwaway git worktree with `--in-place`, never in the
#     caller's tree. cargo-mutants rewrites source under `--in-place`; a lane
#     worktree that also hosts a booted stack must not be mutated underneath it.
#   - It points CARGO_TARGET_DIR at one cache shared across runs
#     (`.kilo/target-mutants` by default, or MARULA_MUTANTS_TARGET_DIR). A cold
#     workspace build per run is the cost this avoids.
#
# Survivors and timeouts are findings, not failures: the plan publishes
# mutation numbers as trends and never gates a merge on them. The script exits
# non-zero only when the run could not produce a verdict (bad diff, failing
# baseline, tool error), so CI can tell "12 survivors recorded" from "the tool
# never ran".
#
# Usage:
#   scripts/mutants-diff.sh                     # diff origin/main...HEAD
#   scripts/mutants-diff.sh origin/release      # another base
#   scripts/mutants-diff.sh origin/main --package core-domain
#   scripts/mutants-diff.sh --full --package core-domain --package core-billing
#                                               # the scheduled trend run
#
# Reports land in design/qa-q4-contract/mutants/<utc-stamp>/ (gitignored).
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$ROOT"

BASE=origin/main
FULL=0
if [ "${1:-}" = "--full" ]; then
  FULL=1
  shift
elif [ $# -gt 0 ] && [ "${1#-}" = "$1" ]; then
  BASE=$1
  shift
fi

command -v cargo-mutants >/dev/null 2>&1 || {
  echo "[mutants] cargo-mutants is not on PATH." >&2
  echo "[mutants] install it once: cargo install cargo-mutants --locked" >&2
  exit 1
}

git rev-parse --verify --quiet "$BASE^{commit}" >/dev/null || {
  echo "[mutants] base '$BASE' is not a commit in this checkout." >&2
  echo "[mutants] fetch it first (git fetch origin) or name a local ref." >&2
  exit 1
}

if ! git diff --quiet || ! git diff --cached --quiet; then
  echo "[mutants] the tree has uncommitted changes; mutagenesis belongs to a committed diff." >&2
  echo "[mutants] commit first, or stash deliberately, then re-run." >&2
  exit 1
fi

STAMP=$(date -u +%Y%m%dT%H%M%SZ)
EVIDENCE=${MARULA_EVIDENCE_DIR:-$ROOT/design/qa-q4-contract}
case "$EVIDENCE" in
  /*) ;;
  *) EVIDENCE=$ROOT/$EVIDENCE ;;
esac
OUT=$EVIDENCE/mutants/$STAMP
mkdir -p "$(dirname "$OUT")"

DIFF=$(mktemp "${TMPDIR:-/tmp}/marula-mutants-diff.XXXXXX")
SCRATCH=""
# shellcheck disable=SC2329 # invoked by the EXIT trap below
cleanup() {
  rm -f "$DIFF"
  if [ -n "$SCRATCH" ] && [ -d "$SCRATCH" ]; then
    git worktree remove --force "$SCRATCH" >/dev/null 2>&1 \
      || echo "[mutants] warning: could not remove the scratch worktree at $SCRATCH" >&2
  fi
}
trap cleanup EXIT

if [ "$FULL" = "1" ]; then
  echo "[mutants] full run: the config's examine_globs decide the scope."
else
  git diff "$BASE...HEAD" >"$DIFF"
  if [ ! -s "$DIFF" ]; then
    echo "[mutants] $BASE...HEAD is empty; nothing to mutate."
    exit 0
  fi
fi

SCRATCH=$(mktemp -d "${TMPDIR:-/tmp}/marula-mutants-tree.XXXXXX")
rmdir "$SCRATCH"
git worktree add --detach "$SCRATCH" HEAD >/dev/null

TARGET=${MARULA_MUTANTS_TARGET_DIR:-$ROOT/.kilo/target-mutants}
mkdir -p "$TARGET"

echo "[mutants] base $BASE, head $(git rev-parse --short HEAD), scope:"
if [ "$FULL" = "1" ]; then
  echo "  full run (config examine_globs)"
else
  git diff --stat "$BASE...HEAD" | tail -1
fi
echo "[mutants] worktree $SCRATCH, target cache $TARGET, evidence $OUT"

rc=0
(
  cd "$SCRATCH"
  if [ "$FULL" = "1" ]; then
    CARGO_TARGET_DIR="$TARGET" cargo mutants \
      --in-place \
      --output "$OUT" \
      "$@"
  else
    CARGO_TARGET_DIR="$TARGET" cargo mutants \
      --in-diff "$DIFF" \
      --in-place \
      --output "$OUT" \
      "$@"
  fi
) || rc=$?

# cargo-mutants creates its result lists inside `mutants.out` under the
# directory named by --output.
RESULTS=$OUT/mutants.out
count() {
  if [ -f "$RESULTS/$1" ]; then
    wc -l <"$RESULTS/$1" | tr -d ' '
  else
    echo 0
  fi
}

caught=$(count caught.txt)
missed=$(count missed.txt)
timeout=$(count timeout.txt)
unviable=$(count unviable.txt)
viable=$((caught + missed + timeout))
pct="n/a"
if [ "$viable" -gt 0 ]; then
  pct=$(awk -v c="$caught" -v v="$viable" 'BEGIN { printf "%.1f", 100 * c / v }')
fi

# A trend line only exists for a run that produced a verdict. Exit 4 (failing
# baseline) or 5 (diff/tree mismatch) would otherwise append a row of zeros and
# read as a regression the tests never measured.
if [ "$rc" -eq 0 ] || [ "$rc" -eq 2 ] || [ "$rc" -eq 3 ]; then
  TREND="$(dirname "$OUT")/trend.tsv"
  [ -s "$TREND" ] || printf 'date\tcommit\tbase\tcaught\tmissed\ttimeout\tunviable\tviable\tmutants_pct\n' >>"$TREND"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$STAMP" "$(git rev-parse --short HEAD)" "$BASE" \
    "$caught" "$missed" "$timeout" "$unviable" "$viable" "$pct" >>"$TREND"
fi

echo "[mutants] caught $caught, missed $missed, timeout $timeout, unviable $unviable ($pct% of viable)"
if [ -s "$RESULTS/missed.txt" ]; then
  echo "[mutants] survivors (a test gap each):"
  sed 's/^/  /' "$RESULTS/missed.txt"
fi

case "$rc" in
  0)
    echo "[mutants] every viable mutant was caught."
    exit 0
    ;;
  2|3)
    # Survivors or timeouts: the run produced its verdict. Recorded as a trend,
    # deliberately not a gate.
    exit 0
    ;;
  *)
    echo "[mutants] the run did not produce a verdict (exit $rc); see $RESULTS." >&2
    exit "$rc"
    ;;
esac
