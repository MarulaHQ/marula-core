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
# The scheduled trend runs one shard per night (`--shard k/N`, chosen by
# `scripts/mutants-shard.sh`), because the scheduled decision layer is about 604
# mutants at ~129 s each and the job clock is 240 minutes. A full sweep takes
# N nights. Sharding only applies to `--full`: a diff run must see every mutant
# the diff selects, so passing `--shard` there is rejected rather than silently
# dropping half the question.
#
# Every run also writes `packages.json` and one `packages-trend.tsv` row per
# package, attributed through the path prefixes in `.cargo/mutants-floors.json`.
# A shard is a contiguous slice of the sorted mutant list, not a sample of every
# package, so those rows are inputs to the monthly floor check, which sums a
# complete cycle; they are not a per-package verdict on their own.
#
# The `trend.tsv` row also records the package scope it ran with and a digest of
# the whole mutant list it ran against. The floor check reads both: a cycle only
# sums shards that share one scope (the scheduled two-package run, not a
# single-package baseline) and one inventory, so a shard that ran before a
# mutant was added or removed cannot be counted as part of the cycle.
#
# A run stopped by SIGINT/SIGTERM publishes the outcomes already written as a
# trend row marked `partial`. cargo-mutants appends caught/missed/timeout/
# unviable lists as each mutant finishes, so the counts survive a cancel even
# though the process did not reach a verdict. A signal before the baseline
# produces no outcomes and no row: a row of zeros would read as a regression
# the tests never measured.
#
# Usage:
#   scripts/mutants-diff.sh                     # diff origin/main...HEAD
#   scripts/mutants-diff.sh origin/release      # another base
#   scripts/mutants-diff.sh origin/main --package core-domain
#   scripts/mutants-diff.sh --full --package core-domain --package core-billing
#                                               # the scheduled trend run
#   scripts/mutants-diff.sh --full --package core-domain --package core-billing \
#     --shard 3/12                              # one shard of that run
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

# Read the shard and the package scope out of the arguments for the trend row.
# cargo-mutants gets the flags unchanged; this only records which slice and which
# packages the row describes. The monthly floor check compares the scope with
# the cycle's, so a row from a single-package baseline can never stand in for a
# scheduled shard.
SHARD="-"
SCOPE_ARGS=()
packages=()
want_shard=0
want_package=0
for arg in "$@"; do
  if [ "$want_shard" = "1" ]; then
    SHARD=$arg
    want_shard=0
    continue
  fi
  if [ "$want_package" = "1" ]; then
    packages+=("$arg")
    SCOPE_ARGS+=(--package "$arg")
    want_package=0
    continue
  fi
  case "$arg" in
    --shard) want_shard=1 ;;
    --shard=*) SHARD=${arg#--shard=} ;;
    --package) want_package=1 ;;
    --package=*)
      packages+=("${arg#--package=}")
      SCOPE_ARGS+=("$arg")
      ;;
    *) SCOPE_ARGS+=("$arg") ;;
  esac
done
if [ "$want_shard" = "1" ]; then
  echo "[mutants] --shard needs a k/N value." >&2
  exit 2
fi
if [ "$want_package" = "1" ]; then
  echo "[mutants] --package needs a package name." >&2
  exit 2
fi
# `-` means no --package flag: the run followed examine_globs over the whole
# workspace, so it has no cycle scope to share.
SCOPE="-"
if [ "${#packages[@]}" -gt 0 ]; then
  SCOPE=$(printf '%s\n' "${packages[@]}" | LC_ALL=C sort -u | tr '\n' '+' | sed 's/+$//')
