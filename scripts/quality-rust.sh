#!/usr/bin/env bash
# quality-rust.sh — Rust coverage as a trend line, never a merge gate.
#
# Why opt-in: `cargo llvm-cov` instruments the build (`-C instrument-coverage`),
# and instrumented artifacts are a separate set from the shared cache this repo
# relies on. A `--workspace` run is a full cold rebuild on the order of the
# ~15 GB the build rules already budget for. So this script is package-scoped by
# default and is expected to run nightly or on demand, not on a pull request.
#
#   scripts/quality-rust.sh                       # core-domain
#   scripts/quality-rust.sh -p core-domain -p core-billing
#   scripts/quality-rust.sh --output coverage/rust.json
#   scripts/quality-rust.sh --status              # report, run nothing
#
# `core-api/src/auth` cannot be covered on its own with a package filter: a
# `-p core-api` run instruments the whole crate. That is the honest scope, and
# it is why the default stays on the domain crate.
#
# Exit codes: 0 coverage written (or --status reported), 1 a real failure,
# 2 llvm-cov is not installed (only without --status, so a caller can tell the
# difference between "not measured" and "measured zero").
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

PACKAGES=("core-domain")
OUTPUT="coverage/rust.json"
STATUS=0

while [ $# -gt 0 ]; do
  case "$1" in
    -p|--package)
      shift
      [ $# -gt 0 ] || { echo "quality-rust: $0 needs a package name" >&2; exit 1; }
      # The first -p replaces the default rather than adding to it.
      if [ ${#PACKAGES[@]} -eq 1 ] && [ "${PACKAGES[0]}" = "core-domain" ] && [ -z "${SEEN_PACKAGE:-}" ]; then
        PACKAGES=()
      fi
      SEEN_PACKAGE=1
      PACKAGES+=("$1")
      ;;
    -o|--output)
      shift
      [ $# -gt 0 ] || { echo "quality-rust: --output needs a path" >&2; exit 1; }
      OUTPUT="$1"
      ;;
    --status) STATUS=1 ;;
    -h|--help)
      # `$0` may be relative (`../../scripts/quality-rust.sh`); the `cd` above
      # has already moved the working directory, so resolve against ROOT.
      sed -n '2,20p' "$ROOT/scripts/quality-rust.sh" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "quality-rust: unknown argument: $1" >&2
      exit 1
      ;;
  esac
  shift
done

if ! command -v cargo-llvm-cov >/dev/null 2>&1 && ! cargo llvm-cov --version >/dev/null 2>&1; then
  if [ "$STATUS" -eq 1 ]; then
    echo "Rust coverage: not run — cargo-llvm-cov is not installed."
    echo "Rust coverage: install with 'cargo install cargo-llvm-cov' (and rustup component add llvm-tools-preview)."
    exit 0
  fi
  echo "quality-rust: cargo-llvm-cov is not installed." >&2
  echo "  cargo install cargo-llvm-cov && rustup component add llvm-tools-preview" >&2
  # A report from an earlier run must not stand in for this failed measurement.
  rm -f "$OUTPUT"
  exit 2
fi

ARGS=()
for pkg in "${PACKAGES[@]}"; do
  ARGS+=(-p "$pkg")
done

echo "Rust coverage: ${PACKAGES[*]} → $OUTPUT (instrumented build; expect a cold compile)"
if [ "$STATUS" -eq 1 ]; then
  echo "Rust coverage would run: CARGO_TARGET_DIR=${QUALITY_RUST_TARGET_DIR:-target/coverage} cargo llvm-cov ${ARGS[*]} --json --summary-only --output-path $OUTPUT"
  exit 0
fi

mkdir -p "$(dirname "$OUTPUT")"
# A stale report must never stand in for a failed measurement.
rm -f "$OUTPUT" || exit 1
# Isolate the instrumented build from any shared cache. Two cargo runs that
# share one target dir can treat a peer's artifact as fresh for a package this
# checkout changed, and coverage compiles a second, differently-flagalled set,
# so a shared dir pays for both copies. The override is respected for a caller
# that has deliberately arranged otherwise.
export CARGO_TARGET_DIR="${QUALITY_RUST_TARGET_DIR:-target/coverage}"
# --summary-only pairs with --json: on its own it prints the human table, which
# a trend line cannot read.
cargo llvm-cov "${ARGS[@]}" --json --summary-only --output-path "$OUTPUT"
status=$?
if [ "$status" -ne 0 ]; then
  # A partial report must not stand in for a measurement that failed.
  rm -f "$OUTPUT"
  exit 1
fi

# shellcheck disable=SC2016 # the JS reads process.argv; no shell expansion wanted
node -e '
const fs = require("fs");
const file = process.argv[1];
const data = JSON.parse(fs.readFileSync(file, "utf8"));
const t = data.data?.[0]?.totals ?? data.totals ?? {};
const pct = (m) => typeof m?.percent === "number" ? `${m.percent.toFixed(1)}%` : "n/a";
console.log(`Rust coverage: lines ${pct(t.lines)} · functions ${pct(t.functions)} · regions ${pct(t.regions)}`);
' "$OUTPUT"
