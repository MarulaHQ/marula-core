#!/usr/bin/env bash
# install-e2e.sh — install Marula from a release bundle, the way a person does.
#
# The install path had no end-to-end test: the unit tests cover the plan, and
# nothing ran a published bundle and started a stack. Both ways of installing
# from an archive are now checked here, and they share every check but the entry
# point:
#
#   scripts/install-e2e.sh            marula-0.6.1-linux-x64 /tmp/marula-e2e
#   scripts/install-e2e.sh --offline  marula-0.6.1-offline-linux-x64 /tmp/marula-offline
#
# The online leg is the registry install. It takes an unpacked release directory,
# runs the bundle's own `install.sh` against the published digests, asks `marula
# doctor` whether the result works, waits for `/readyz`, and then proves the
# compose front door from the same bundle's files.
#
# The offline leg is the air-gapped install. It takes an unpacked *offline*
# bundle, runs the bundle's `install-offline.sh` — which checks the bundle's own
# sums, loads `images.tar` and applies — and makes the same doctor and `/readyz`
# checks against the result. It also asserts the property the bundle exists for:
# nothing in the install asked a registry for an image. The assertion is spelled
# out where it runs, including what it cannot show on a runner that still has a
# network.
#
# Non-purpose: it downloads nothing (the caller fetches the release), it does not
# verify the release signature (that is the caller's trust decision, see issue
# #101), and it leaves the Docker volumes behind on failure on purpose — the
# stack you want to inspect is the one that failed.
set -euo pipefail

say() { printf '==> %s\n' "$*"; }
die() { printf 'install-e2e: %s\n' "$*" >&2; exit 1; }

USAGE='usage: install-e2e.sh [--offline] <unpacked-bundle-dir> <empty-install-dir>'
MODE=online
if [ "${1:-}" = "--offline" ]; then
  MODE=offline
  shift
fi

BUNDLE=${1:-}
INSTALL_DIR=${2:-}
[ -n "$BUNDLE" ] || die "$USAGE"
[ -n "$INSTALL_DIR" ] || die "$USAGE"

BUNDLE=$(cd "$BUNDLE" && pwd)
mkdir -p "$INSTALL_DIR"
INSTALL_DIR=$(cd "$INSTALL_DIR" && pwd)

# ROOT is the release directory, the one holding `marula`, `deploy/` and
# `release.json`. An online bundle is that directory. An offline bundle wraps one
# inside itself and puts the images beside it, which is the only structural
# difference between the two legs: from here on the checks are the same.
if [ "$MODE" = offline ]; then
  [ -f "$BUNDLE/images.tar" ] || die "$BUNDLE/images.tar is missing: this is not an offline bundle"
  [ -f "$BUNDLE/images.list" ] || die "$BUNDLE/images.list is missing: the bundle does not name its images"
  shopt -s nullglob
  NESTED=("$BUNDLE"/marula-[0-9]*-*)
  shopt -u nullglob
  [ "${#NESTED[@]}" -eq 1 ] ||
    die "$BUNDLE must hold exactly one release directory, found ${#NESTED[@]}"
  ROOT=${NESTED[0]}
  INSTALLER="$BUNDLE/install-offline.sh"
else
  ROOT=$BUNDLE
  INSTALLER="$BUNDLE/install.sh"
fi

[ -x "$INSTALLER" ] || die "$INSTALLER is missing: this is not a release bundle"
[ -x "$ROOT/marula" ] || die "$ROOT/marula is missing: the bundle does not carry the CLI"
[ -f "$ROOT/release.json" ] || die "$ROOT/release.json is missing: the bundle does not describe its images"
[ -f "$ROOT/deploy/docker-compose.yml" ] || die "$ROOT/deploy/docker-compose.yml is missing"

# The leg's own scratch space, beside the install rather than inside it: the
# install directory is the deployment under test, and a test's bookkeeping does
# not belong in it.
RUN_DIR=$(mktemp -d "${TMPDIR:-/tmp}/marula-e2e.XXXXXX")
EVENTS_FILE="$RUN_DIR/image-events.log"
EVENTS_PID=""
MARKER_TAG=""

