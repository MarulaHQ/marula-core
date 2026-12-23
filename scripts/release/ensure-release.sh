#!/usr/bin/env bash
# Ensure a release entry for TAG exists as a draft, finding drafts too.
#
#   scripts/release/ensure-release.sh --repo owner/repo --tag TAG --notes "draft note"
#
# `repos/.../releases/tags/<tag>` returns published releases only; a re-run
# after creating a draft would otherwise create a second draft. This lists all
# releases, creates one when absent, and accepts an already-existing release
# when a concurrent run won the create.
set -euo pipefail

die() { printf 'ensure-release: %s\n' "$*" >&2; exit 1; }

REPO=""
TAG=""
NOTES=""
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) [ $# -ge 2 ] || die "--repo needs a value"; REPO=$2; shift 2 ;;
    --tag) [ $# -ge 2 ] || die "--tag needs a value"; TAG=$2; shift 2 ;;
    --notes) [ $# -ge 2 ] || die "--notes needs a value"; NOTES=$2; shift 2 ;;
    -h|--help)
      echo "usage: ensure-release.sh --repo owner/repo --tag TAG --notes TEXT"
      exit 0
      ;;
    *) die "unknown argument $1" ;;
  esac
done

[ -n "$REPO" ] || die "--repo is required"
[ -n "$TAG" ] || die "--tag is required"
[ -n "$NOTES" ] || die "--notes is required"
[ -n "${GH_TOKEN:-}" ] || die "GH_TOKEN is required"
command -v gh >/dev/null 2>&1 || die "gh is required"

TMP=$(mktemp -d "${TMPDIR:-/tmp}/marula-release.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

find_release() {
  local filter out
  filter=".[] | select(.tag_name == \"$TAG\") | .id"
  out=$(gh api "repos/${REPO}/releases?per_page=100" --paginate --jq "$filter" 2>"$TMP/err") || return 1
  [ -n "$out" ] || return 0
  printf '%s\n' "${out%%$'\n'*}"
}

if ! id=$(find_release); then
  die "could not list releases for $REPO: $(cat "$TMP/err")"
fi
if [ -z "$id" ]; then
  if ! create_error=$(gh release create "$TAG" --repo "$REPO" --verify-tag --draft \
      --title "$TAG" --notes "$NOTES" 2>&1); then
    if ! id=$(find_release); then
      die "could not create release $TAG: $create_error"
    fi
    if [ -z "$id" ]; then
      die "could not create release $TAG: $create_error"
    fi
  fi
fi