fi
if [ "$SHARD" != "-" ]; then
  if [ "$FULL" != "1" ]; then
    echo "[mutants] --shard is for the scheduled trend; a diff run must see every mutant the diff selects." >&2
    exit 2
  fi
  if ! printf '%s' "$SHARD" | grep -Eq '^[0-9]+/[0-9]+$'; then
    echo "[mutants] --shard must look like k/N, got '$SHARD'." >&2
    exit 2
  fi
  shard_k=$((10#${SHARD%%/*}))
  shard_n=$((10#${SHARD##*/}))
  if [ "$shard_n" -lt 1 ] || [ "$shard_k" -ge "$shard_n" ]; then
    echo "[mutants] --shard k/N needs 0 <= k < N, got '$SHARD'." >&2
    exit 2
  fi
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
LIST=""
SCRATCH=""
# shellcheck disable=SC2329 # invoked by the EXIT trap below
cleanup() {
  rm -f "$DIFF" "$LIST"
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
  if [ "$SHARD" = "-" ]; then
    echo "  full run (config examine_globs)"
  else
    echo "  full run, shard $SHARD (config examine_globs)"
  fi
else
  git diff --stat "$BASE...HEAD" | tail -1
fi
echo "[mutants] worktree $SCRATCH, target cache $TARGET, evidence $OUT"

# The monthly floor check sums a cycle of shards, which is sound only when every
# shard ran against the same mutant inventory. Record a digest of the run's whole
# mutant list, taken without --shard: `--list` parses the source and builds
# nothing, and adding or removing a mutant changes the digest, so the check can
# refuse to sum shards from different sources. A full run's list is the cycle's
# inventory; a diff run selects from its diff and has no cycle to share.
INVENTORY="-"
if [ "$FULL" = "1" ]; then
  mkdir -p "$OUT"
  LIST=$(mktemp "${TMPDIR:-/tmp}/marula-mutants-list.XXXXXX")
  list_cmd=(cargo mutants --list --colors=never)
  # bash 3.2 expands an empty array as unbound under `set -u`.
  if [ "${#SCOPE_ARGS[@]}" -gt 0 ]; then
    list_cmd+=("${SCOPE_ARGS[@]}")
  fi
  if ( cd "$SCRATCH" && exec "${list_cmd[@]}" ) >"$LIST" 2>"$OUT/mutants-list.err"; then
    INVENTORY=$(python3 - "$LIST" <<'PY'
import hashlib
import sys

with open(sys.argv[1], encoding="utf-8", errors="replace") as handle:
    names = sorted({line.strip() for line in handle if line.strip()})
digest = hashlib.sha256("\n".join(names).encode("utf-8")).hexdigest()[:16]
print(f"{len(names)}:{digest}")
PY
)
    cp "$LIST" "$OUT/mutants-list.txt"
  else
    echo "[mutants] warning: could not list the mutants for an inventory identity (see $OUT/mutants-list.err); this run cannot supply a cycle shard." >&2
  fi
fi

# A cancelled job reaches this script as SIGINT or SIGTERM. Forward it to
# cargo-mutants and its subprocess groups, and keep the shell alive long
# enough to count what was written. A second signal is ignored so the cleanup
# runs once.
MUT_PID=""
MUT_GROUPS=""
INTERRUPTED=""
# cargo-mutants runs each subprocess in its own process group
# (src/process/unix.rs `configure_command`). Signalling only MUT_PID leaves a
# test process that ignores SIGTERM alive when the parent is force-killed
# below, and it can then write to the target cache or database the next run
# uses. The direct children are those group leaders; killing the group covers
# their rustc/test descendants.
# shellcheck disable=SC2329 # invoked by the traps below
signal_groups() {
  sig=$1
  # shellcheck disable=SC2086 # newline-separated PIDs, split on purpose
  for pg in $MUT_GROUPS; do
    kill -"$sig" -- "-$pg" 2>/dev/null || true
  done
}
# shellcheck disable=SC2329 # invoked by the traps below
forward_signal() {
  sig=$1
  if [ -n "$INTERRUPTED" ]; then
    return 0
  fi
  INTERRUPTED=$sig
  if [ -n "$MUT_PID" ]; then
    MUT_GROUPS=$(pgrep -P "$MUT_PID" 2>/dev/null || true)
    signal_groups "$sig"
    kill -"$sig" "$MUT_PID" 2>/dev/null || true
  fi
}
trap 'forward_signal INT' INT
trap 'forward_signal TERM' TERM

MUT_ARGS=(mutants)
if [ "$FULL" != "1" ]; then
  MUT_ARGS+=(--in-diff "$DIFF")
fi
MUT_ARGS+=(--in-place --output "$OUT" "$@")

(
  cd "$SCRATCH"
  exec env CARGO_TARGET_DIR="$TARGET" cargo "${MUT_ARGS[@]}"
) &
MUT_PID=$!
# The signal can land between launch and the assignment above.
if [ -n "$INTERRUPTED" ]; then
  kill -"$INTERRUPTED" "$MUT_PID" 2>/dev/null || true
fi

rc=0
wait "$MUT_PID" || rc=$?

if [ -n "$INTERRUPTED" ]; then
  # cargo-mutants writes each outcome as it finishes, so this waits only for
  # it to stop, not for a verdict. Keep the grace short: a cancelled GitHub
  # step is killed seconds after the signal, and the partial row has to be on
  # disk before that. A stuck child is killed rather than waited on.
  n=0
  while kill -0 "$MUT_PID" 2>/dev/null && [ "$n" -lt 3 ]; do
    sleep 1
    n=$((n + 1))
  done
  # A child spawned during the grace is still a direct descendant now.
  if [ -n "$MUT_PID" ]; then
    MUT_GROUPS="$MUT_GROUPS $(pgrep -P "$MUT_PID" 2>/dev/null || true)"
  fi
  # Kill the captured groups even if the parent already exited: the point is
  # the grandchildren that outlived it.
  signal_groups KILL
  if kill -0 "$MUT_PID" 2>/dev/null; then
    kill -KILL "$MUT_PID" 2>/dev/null || true
  fi
  wait "$MUT_PID" 2>/dev/null || true
  case "$INTERRUPTED" in
    INT) rc=130 ;;
    TERM) rc=143 ;;
  esac
fi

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
outcomes=$((viable + unviable))
pct="n/a"
if [ "$viable" -gt 0 ]; then
  pct=$(awk -v c="$caught" -v v="$viable" 'BEGIN { printf "%.1f", 100 * c / v }')
fi

# A per-package row next to the aggregate trend. The monthly floor check reads
# a complete cycle of these through the artifacts, so the attribution happens
# here, where the outcome lists and the floors file are both local. A run that
# produced no outcome writes no row: an empty package set would read as a
# measured zero.
FLOORS=${MARULA_MUTANTS_FLOORS:-$ROOT/.cargo/mutants-floors.json}
PACKAGES=$OUT/packages.json
if [ "$outcomes" -gt 0 ]; then
  if python3 "$ROOT/scripts/mutants-packages.py" --out "$RESULTS" --floors "$FLOORS" \
      >"$PACKAGES" 2>"$OUT/packages.err"; then
    PTrend="$(dirname "$OUT")/packages-trend.tsv"
    if [ ! -s "$PTrend" ]; then
      printf 'date\tcommit\tshard\tpackage\tcaught\tmissed\ttimeout\tunviable\tviable\tmutants_pct\n' >>"$PTrend"
    fi
    python3 - "$PACKAGES" "$STAMP" "$(git rev-parse --short HEAD)" "$SHARD" >>"$PTrend" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    data = json.load(handle)
for package, counts in sorted(data.get("packages", {}).items()):
    print(
        "\t".join(
            str(value)
            for value in (
                sys.argv[2],
                sys.argv[3],
                sys.argv[4],
                package,
                counts["caught"],
                counts["missed"],
                counts["timeout"],
                counts["unviable"],
                counts["viable"],
                "n/a" if counts["mutants_pct"] is None else counts["mutants_pct"],
            )
        )
    )
PY
    unmapped=$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1])).get("unmapped", [])))' "$PACKAGES")
    if [ "$unmapped" != "0" ]; then
      echo "[mutants] warning: $unmapped outcome(s) matched no package in $FLOORS; see $PACKAGES" >&2
    fi
  else
    echo "[mutants] warning: could not attribute outcomes to packages (see $OUT/packages.err); the aggregate row is still recorded." >&2
  fi
