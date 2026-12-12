#!/usr/bin/env bash
# Builds the edge image, runs the deployed cf-origin Caddyfile with it, and
# proves two things about the handshake: the default client negotiates the
# hybrid group, and a client restricted to X25519 still connects. A server
# that lost the hybrid default fails the first check; a server that dropped
# the classical fallback fails the second, which is the outage a forced
# upgrade causes.
#
# The cf-origin mode is the one that runs offline with a local certificate
# pair, and it is the only mode whose Caddyfile carries a `tls` stanza. The
# direct and cf-dns01 modes hold no `tls` policy of their own — they rely on
# automatic HTTPS — so the binary's default, which this run also exercises,
# is their policy.
#
# Runs in CI (edge-pq-handshake.yml) and by hand from the repository root.
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
image=${IMAGE:-marula-edge-pq:local}
port=${PORT:-18443}
domain=${DOMAIN:-marula.localhost}
cid=""

tmp=$(mktemp -d)
trap 'if [ -n "$cid" ]; then docker rm -f "$cid" >/dev/null 2>&1 || true; fi; rm -rf "$tmp"' EXIT

docker build --quiet \
  --file "$repo_root/deploy/edge/Dockerfile.caddy-dns" \
  --tag "$image" \
  "$repo_root/deploy/edge" >/dev/null

# A throwaway pair for the origin hop. Identity is not what this check
# proves; the site has to start, and cf-origin reads the files at startup.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -keyout "$tmp/origin.key" -out "$tmp/origin.crt" \
  -days 1 -subj "/CN=${domain}" \
  -addext "subjectAltName=DNS:${domain}" >/dev/null 2>&1

cid=$(docker run --detach --rm \
  --publish "${port}:443" \
  --env "MARULA_DOMAIN=${domain}" \
  --volume "$repo_root/deploy/edge/Caddyfile.cf-origin:/etc/caddy/Caddyfile:ro" \
  --volume "$repo_root/deploy/edge/marula-routes.caddy:/etc/caddy/marula-routes.caddy:ro" \
  --volume "$tmp/origin.crt:/etc/caddy/certs/origin.crt:ro" \
  --volume "$tmp/origin.key:/etc/caddy/certs/origin.key:ro" \
  "$image" \
  caddy run --config /etc/caddy/Caddyfile --adapter caddyfile)

cd "$repo_root"
go run ./deploy/edge/pq-handshake.go \
  -addr "localhost:${port}" -servername "${domain}" -want X25519MLKEM768
go run ./deploy/edge/pq-handshake.go \
  -addr "localhost:${port}" -servername "${domain}" -curve X25519 -want X25519