# On success the stacks are torn down and the scratch space with them. On failure
# they stay up: the workflow's next step dumps `docker ps` and the logs, and a
# teardown here would remove the evidence of the failure it exists to explain.
# The image-event log is kept and printed for the same reason.
SUCCESS=0
cleanup() {
  stop_event_collector
  if [ -n "${LIFECYCLE_FOREIGN_VOLUME:-}" ]; then
    docker volume rm "$LIFECYCLE_FOREIGN_VOLUME" >/dev/null 2>&1 || true
  fi
  if [ -n "${MARKER_TAG:-}" ]; then
    docker image rmi "$MARKER_TAG" >/dev/null 2>&1 || true
  fi
  if [ "$SUCCESS" -ne 1 ]; then
    say "leaving every stack this leg started up so its logs can be read"
    if [ -s "$EVENTS_FILE" ]; then
      say "the daemon's image events from this run ($EVENTS_FILE):"
      sed 's/^/  /' "$EVENTS_FILE"
    fi
    return
  fi
  for env_file in "$INSTALL_DIR/marula.env" "$INSTALL_DIR/compose.env"; do
    [ -f "$env_file" ] || continue
    say "stopping the stack that used $env_file"
    (cd "$ROOT" && docker compose --env-file "$env_file" \
      -f deploy/docker-compose.yml \
      ${OVERLAYS[@]+"${OVERLAYS[@]}"} down -v) >/dev/null 2>&1 || true
  done
  rm -rf "$RUN_DIR"
}
trap cleanup EXIT

# Docker keeps a bounded, in-memory event log: a few hundred entries, with
# `--filter` applied only after an event is retained. A boot emits far more
# container and healthcheck events than that, so a pull early in the install can
# be evicted before a query at the end could see it — and an empty answer would
# read as a clean one, which is the exact false pass this leg exists to prevent.
# So the events are streamed to a file from before the installer runs until after
# `/readyz` answers.
start_event_collector() {
  : >"$EVENTS_FILE"
  docker events --filter type=image \
    --format '{{.Action}} {{.Actor.Attributes.name}}' \
    >>"$EVENTS_FILE" 2>"$RUN_DIR/image-events.err" &
  EVENTS_PID=$!
  # The stream attaches asynchronously and the first thing the installer does is
  # load the images, so give it a moment, then fail now rather than at the end if
  # it is already gone.
  sleep 2
  if ! kill -0 "$EVENTS_PID" 2>/dev/null; then
    die "the image-event collector exited at once ($(cat "$RUN_DIR/image-events.err"))"
  fi
}

# Whether the collector is still there, and alive rather than a child the shell
# has not collected yet: `kill -0` answers "a process with this id exists", which
# a zombie answers too, so the state is asked for directly.
collector_alive() {
  [ -n "${EVENTS_PID:-}" ] || return 1
  kill -0 "$EVENTS_PID" 2>/dev/null || return 1
  case "$(ps -o stat= -p "$EVENTS_PID" 2>/dev/null || true)" in
    "" | Z*) return 1 ;;
  esac
  return 0
}

stop_event_collector() {
  if [ -n "${EVENTS_PID:-}" ]; then
    kill "$EVENTS_PID" 2>/dev/null || true
    wait "$EVENTS_PID" 2>/dev/null || true
    EVENTS_PID=""
  fi
}

# Waits for `/readyz` on the port the compose file publishes. $1 is appended to
# the success line and $2 is the sentence a timeout ends with: a leg that never
# came up and a leg that came up wrong are different diagnoses, and the caller
# knows which one it is running.
wait_for_readyz() {
  local port=$1
  local success_suffix=$2
  local failure=$3
  for _ in $(seq 1 30); do
    if curl -fsS --max-time 2 "http://127.0.0.1:$port/readyz" >/dev/null 2>&1; then
      echo "  /readyz ok on $port${success_suffix}"
      return 0
    fi
    sleep 2
  done
  die "$failure"
}

# The shape is named, not recommended. Left alone, the installer and the doctor
# each ask the host what fits, and on a box near a floor they can answer
# differently: the test would then install one shape and check another. `split`
# is the shape this leg checks, and the doctor is told the same, so its verdict
# is about the stack that was installed.
#
# `--allow-unfit` is the capacity waiver and nothing else: the job clears space
# before it pulls or loads images, but a runner's free disk is not guaranteed past
# split's 40 GB floor, so the doctor is told to report the floors as `waived`
# instead of failing on them. The floors themselves are covered by the doctor's
# unit tests.
# What this leg exists to prove is the install path, and nothing else checks it.
SHAPE_NAME='split'