fi

TREND="$(dirname "$OUT")/trend.tsv"
# One writer for both statuses so a complete and a partial row cannot drift.
publish_trend() {
  status=$1
  header=$'date\tcommit\tbase\tcaught\tmissed\ttimeout\tunviable\tviable\tmutants_pct\tstatus\tshard\tscope\tinventory'
  if [ -s "$TREND" ] && [ "$(head -1 "$TREND")" != "$header" ]; then
    mv "$TREND" "$(dirname "$OUT")/trend-legacy-$STAMP.tsv"
    echo "[mutants] moved the previous trend columns to trend-legacy-$STAMP.tsv" >&2
  fi
  [ -s "$TREND" ] || printf '%s\n' "$header" >>"$TREND"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$STAMP" "$(git rev-parse --short HEAD)" "$BASE" \
    "$caught" "$missed" "$timeout" "$unviable" "$viable" "$pct" "$status" \
    "$SHARD" "$SCOPE" "$INVENTORY" >>"$TREND"
}

# A trend line only exists for a run that produced a verdict. Exit 4 (failing
# baseline) or 5 (diff/tree mismatch) would otherwise append a row of zeros and
# read as a regression the tests never measured. A signal-interrupted run keeps
# the outcomes it wrote and says so in the status column.
case "$rc" in
  0|2|3)
    publish_trend complete
    ;;
  *)
    if [ -n "$INTERRUPTED" ] && [ "$outcomes" -gt 0 ]; then
      publish_trend partial
      echo "[mutants] SIG$INTERRUPTED stopped the run after $outcomes outcome(s); the trend row is partial, not a verdict." >&2
    elif [ -n "$INTERRUPTED" ]; then
      echo "[mutants] SIG$INTERRUPTED arrived before any mutant produced an outcome; no trend row." >&2
    fi
    ;;
esac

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
  130|143)
    echo "[mutants] the run was interrupted (exit $rc); the partial row is recorded." >&2
    exit "$rc"
    ;;
  *)
    echo "[mutants] the run did not produce a verdict (exit $rc); see $RESULTS." >&2
    exit "$rc"
    ;;
esac
