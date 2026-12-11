#!/usr/bin/env bash
# check-image-mirror.sh — prove a MARULA_IMAGE_* override pulls the released bytes.
#
# `deploy/docker-compose.yml` pins every third-party image by digest, and
# `MARULA_IMAGE_<SERVICE>` replaces the repository and tag in front of that
# digest. Unit tests prove the plan writes the variable and a join test keeps the
# variable list in step with the compose file, but neither pulls an image. This
# script does: it starts a pull-through mirror on the local host, points one
# override at it, and asks Docker for the image by the release's digest.
#
# Three assertions, each a way the feature can be wrong:
#
#   * with no override, the compose file still resolves to the released digest;
#   * with the override, the same digest sits behind the mirror's repository;
#   * the pull succeeds and the image Docker stores carries that digest, and the
#     mirror is the registry that served it.
#
# The mirror is a `registry:2` pull-through cache for Docker Hub, so the test
# needs no credentials and no pre-seeded archive, and the digest it fetches is
# the one the release pinned. Mailpit is the smallest third-party image in the
# stack and lives behind the `stage2` profile.
#
#   scripts/release/check-image-mirror.sh
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$ROOT"

PORT=${MARULA_MIRROR_PORT:-5055}
VARIABLE=MARULA_IMAGE_MAILPIT
SERVICE=mailpit
PROFILE=stage2
COMPOSE=deploy/docker-compose.yml
ENV_FILE=deploy/dev.env

say() { printf '==> %s\n' "$*"; }
die() { printf 'check-image-mirror: %s\n' "$*" >&2; exit 1; }

command -v docker >/dev/null 2>&1 || die "docker is not on PATH"
command -v curl >/dev/null 2>&1 || die "curl is not on PATH"
docker info >/dev/null 2>&1 || die "the Docker daemon is not reachable"
[ -f "$COMPOSE" ] || die "$COMPOSE is not here"
[ -f "$ENV_FILE" ] || die "$ENV_FILE is not here"

# The released reference and digest come from the file the release ships, so
# this test breaks when a pin moves rather than carrying its own copy.
line=$(grep -E "^[[:space:]]*image:[[:space:]]*\\$\\{${VARIABLE}:-" "$COMPOSE" | head -n 1 || true)
[ -n "$line" ] || die "$COMPOSE has no \${${VARIABLE}:-…} image"
if [[ ! $line =~ \$\{${VARIABLE}:-([^}]+)\}@(sha256:[0-9a-f]{64}) ]]; then
  die "could not read the released reference out of: $line"
fi
released=${BASH_REMATCH[1]}
digest=${BASH_REMATCH[2]}
mirror="127.0.0.1:${PORT}/${released}"
resolved_expected="${mirror}@${digest}"
repo_digest="${mirror%:*}@${digest}"

tmp=$(mktemp -d)
registry="marula-mirror-$$"
cleanup() {
  docker rm --force "$registry" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT

say "the compose file still pins $released@$digest"
default_ref=$(docker compose --env-file "$ENV_FILE" -f "$COMPOSE" --profile "$PROFILE" config --images |
  grep -F -- "$released" || true)
[ "$default_ref" = "${released}@${digest}" ] ||
  die "without an override, compose resolved to '${default_ref}', not ${released}@${digest}"

say "starting a pull-through mirror on 127.0.0.1:$PORT"
docker run --detach --name "$registry" \
  --publish "127.0.0.1:${PORT}:5000" \
  --env REGISTRY_PROXY_REMOTEURL=https://registry-1.docker.io \
  registry:2 >/dev/null
ready=0
for _ in $(seq 1 30); do
  if curl --fail --silent --show-error "http://127.0.0.1:${PORT}/v2/" >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 1
done
[ "$ready" -eq 1 ] || die "the mirror did not answer on 127.0.0.1:$PORT"

cp "$ENV_FILE" "$tmp/env"
printf '%s=%s\n' "$VARIABLE" "$mirror" >>"$tmp/env"

say "the override resolves to the mirror with the released digest"
resolved=$(docker compose --env-file "$tmp/env" -f "$COMPOSE" --profile "$PROFILE" config --images)
printf '%s\n' "$resolved" | grep -Fqx -- "$resolved_expected" ||
  die "the override resolved to $resolved, not $resolved_expected"

say "pulling $resolved_expected through the mirror"
docker image rm "$resolved_expected" >/dev/null 2>&1 || true
docker image rm "$mirror" >/dev/null 2>&1 || true
attempt=1
until docker compose --env-file "$tmp/env" -f "$COMPOSE" --profile "$PROFILE" pull "$SERVICE"; do
  [ "$attempt" -lt 3 ] || die "the pull through the mirror failed three times"
  attempt=$((attempt + 1))
  say "pull attempt failed; retrying ($attempt/3)"
  sleep 5
done

repo_digests=$(docker image inspect --format '{{json .RepoDigests}}' "$resolved_expected")
case "$repo_digests" in
  *"$repo_digest"*) ;;
  *) die "the pulled image records $repo_digests, not $repo_digest" ;;
esac

docker logs "$registry" >"$tmp/registry.log" 2>&1 || true
grep -qF -- "$digest" "$tmp/registry.log" ||
  die "the mirror did not serve ${digest}; docker may have reached Docker Hub directly"

say "pulled ${repo_digest} through the mirror at the release's digest"