if [ "$MODE" = offline ]; then
  # Offline, the install must not be told to use the registry: the images are
  # already here under the names compose derives for this project, and the plan's
  # default — `build` — is what resolves to them. Compose looks the derived name
  # up before it considers building, so `up` starts the loaded images and never
  # opens a build context the bundle does not carry. `install-offline.sh` pins
  # this same project name for the same reason, and every compose call here runs
  # under it so the teardown finds the containers the install made.
  export COMPOSE_PROJECT_NAME=marula
  say "installing from the images this bundle carries into $INSTALL_DIR"
  # Start watching the daemon's image events before the installer runs: it is the
  # only place a registry fetch is visible, and the log has to be live from the
  # first second because the daemon's retained history is shorter than this boot.
  start_event_collector
  # `install-offline.sh` applies by itself — it loads the images and then hands
  # the rest to `marula install --apply` — and the CLI refuses a flag it is given
  # twice, so `--apply` and `--images` are the online leg's to name.
  INSTALL_ARGS=(--dir "$INSTALL_DIR" --profile "$SHAPE_NAME" --allow-unfit)
else
  say "installing from the published digests into $INSTALL_DIR"
  # `--images registry` is the whole point of the online leg: it builds nothing
  # and pins every service to the digest the release names, which is what a
  # self-hoster runs.
  INSTALL_ARGS=(--dir "$INSTALL_DIR" --images registry --profile "$SHAPE_NAME" --apply \
    --allow-unfit)
fi
"$INSTALLER" "${INSTALL_ARGS[@]}"

# The installer writes its overrides beside `marula.env`, and which ones exist
# depends on the mode: a registry install pins the release's digests in
# `marula.images.yml`, while the offline install uses the images the bundle
# loaded and writes no such file. Every compose call below passes the ones that
# are here, so a teardown cannot name a file that was never written.
OVERLAYS=()
for overlay in "$INSTALL_DIR/marula.images.yml" "$INSTALL_DIR/marula.restart.yml"; do
  if [ -f "$overlay" ]; then
    OVERLAYS+=(-f "$overlay")
  fi
done

