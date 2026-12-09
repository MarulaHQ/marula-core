#!/usr/bin/env bash
# SDK types drift gate. The committed packages/sdk/src/generated/schema.d.ts
# must be byte-identical to what `pnpm --filter @marula-core/sdk generate`
# derives from the pinned packages/sdk/openapi.json. The pin gate
# (scripts/check-openapi-pins.sh) covers the document; nothing covered the
# types generated from it, so they drifted for two weeks (#244).
#
# Regenerates in place and fails when the committed copy was stale, so a pin
# change can never land without the types and call sites that follow it (the
# same discipline as scripts/check-mcp-catalog.sh). Requires an installed
# workspace (`pnpm install`), because the generator is a devDependency.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

generated="packages/sdk/src/generated/schema.d.ts"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cp "$generated" "$tmp/schema.d.ts"

pnpm --filter @marula-core/sdk generate >/dev/null

if ! cmp -s "$generated" "$tmp/schema.d.ts"; then
  echo "[sdk-types] $generated was stale — regenerated in place; review and commit the diff" >&2
  exit 1
fi
echo "[sdk-types] generated types current"
