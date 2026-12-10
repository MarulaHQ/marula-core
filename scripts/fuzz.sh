#!/usr/bin/env bash
# Run one fuzz target against the pinned nightly toolchain.
#
# The rest of the repository pins `stable` in the root `rust-toolchain.toml`;
# `cargo fuzz` needs `-Zsanitizer`, so this crate pins a dated nightly in
# `fuzz/rust-toolchain.toml` and this script is the only supported way to run
# it. It reads that file rather than carrying a second number.
#
#   scripts/fuzz.sh <target> [--self-test]
#   FUZZ_SECONDS=120 scripts/fuzz.sh import_parsers
#
# Targets: import_parsers, webhook_receiver, attachment_sniffing.
# Crash inputs land in fuzz/artifacts/<target>/ and are git-ignored; a crash
# that matters is copied into fuzz/corpus/<target>/ as a regression seed.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
PIN_FILE="$ROOT/fuzz/rust-toolchain.toml"
CORPUS="$ROOT/fuzz/corpus"
TARGETS=(import_parsers webhook_receiver attachment_sniffing)
DEFAULT_SECONDS=300

usage() {
  cat <<'EOF'
Usage: scripts/fuzz.sh <target> [--self-test]

Targets:
  import_parsers       parse_csv_chunk, parse_json_chunk and build_specs
  webhook_receiver     signature framing, acceptance window, envelope decode
  attachment_sniffing  extension, magic bytes and declared content type

Environment:
  FUZZ_SECONDS   seconds per run (default 300)
EOF
}

die() {
  echo "scripts/fuzz.sh: $*" >&2
  exit 1
}

pin_channel() {
  sed -n 's/^channel[[:space:]]*=[[:space:]]*"\([^"]*\)"[[:space:]]*$/\1/p' "$PIN_FILE" | head -n 1
}

known_target() {
  local candidate="$1" target
  for target in "${TARGETS[@]}"; do
    [[ "$target" == "$candidate" ]] && return 0
  done
  return 1
}

self_test() {
  local failures=0 toolchain target source
  toolchain="$(pin_channel)"
  if [[ "$toolchain" != nightly-* ]]; then
    echo "self-test: fuzz/rust-toolchain.toml must pin a dated nightly (got '${toolchain}')" >&2
    failures=$((failures + 1))
  fi
  for target in "${TARGETS[@]}"; do
    source="$ROOT/fuzz/fuzz_targets/$target.rs"
    [[ -f "$source" ]] || { echo "self-test: missing $source" >&2; failures=$((failures + 1)); }
    [[ -d "$CORPUS/$target" ]] || { echo "self-test: missing corpus for $target" >&2; failures=$((failures + 1)); }
  done
  known_target import_parsers || { echo "self-test: import_parsers not selectable" >&2; failures=$((failures + 1)); }
  if known_target plugin_abi; then
    echo "self-test: an out-of-scope target is selectable" >&2
    failures=$((failures + 1))
  fi
  [[ "$failures" -eq 0 ]] || exit 1
  echo "scripts/fuzz.sh self-test: ok (pin $toolchain, ${#TARGETS[@]} targets)"
}

main() {
  local arg target="" toolchain seconds
  for arg in "$@"; do
    case "$arg" in
      -h | --help)
        usage
        exit 0
        ;;
      --self-test)
        self_test
        exit 0
        ;;
      -*)
        echo "scripts/fuzz.sh: unknown option $arg" >&2
        usage >&2
        exit 2
        ;;
      *)
        [[ -z "$target" ]] || die "one target at a time (got '$target' and '$arg')"
        target="$arg"
        ;;
    esac
  done

  [[ -n "$target" ]] || { usage >&2; exit 2; }
  known_target "$target" || die "unknown target '$target' (see --help)"

  toolchain="$(pin_channel)"
  [[ -n "$toolchain" ]] || die "no channel in $PIN_FILE"

  command -v cargo-fuzz >/dev/null 2>&1 ||
    die "cargo-fuzz is not installed; run 'cargo install cargo-fuzz --locked'"

  if ! rustup toolchain list | grep -qE "^${toolchain}(-|$)"; then
    echo "scripts/fuzz.sh: installing the pinned $toolchain" >&2
    rustup toolchain install "$toolchain" --profile minimal
  fi

  seconds="${FUZZ_SECONDS:-$DEFAULT_SECONDS}"
  case "$seconds" in
    "" | *[!0-9]*) die "FUZZ_SECONDS must be a whole number of seconds" ;;
  esac
  # `-max_total_time=0` means "no limit", so a zero has to be refused rather
  # than passed through as an accidental forever run.
  [[ "$seconds" -ge 1 ]] || die "FUZZ_SECONDS must be at least 1"

  # cargo-fuzz finds its project as `fuzz/` under the working directory, so
  # run from the repository root rather than passing a manifest path.
  cd "$ROOT"

  # -timeout kills one slow input; -rss_limit_mb keeps a runaway allocation a
  # report instead of an OOM kill of the runner.
  exec cargo "+$toolchain" fuzz run "$target" -- \
    -max_total_time="$seconds" \
    -timeout=25 \
    -rss_limit_mb=2048 \
    -print_final_stats=1
}

main "$@"