# What "the bundle installs with the network off" can be shown to mean on a
# runner that still has a network. Three facts, all read from the daemon:
#
#   1. every reference in `images.list` is in the local store, so nothing the
#      stack names has to be fetched;
#   2. the images the installed stack resolves to are all in that list, so the
#      install did not need an image the bundle left out;
#   3. the daemon recorded no `pull` between the start of the install and a
#      marker event published just after `/readyz` answered. That comes from an
#      event stream opened before the installer ran, not from a query afterwards:
#      the daemon's retained history is shorter than this boot, so a query could
#      miss the one event that matters and report the absence as a pass.
#
# What it does not show: that a host with no route at all behaves identically.
# Cutting a runner's network kills the job, and the daemon does the fetching
# rather than the CLI, so this reads what the install asked for, not what a
# network would have refused. The archive's own sums are checked by
# `install-offline.sh`, which is also why this function does not re-check them.
# A collector that is not running, wrote nothing, or never saw the bundle's own
# images load is a failed measurement, and it fails the leg: "we could not look"
# must never read as "there was nothing to see".
assert_no_registry_fetch() {
  local image count=0
  local -a missing=()
  # By the name portion: a bundle that still lists `name:tag@sha256:…` was loaded
  # from a tar, and the tag is the only name the daemon kept. Asking for the digest
  # would fail on a store that does not keep repo digests, which is the store this
  # leg is meant to run against.
  while IFS= read -r image; do
    [ -n "$image" ] || continue
    count=$((count + 1))
    docker image inspect "${image%%@*}" >/dev/null 2>&1 || missing+=("${image%%@*}")
  done <"$BUNDLE/images.list"
  [ "$count" -gt 0 ] || die "$BUNDLE/images.list is empty: the bundle names no images"
  if [ "${#missing[@]}" -gt 0 ]; then
    printf 'install-e2e: images.list names these and the local store does not have them:\n' >&2
    printf '  %s\n' "${missing[@]}" >&2
    die "the bundle did not load every image it names"
  fi
  echo "  $count images named by images.list are in the local store"

  local -a stack_images=()
  while IFS= read -r image; do
    [ -n "$image" ] || continue
    stack_images+=("$image")
  done < <(cd "$ROOT" && docker compose --env-file "$INSTALL_DIR/marula.env" \
    -f deploy/docker-compose.yml \
    ${OVERLAYS[@]+"${OVERLAYS[@]}"} \
    config --images | LC_ALL=C sort -u)
  [ "${#stack_images[@]}" -gt 0 ] || die "the installed stack resolves to no images"

  local -a unlisted=()
  for image in "${stack_images[@]}"; do
    grep -Fxq -- "$image" "$BUNDLE/images.list" || unlisted+=("$image")
  done
  if [ "${#unlisted[@]}" -gt 0 ]; then
    printf 'install-e2e: the stack names these and images.list does not carry them:\n' >&2
    printf '  %s\n' "${unlisted[@]}" >&2
    die "the install names images the bundle does not carry, so it would have to fetch them"
  fi
  echo "  the stack resolves to ${#stack_images[@]} images, every one of them in the bundle"

  # The measurement is only worth its verdict if the instrument was there. Each
  # of these is a reason to say "unknown", and unknown fails.
  [ -n "$EVENTS_PID" ] ||
    die "no image-event collector was started, so this leg cannot say whether a registry was contacted"
  [ -s "$EVENTS_FILE" ] ||
    die "the image-event collector wrote nothing, so this leg cannot say whether a registry was contacted"
  # The first thing the installer does is load the bundle's images, so a stream
  # that never saw a load was not attached when the install began.
  grep -q '^load ' "$EVENTS_FILE" ||
    die "the image-event collector saw no image load, so it was not watching when the install began"

  # A stream that died partway through leaves a file carrying its earlier loads
  # and none of the pulls it was not there for, so the stream has to have been
  # running for the whole window, not only when the reads began.
  collector_alive ||
    die "the image-event collector stopped before the install finished, so this leg cannot say whether a registry was contacted"

  # Attached is not the same as caught up. `kill` drops whatever the daemon has
  # already sent but the CLI has not written yet, so a pull sitting in that tail
  # would be read as absent. A tag is an event this leg can make at a known
  # moment, and the daemon's image stream is ordered: the marker appearing in the
  # file proves every event before it has been written. Bounded, because a stream
  # that cannot deliver its own marker is a failed measurement, not a slow one.
  local marker marker_image drained=0
  marker_image=$(awk 'NF { print; exit }' "$BUNDLE/images.list")
  marker_image=${marker_image%%@*}
  marker="marula-e2e-drain-$$"
  MARKER_TAG=$marker
  docker image tag "$marker_image" "$marker" >/dev/null 2>&1 ||
    die "could not tag $marker_image to mark the end of the event stream, so this leg cannot say whether a registry was contacted"
  for _ in $(seq 1 20); do
    if grep -q "^tag $marker" "$EVENTS_FILE"; then
      drained=1
      break
    fi
    sleep 0.5
  done
  if [ "$drained" -ne 1 ]; then
    die "the image-event stream did not deliver its marker within 10 s, so this leg cannot say whether a registry was contacted"
  fi
  docker image rmi "$marker" >/dev/null 2>&1 || true
  MARKER_TAG=""

  # The file is read only once the stream is closed, so no event can arrive after
  # the read and be missed.
  stop_event_collector

  local pulls
  pulls=$(awk '$1 == "pull"' "$EVENTS_FILE")
  if [ -n "$pulls" ]; then
    printf 'install-e2e: the daemon recorded these fetches during the install:\n' >&2
    printf '  %s\n' "$pulls" >&2
    die "the install reached a registry; this bundle is not installable with the network off"
  fi
  echo "  the daemon recorded no pull during the install"
}

say "checking the result"
"$ROOT/marula" doctor \
  --dir "$INSTALL_DIR" \
  --profile "$SHAPE_NAME" \
  --compose-file "$ROOT/deploy/docker-compose.yml" \
  --allow-unfit

say "the API answers on its published port"
wait_for_readyz 8080 '' 'the API did not answer /readyz on 127.0.0.1:8080; the install reported success'

if [ "$MODE" = offline ]; then
  # After `/readyz`, so the window the assertion reports is the whole install,
  # which is what docs/install.md promises a reader.
  assert_no_registry_fetch
  SUCCESS=1
  say "the air-gapped bundle installed a working stack and asked no registry for an image"
  exit 0
