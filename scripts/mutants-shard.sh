#!/usr/bin/env bash
# Print the cargo-mutants shard for this scheduled run, as `k/N`.
#
# The nightly trend runs one shard per run: the decision layer is ~604 mutants
# at ~129 s each, which is about 21 hours, and the job clock is 240 minutes. A
# shard of ~50 fits the clock with room for the cold baseline build, so a full
# sweep takes N nights. Selection is deterministic and cheap to reproduce:
#
#   k = (days since the Unix epoch, UTC) mod N
#
# Every shard is visited once per N days, the cycle carries across New Year
# (a day-of-year counter would wrap and replay the first shards), and a second
# run on the same UTC day asks for the same slice. A manual dispatch can
# override the choice with `MARULA_MUTANTS_SHARD` (or the first argument) as
# `k/N`, which is also how a maintainer re-runs one shard out of cycle.
#
# This script only prints the selector. It does not shard a diff run: the caller
# must pass it to a `--full` run, and `mutants-diff.sh` rejects `--shard` on a
# diff.
#
# Usage:
#   scripts/mutants-shard.sh                  # today, 12 shards
#   scripts/mutants-shard.sh 3/12             # explicit
#   MARULA_MUTANTS_SHARD=3/12 scripts/mutants-shard.sh
#   scripts/mutants-shard.sh 5/16             # same day, 16 shards
set -euo pipefail

TOTAL_SHARDS=12
FROM_ENV=${MARULA_MUTANTS_SHARD:-}
value=${1:-$FROM_ENV}

die() {
  echo "[mutants-shard] $1" >&2
  exit 1
}

if [ -n "$value" ]; then
  printf '%s' "$value" | grep -Eq '^[0-9]+/[0-9]+$' \
    || die "expected k/N, got '$value'."
  k=$((10#${value%%/*}))
  n=$((10#${value##*/}))
else
  n=$TOTAL_SHARDS
  # A continuous UTC day number, not day-of-year: the year boundary would
  # otherwise replay the first shards and skip the last ones of the cycle.
  day=$(( $(date -u +%s) / 86400 ))
  k=$(( day % n ))
fi

[ "$n" -ge 1 ] || die "the shard count must be at least 1, got $n."
[ "$k" -ge 0 ] || die "the shard index must not be negative, got $k."
[ "$k" -lt "$n" ] || die "the shard index $k must be below the count $n."

printf '%s/%s\n' "$k" "$n"