fi

# The compose path below starts a stack from a fresh `compose.env`. The
# lifecycle phase must run before that: repair and reconfigure act on the
# credentials the first install wrote, not on the second stack's. It ends with
# a purge, which removes the generated overlays the compose path needs, so the
# two are copied aside and put back once the purge has been proved.
SHAPE_ALL_IN_ONE=0
if grep -q '^MARULA_ALL_IN_ONE=1' "$INSTALL_DIR/marula.env" 2>/dev/null; then
  SHAPE_ALL_IN_ONE=1
fi
for override in marula.images.yml marula.restart.yml; do
  if [ -f "$INSTALL_DIR/$override" ]; then
    cp "$INSTALL_DIR/$override" "$RUN_DIR/$override"
  fi
done

LIFECYCLE=${INSTALL_E2E_LIFECYCLE:-1}

# The four lifecycle verbs, against the install this leg just made (#276).
#
# This phase starts from a working install and changes it the way an operator
# does: it stops a container, deletes a generated file, moves a port, removes
# the stack while keeping its data, brings it back, and finally purges it. Every
# claim is read back from the daemon or the filesystem, not from the command's
# own summary. `INSTALL_E2E_LIFECYCLE=0` skips it for a leg that only wants the
# install paths.
lifecycle_state() {
  "$ROOT/marula" status --dir "$INSTALL_DIR" --json |
    sed -n 's/.*"state": "\([a-z ]*\)".*/\1/p' | head -n 1
}

lifecycle_containers() {
  docker ps -a --filter 'label=com.docker.compose.project=marula' --format '{{.Names}}'
}

lifecycle_volumes() {
  docker volume ls --filter 'label=com.docker.compose.project=marula' --format '{{.Name}}'
}

assert_no_containers() {
  local names
  names=$(lifecycle_containers)
  [ -z "$names" ] || die "$1: the project still has containers: $(echo "$names" | tr '\n' ' ')"
}

assert_stack_healthy() {
  local state
  state=$(lifecycle_state)
  [ "$state" = "healthy" ] || die "$1: status says '$state', not healthy"
  echo "  status: healthy"
}

# Writes a release directory and a signed release document for the update
# fixture. The version moves ahead of any published release while the image map
# comes from the bundle under test, so the update runs the same images and the
# test can prove the record and VERSION moved without pulling anything new.
make_update_fixture() {
  local fixture_root=$1
  local version=$2
  local release_dir=$3
  mkdir -p "$release_dir"
  cp -R "$ROOT/deploy" "$release_dir/deploy"
  python3 - "$ROOT/release.json" "$release_dir/release.json" "$fixture_root/release.json" "$version" <<'PY'
import json
import sys

source_path, bundle_path, manifest_path, version = sys.argv[1:]
with open(source_path) as handle:
    source = json.load(handle)
images = source.get("images")
if not images:
    raise SystemExit("the release bundle's release.json names no images")
with open(bundle_path, "w") as handle:
    json.dump(
        {"schema": "marula.release/1", "version": version, "images": images},
        handle,
        indent=2,
    )
with open(manifest_path, "w") as handle:
    json.dump(
        {
            "schema": "marula.release/1",
            "version": version,
            "channel": "stable",
            "images": images,
            "advisories": [],
            "assets": {
                "linux-x64": {
                    "archive": f"marula-{version}-linux-x64.tar.gz",
                    "url": f"https://example.invalid/marula-{version}-linux-x64.tar.gz",
                    "sha256": "0" * 64,
                }
            },
        },
        handle,
        indent=2,
    )
PY
}

sign_update_fixture() {
  local key=$1
  local manifest=$2
  rm -f "${manifest}.sig"
  ssh-keygen -Y sign -f "$key" -n file "$manifest" >/dev/null
  [ -f "${manifest}.sig" ] || die "ssh-keygen did not write ${manifest}.sig"
}

# The secret values in an env file, one per line. The caller checks that the
# collection is nonempty before trusting it.
read_secret_values() {
  local env_file=$1
  [ -r "$env_file" ] || return 1
  sed -n -E 's/^[A-Z0-9_]*(PASSWORD|SECRET|KEY|TOKEN)[A-Z0-9_]*=//p' "$env_file" |
    awk 'length($0) >= 8'
}

assert_no_secret_values() {
  local label=$1
  local output=$2
  local values=$3
  local value
  [ -n "$values" ] || die "$label has no captured secret values to check"
  while IFS= read -r value; do
    [ -n "$value" ] || continue
    case "$output" in
      *"$value"*) die "$label printed a secret value from marula.env" ;;
    esac
  done <<< "$values"
}

# A leaked credential in a command's own output fails the leg. The values are
# read from the install's env file, so a rotation or a new secret is covered
# without editing a list here.
assert_no_secret_output() {
  local label=$1
  local output=$2
  local values
  values=$(read_secret_values "$INSTALL_DIR/marula.env") ||
    die "$label could not read marula.env for secret values"
  assert_no_secret_values "$label" "$output" "$values"
}

run_lifecycle() {
  say "lifecycle: status reports a healthy install"
  assert_stack_healthy 'the installed stack'

  say "lifecycle: repair restores a deleted generated file"
  if [ -f "$INSTALL_DIR/marula.restart.yml" ]; then
    mv "$INSTALL_DIR/marula.restart.yml" "$RUN_DIR/marula.restart.yml.deleted"
    "$ROOT/marula" repair --dir "$INSTALL_DIR" --allow-unfit --apply
    [ -f "$INSTALL_DIR/marula.restart.yml" ] ||
      die "repair did not restore marula.restart.yml"
    echo "  marula.restart.yml is back"
  else
    say "  no marula.restart.yml to delete; the record owns no such file in this run"
  fi

  say "lifecycle: repair starts a stopped service"
  local worker
  worker=$(docker ps -a --filter 'label=com.docker.compose.project=marula' \
    --filter 'label=com.docker.compose.service=worker' --format '{{.Names}}' | head -n 1)
  if [ -n "$worker" ]; then
    docker stop "$worker" >/dev/null
    "$ROOT/marula" repair --dir "$INSTALL_DIR" --allow-unfit --apply
    docker inspect -f '{{.State.Running}}' "$worker" | grep -qx true ||
      die "repair did not start $worker"
    echo "  $worker is running again"
  else
    say "  no worker container; this shape runs its loops inside core-api"
  fi

  say "lifecycle: reconfigure moves the web port"
  "$ROOT/marula" reconfigure --dir "$INSTALL_DIR" \
    --set MARULA_HTTP_PORT=8090 \
    --set WEB_BASE_URL=http://localhost:8090 \
    --allow-unfit --apply
  wait_for_readyz 8090 '' 'the API does not answer /readyz on the reconfigured port 8090'
  if curl -fsS --max-time 2 http://127.0.0.1:8080/readyz >/dev/null 2>&1; then
    die "the old port 8080 still answers after the move"
  fi
  echo "  8090 answers and 8080 is closed"
  "$ROOT/marula" reconfigure --dir "$INSTALL_DIR" \
    --set MARULA_HTTP_PORT=8080 \
    --set WEB_BASE_URL=http://localhost:8080 \
    --allow-unfit --apply

  say "lifecycle: uninstall keeps the data and removes the stack"
  local data_before
  data_before=$(lifecycle_volumes)
  [ -n "$data_before" ] || die "the install has no volumes, so the keep-data check would prove nothing"
  local keep_output
  if ! keep_output=$("$ROOT/marula" uninstall --dir "$INSTALL_DIR" --apply 2>&1); then
    die "the keep-data uninstall failed: $keep_output"
  fi
  assert_no_secret_output 'the keep-data receipt' "$keep_output"
  assert_no_containers 'the keep-data uninstall'
  [ -f "$INSTALL_DIR/marula.env" ] || die "the keep-data uninstall removed marula.env"
  while IFS= read -r volume; do
    [ -n "$volume" ] || continue
    docker volume inspect "$volume" >/dev/null 2>&1 ||
      die "the keep-data uninstall removed $volume"
  done <<<"$data_before"
  echo "  containers and network are gone; volumes, marula.env and install.json remain"

  say "lifecycle: install adopts the kept data"
  "$ROOT/marula" install --dir "$INSTALL_DIR" --profile "$SHAPE_NAME" \
    --compose-file "$ROOT/deploy/docker-compose.yml" \
    --allow-unfit --apply
  wait_for_readyz 8080 '' 'the adoption install did not bring the API up'
  assert_stack_healthy 'the adopted install'

  say "lifecycle: reconfigure sets a custom value the update must keep"
  "$ROOT/marula" reconfigure --dir "$INSTALL_DIR" \
    --set CORS_ORIGIN=http://update-e2e.example \
    --allow-unfit --apply
  wait_for_readyz 8080 '' 'the API did not answer after setting the custom value'
  local custom_value version_before shape_before
  custom_value=$(sed -n -E '/^CORS_ORIGIN=/p' "$INSTALL_DIR/marula.env")
  [ -n "$custom_value" ] || die "the custom value did not reach marula.env"
  version_before=$(tr -d '[:space:]' < "$INSTALL_DIR/VERSION")
  shape_before=$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["profile"])' "$INSTALL_DIR/install.json")

  say "lifecycle: update from a signed release fixture moves the version"
  command -v ssh-keygen >/dev/null 2>&1 ||
    die "ssh-keygen is not on PATH; the lifecycle phase signs its update fixture"
  command -v python3 >/dev/null 2>&1 ||
    die "python3 is not on PATH; the lifecycle phase builds its update fixture"
  local fixture="$RUN_DIR/update-fixture"
  mkdir -p "$fixture"
  ssh-keygen -q -t ed25519 -N "" -f "$fixture/release-key"
  printf 'releases@getmarula.com %s\n' "$(cat "$fixture/release-key.pub")" > "$fixture/allowed_signers"
  local release_ok="$fixture/marula-99.0.0-linux-x64"
  make_update_fixture "$fixture" "99.0.0" "$release_ok"
  sign_update_fixture "$fixture/release-key" "$fixture/release.json"
  local update_output
  if ! update_output=$("$ROOT/marula" update --apply --allow-unfit \
    --dir "$INSTALL_DIR" \
    --manifest "$fixture/release.json" \
    --release "$release_ok" \
    --key "$fixture/allowed_signers" 2>&1); then
    die "the signed fixture update failed: $update_output"
  fi
  assert_no_secret_output 'the update output' "$update_output"
  [ "$(tr -d '[:space:]' < "$INSTALL_DIR/VERSION")" = "99.0.0" ] ||
    die "the update did not move VERSION from $version_before to 99.0.0"
  grep -Fxq "$custom_value" "$INSTALL_DIR/marula.env" ||
    die "the update dropped the custom value $custom_value"
  [ "$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["profile"])' "$INSTALL_DIR/install.json")" = "$shape_before" ] ||
    die "the update changed the shape"
  wait_for_readyz 8080 '' 'the API did not answer after the fixture update'
  assert_stack_healthy 'the updated install'
  echo "  VERSION moved from $version_before to 99.0.0; the shape and custom value stayed"

  say "lifecycle: a broken signed release rolls its files back"
  local release_bad="$fixture/marula-99.0.1-linux-x64"
  make_update_fixture "$fixture" "99.0.1" "$release_bad"
  printf 'services: {}\n' > "$release_bad/deploy/docker-compose.yml"
  sign_update_fixture "$fixture/release-key" "$fixture/release.json"
  local rollback_output
  if rollback_output=$("$ROOT/marula" update --apply --allow-unfit \
    --dir "$INSTALL_DIR" \
    --manifest "$fixture/release.json" \
    --release "$release_bad" \
    --key "$fixture/allowed_signers" 2>&1); then
    die "the broken fixture update reported success"
  fi
  printf '%s\n' "$rollback_output" | grep -q 'update rolled back' ||
    die "the broken update did not report a rollback: $rollback_output"
  assert_no_secret_output 'the rollback output' "$rollback_output"
  [ "$(tr -d '[:space:]' < "$INSTALL_DIR/VERSION")" = "99.0.0" ] ||
    die "the rolled back update did not restore VERSION 99.0.0"
  grep -Fxq "$custom_value" "$INSTALL_DIR/marula.env" ||
    die "the rolled back update lost the custom value"
  wait_for_readyz 8080 '' 'the API did not answer after the rolled back update'
  assert_stack_healthy 'after the rolled back update'
  echo "  rollback restored 99.0.0 and kept the custom value"

  say "lifecycle: a second project's volume is created for the purge to leave alone"
  LIFECYCLE_FOREIGN_VOLUME=$(docker volume create)
  [ -n "$LIFECYCLE_FOREIGN_VOLUME" ] ||
    die "docker volume create returned no name, so the purge's ownership check cannot be read"

  say "lifecycle: a purge removes this install's volumes, files and backups"
  local purge_output purge_secrets
  purge_secrets=$(read_secret_values "$INSTALL_DIR/marula.env") ||
    die "could not read marula.env for secret values before the purge"
  [ -n "$purge_secrets" ] ||
    die "no secret values were captured before the purge; the leak check would be empty"
  if ! purge_output=$("$ROOT/marula" uninstall --dir "$INSTALL_DIR" --purge \
    --confirm "$(basename "$INSTALL_DIR")" --apply 2>&1); then
    die "the purge failed: $purge_output"
  fi
  assert_no_secret_values 'the purge receipt' "$purge_output" "$purge_secrets"
  assert_no_containers 'the purge'
  [ ! -f "$INSTALL_DIR/marula.env" ] || die "the purge left marula.env behind"
  while IFS= read -r volume; do
    [ -n "$volume" ] || continue
    if docker volume inspect "$volume" >/dev/null 2>&1; then
      die "the purge left $volume behind"
    fi
  done <<<"$data_before"
  docker volume inspect "$LIFECYCLE_FOREIGN_VOLUME" >/dev/null 2>&1 ||
    die "the purge removed another project's volume"
  echo "  this install's volumes and files are gone; the other project's volume remains"
}

if [ "$LIFECYCLE" = 1 ]; then
  run_lifecycle
else
  say "skipping the lifecycle phase (INSTALL_E2E_LIFECYCLE=$LIFECYCLE)"
fi

if [ "$LIFECYCLE" = 1 ]; then
  mkdir -p "$INSTALL_DIR"
  for override in marula.images.yml marula.restart.yml; do
    if [ -f "$RUN_DIR/$override" ]; then
      cp "$RUN_DIR/$override" "$INSTALL_DIR/$override"
    fi
  done
fi

if [ -f "$INSTALL_DIR/marula.env" ]; then
  say "tearing the first stack down before the second one takes its ports"
  (cd "$ROOT" && docker compose --env-file "$INSTALL_DIR/marula.env" \
    -f deploy/docker-compose.yml \
    ${OVERLAYS[@]+"${OVERLAYS[@]}"} down -v) ||
    say "teardown of the first stack reported a problem; continuing to the compose path"
else
  say "the lifecycle phase purged the first install; there is no stack to tear down"
fi

# The compose path is a different front door: no CLI plan, one generated env
# file, and compose itself. It has to work from the bundle's own files or the
# archive is only half a distribution.
"$ROOT/gen-env.sh" "$INSTALL_DIR/compose.env"
# The base file's four application services are `build:`-only and a bundle
# carries no sources, so this leg needs the overrides the installer wrote:
# `marula.images.yml` pins each service to the published digest and resets
# `build:`. Without them compose tries to compile and the leg cannot pass.
# The shape decides which services exist: all-in-one runs the loops inside
# core-api and has no worker. Starting the base file's worker there would build a
# service the shape never starts, from a directory with no sources.
# The shape is recorded in the installer's env file, not in the one `gen-env.sh`
# writes: that one carries the eight secrets and nothing about the topology.
SHAPE_SERVICES=(core-api worker web)
SHAPE_FILES=()
if [ "$SHAPE_ALL_IN_ONE" = 1 ]; then
  # all-in-one runs the loops inside core-api: no worker, and the overlay that
  # removes it and adds the in-process wiring the shape needs.
  SHAPE_SERVICES=(core-api web)
  SHAPE_FILES=(-f deploy/docker-compose.all-in-one.yml)
fi
(cd "$ROOT" && docker compose \
  --env-file "$INSTALL_DIR/compose.env" \
  -f deploy/docker-compose.yml \
  ${SHAPE_FILES[@]+"${SHAPE_FILES[@]}"} \
  -f "$INSTALL_DIR/marula.images.yml" \
  -f "$INSTALL_DIR/marula.restart.yml" \
  up -d --wait "${SHAPE_SERVICES[@]}")

say "the compose path answers on its published port"
wait_for_readyz 8080 ' from the compose path' 'the compose path did not bring the API up'

SUCCESS=1
say "both paths installed a working stack"
