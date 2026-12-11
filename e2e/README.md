# E2E suite rules (p37-env-orchestration)

One page of rules every Playwright flow author follows. Enforced by review,
the flake gate only catches symptoms.

## Boot the stack through ONE script — never hand-roll

`scripts/e2e-stack.sh` allocates a per-run DB name, random high ports, and
run-id-keyed container names, boots core-api + worker + a scratch Valkey,
seeds the demo org deterministically (below), and writes `e2e/.e2e-stack.env`.
Playwright's config and `scripts/e2e-build-web.sh` read that file — do not set
`NEXT_PUBLIC_API_URL`/ports/scents by hand or you reintroduce boot drift
(report class 2/3). Teardown is `scripts/e2e-stack.sh down [RUN_ID]` and only
touches resources carrying that run id — never a parallel lane's DB.

`up` returns as soon as core-api answers its health check: core-api and the worker
detach with their own stdio (`</dev/null`, logs under `.kilo/e2e-logs/<run>/`),
so piping the boot anywhere can never block. `up` narrates every stage with its
elapsed time and ends by printing the tail of each service log. For a live view
run it again with `E2E_FOLLOW=1`, which streams those logs instead of returning
(Ctrl-C stops following, the stack keeps running). If a boot fails, read the log
— do not wait on a call that will not return. The run registry and those logs live
under the shared root (the main checkout), so `scripts/dev-status.sh` lists every
lane's stack no matter where it is invoked.

## A run starts its own web bundle, never a neighbour's

Playwright starts the web bundle from this tree and waits for it. Adoption of a
server that is already answering is opt-in: without `E2E_ALLOW_REUSE=1`, the
config probes the resolved web URL while it loads and fails with that URL and
the flag in the message. The check exists because a local run used to adopt
whatever answered on the port, often another checkout's build on the `:3000`
fallback, and then passed while measuring a tree without the change (issue
#260). Set the flag only when the harness started that server itself.
`scripts/p47-fidelity-audit.sh` does, and sets it for its Playwright step. CI
never reuses.

The same rule covers the ports `scripts/e2e-stack.sh` hands to its services.
`free_port` probes and closes, so another lane can take the port before the
service binds. The boot now retries a lost bind on a fresh port and counts a
health answer only while this run's own process is alive. The web port is not
bound by the script at all, because Playwright starts that bundle. Its search
now begins at a random offset instead of always at 3000, so two concurrent
lanes no longer both claim 3000.

## Deterministic demo state is mechanical, not tribal

The stack script reseeds (`seed-demo --force`), truncates `auth_lockouts` /
`auth_attempt_log`, and deletes per-user `onboarding.*`/`tours.*` rows before
bootstrap. Every suite run starts from the identical demo org. Nothing a
previous lane left behind is inherited.

## The demo smoke — the path every demo depends on

`e2e/flows/demo-smoke.spec.ts` walks the one happy path a prospect sees:
login → ticket create → note → timer start/stop → time entry → invoice draft →
portal view → BYOK surface. It rides `pnpm e2e` like any other spec, so every
lane that runs the suite keeps the demo path green, and it runs in the light and
dark projects only.

For a demo-focused run (boot, build, run just this spec, tear down), use one
command:

```
pnpm demo:smoke                     # boot, build, run, tear down
pnpm demo:smoke --keep              # leave the stack up afterwards
pnpm demo:smoke --no-boot           # use the stack already up
pnpm demo:smoke --ai-key "$OPENAI_API_KEY"   # also run the live BYOK probe
```

`scripts/demo-smoke.sh` boots through `scripts/e2e-stack.sh`, builds the web
bundle, runs the spec, and (with a key) runs `scripts/demo-ai-probe.mjs` for the
live completion + embedding proof. Without a key the spec still proves the AI
surface and its admission posture — the demo stack boots no provider runtime, so
a live call is the probe's job, not the suite's.

## Order-independence rule for flow authors

Flows must be green in ANY order, in BOTH projects (light before dark), and on
a dirty demo org:

1. **Login fixtures retry through the durable auth gate.** Never call the
   login endpoint once and throw on 401: `01-auth` arms the Wave 19 lockout
   (30s → doubling), which would 401 every later flow. Use `apiLogin` /
   `loginContext` from `e2e/helpers` (both retry with backoff through the
   gate). Anything that logs in through UI forms belongs in `01-auth` only.
   **If a flow arms a gate on purpose, it clears it before it ends.** A
   wrong password or a revoked-token refresh writes a counter keyed by the
   run's single egress IP, so the window it opens is global to the run, not
   local to the test. `01-auth`'s wrong-password case ends with a real
   `apiLogin()`, which is the product's own reset (`gate_clear` drops the IP
   and email keys). A leg that asserts reuse detection gets the same
   treatment by rotating once successfully afterwards. Success on a
   throttled surface always clears its own curve now — including refresh,
   which used to ratchet to the 1h cap and never come down (Wave 47 lane
   A26, `.kilo/worktrees` record in `internal/design/qa-p47-auth-gate-run-reds`).
2. **Stateful flows (onboarding, tours, merge queue) stage their own scratch
   state and restore what they armed.** Never assume pristine demo rows:
   - onboarding: re-arm via `/onboarding/reset/org` / `/reset/user` at test
     start (flow 12 does this)
   - tours: reset `tours.disabled` / `tours.completed` to their defaults at
     test start, and clear suppression you armed at test end (flow 13)
   - merge queue: stage candidates via feed-upsert with per-run unique ids
     (`Date.now()` suffix + random MACs), never reuse demo rows (flow 11).
3. **If a test asserts a row-level consequence, it must also be able to
   CREATE that row.** A test that only reads whatever the environment happens
   to contain is a flake in a shared org.
4. **A saved surface preference is user state, not spec state.** Default tab,
   filter and density are restored from `appearance.data_surfaces`
   (`apps/web/lib/data-surface-prefs.ts`) on mount, so a case that ends on
   "Approved" changes what the next case sees — and case order differs between
   the light and dark projects. `05-approvals` went red on exactly that. The
   fixture resets the document per case (`e2e/helpers/prefs.ts`,
   `resetSurfacePrefs`). A flow that deliberately sets a saved view resets it
   itself before it ends.
5. **Always request `ownerTokens` for API staging, never assume it matches the
   page session.** `authedPage` owns one login through the browser context and
   seeds that same pair. `ownerTokens` is a separate bearer session for
   `authedFetch`. Before Wave 62 the fixture seeded localStorage from a second
   login while the cookie jar held a different session, which armed the
   escalating refresh gate and turned unrelated specs red.

## Evidence writes stay inside the lane that writes them

A run writes evidence into the running lane's own directory, never into another
lane's committed record. `e2e/helpers/evidence.ts` resolves it: `E2E_EVIDENCE_DIR`
if set, else `design/qa-<branch>`, else `design/qa-<run id>`, else
`design/qa-<short sha>`. The branch name is the directory name, so the lane that
owns `design/qa-p34-plugin-surface-closeout` still lands there. Every other lane gets
its own directory. `design/` is a local, git-ignored scratch tree — `.gitignore`
ignores `/design/`, because that path used to hold the private design corpus and
still must never be committed. Capture output is scratch that a run rewrites, not
a record this repository ships. Specs and helpers must use `evidenceDir()`/`evidencePath()`
instead of a literal `design/qa-*` path — one sweep on 2026-10-16 rewrote seven
tracked files belonging to three other lanes, and a lane gating with `git add -A`
would have committed that over their records. `node scripts/check-evidence-writes.mjs`
fails the gate when a frozen path comes back into the suite, and `pnpm
evidence:check` runs it.

## The shared cargo target dir has a provenance guard

`scripts/e2e-stack.sh` picks the cache its own builds write into: the main
checkout's `.kilo/target-shared`, resolved through `git rev-parse
--git-common-dir` so a worktree boot joins the one build instead of paying for a
second (7.4 GB measured). Three things outrank that choice — an exported
`CARGO_TARGET_DIR`, a `build.target-dir` named by `.cargo/config.toml` or the P13
overlay it includes, and CI, which keeps the default `target/` a runner's rust
cache already populates. A checkout that already holds artifacts in its own
`target/` keeps them. `scripts/e2e-stack.sh --print-target-dir` prints the
directory and the rule that chose it. Where the dir is shared, cargo records
dep-info paths relative to the workspace root — so an artifact a
peer worktree built from different sources can pass this tree's freshness check
and get linked, producing a phantom `cannot find value …` or a
`built for newer 'macOS'` linker error charged to an innocent crate.
`scripts/lane-target-guard.py check --profile release --fix` closes it: it resets
what the verdict flagged for the profile being built — the workspace members
when a peer tree wrote them, the whole profile when the flagged writes landed
outside the member set (a bare `cargo test` writes third-party dev units too) —
and `mark` claims the directory after a successful build.
`scripts/e2e-stack.sh up` runs both around its release builds.
It also refuses to reset while a build holds the profile's own cargo lock
(`<target-dir>/<profile>/.cargo-lock`), so two sessions on one machine cannot
clean each other's artifacts. A refusal cleans nothing and exits 3: re-run once
that build finishes rather than reaching for `MARULA_LANE_GUARD=0`, which also
skips the `mark` steps. `--force` is the explicit override.
`pnpm target:check` reports the state by hand, and `scripts/repro-shared-target-poison.sh`
reproduces the failure and the fix on a throwaway workspace. A lane that resets
the directory by hand must pass `--release` — `cargo clean -p …` without it
leaves the poisoned release artifact in place.

A boot that fails before the registry entry is written now removes its own
container pair, so a failed `up` no longer leaves an unregistered stack behind
(`E2E_KEEP=1` opts out). It only ever touches the run id it created.

## The quality sweep

`pnpm e2e:flows` runs the flow projects. `pnpm e2e:quality` runs the breadth
sweep: every static staff and public surface at 1440, 1280, 1024, 768, 640 and
390, in light and dark, read-only, four workers. It judges findings against
`e2e/quality/baseline.json` and writes each surface's record under the running
lane's evidence directory (`quality/`).

- Rewrite the baseline deliberately:
  `QUALITY_UPDATE_BASELINE=1 pnpm exec playwright test --config=e2e/playwright.config.ts --project=quality --workers=1`.
  Review the diff like code. Every entry names an owner and an expiry. An
  expired entry fails the run.
- The interaction sweep clicks, so it needs its own stack run:
  `QUALITY_INTERACTIONS=1 QUALITY_MUTATING_STACK=1 pnpm exec playwright test --config=e2e/playwright.config.ts --project=quality --grep @interactions --workers=1`.
  It is report-only until `QUALITY_INTERACTIONS_GATE=1`, and it must not share a
  stack with the read-only run.
- Dynamic routes, portal routes and the two token surfaces are listed as skipped
  with a reason in `e2e/flows/quality-sweep.spec.ts`. The accounting test keeps
  that list honest.

## Visual baselines

`pnpm e2e:visual` compares 16 states in light and dark against committed PNGs:
the shell at three widths, the board index and kanban, the Workbench v2 and
classic ticket workspaces, two settings pages, the cheat-sheet dialog and the
money cluster. The classic workspace also records the container-query state,
where panes stack because the workspace box is under 768px while the viewport is
above the CSS breakpoint. One settings state records the table decision: every
column kept, sideways scroll, and a scroll container that is its own tab stop.

`e2e/visual/` owns the configs, the state list and the README with the masking
rules and the failure triage. The comparator self-test needs no stack:
`pnpm e2e:visual:self-test`. Baselines are split by platform, linux is the CI
truth, and `pnpm e2e:visual:update` rewrites only the platform it runs on, so
review the PNG diff and commit the set the change belongs to. The `visual` job
in `e2e.yml` runs on the schedule, on dispatch and on the `run-e2e-visual`
label. A dispatch with `visual_update` captures the linux set and uploads it.

## The account matrix

`pnpm e2e:roles` logs in as each shipped preset plus the seeded portal contact
and opens every static staff route, asserting the page or a typed refusal. It
mints the four presets the demo org does not seed through the invite API, with
the demo password, one user per worker.

Run it **before** the sweep on a stack: the durable auth gate is in-memory and
per stack, and the sweep's ~200 logins can arm it. Once armed, the app's refresh
retry keeps it engaged until the browser contexts close.

The matrix hard-loads every route, and the app's access token is memory-only, so
each document would rotate the refresh cookie once. A hundred rotations per actor
from one IP is not a browser pattern, and the gate throttles it — which the
matrix would read as a lost session. `pinRefresh` answers that rotation from the
token the run already holds, as a browser does across client-side navigation, and
re-logs in only when the token is about to expire.

## A known failure lives in `e2e/quarantine.json`

A red test that the team already knows about goes in `e2e/quarantine.json`
instead of staying red or being deleted. Each entry names its `spec`, an `owner`,
a `reason` and an `expires` date. The test title carries `@quarantine:<id>`. An entry matches that tag, never the
title, so retitling a test cannot move its quarantine. An auto fixture in
`e2e/helpers/quarantine.ts`, carried by the shared `test` in
`e2e/helpers/harness.ts`, turns a live entry into a visible skip:

- the skip reason names the owner and the expiry date.
- a `quarantine` annotation carries the same text into the JSON report.
- the CI log gets one line naming the test, the owner and the date.

An entry that expires fails the run instead of skipping the test, and so does a
tag with no entry, or a tag that fires from a spec other than the one registered.
The fixture belongs to the test type, so it runs for every test that uses the
shared `test`, in any file and in any order. A spec that imports
`@playwright/test` directly uses `quarantineTest` from the same module. The
checker below fails a spec that does neither.

`e2e/flows/quarantine-canary.spec.ts` throws whenever it runs. The only reason
the suite stays green is its live entry, so every run proves the skip still
works. When the canary goes red, the registry or the fixture is broken.

`E2E_QUARANTINE_FILE` points the hook at another file, which is how a gate
proves the mechanism on a fixture without committing a fake entry.

## Surface tags decide what a diff runs

Every spec declares at least one surface in a title or describe tag, for example
`@surface:stock` or `test.describe("...", { tag: "@surface:billing" }, ...)`.
The selector reads the tag from the spec source, so a describe-level tag
classifies the whole file.
`e2e/surface-map.json` maps product globs to those ids, and
`e2e/select-specs.mjs` turns changed paths into the specs a run should execute:

```bash
node e2e/select-specs.mjs --base origin/main          # one spec path per line
node e2e/select-specs.mjs --base origin/main --format args
node e2e/select-specs.mjs --paths apps/web/app/tickets/page.tsx
```

A path in `shared.paths` (`apps/web/lib/**`, `packages/**`, the Playwright
config) reaches every surface, so the selector returns the whole suite. A spec
that changed selects itself. A path under the watch roots that matches no
surface prints `UNCLASSIFIED <path>` and exits 2: the whole suite is printed as
a fallback, but the run is not the targeted one until the map learns the path.
`--allow-unclassified` accepts the fallback with exit 0.

`node e2e/check-e2e-registry.mjs` is the gate the e2e job runs before it boots
the stack: every entry and spec tag is valid, no entry has expired, every spec
declares at least one known surface, every surface is used by a spec, and every
tracked file under the watch roots is classified. Its `--self-test` proves each
failure on a temporary tree. The selector has its own `--self-test` for the
changed-path rules.

## Sharding is on request, never the default

The e2e job is a matrix, and the default matrix is one shard. A scheduled run and
a pull request labelled `run-e2e` pass `1/1` and skip the `--shard` flag, so
their command and report are unchanged. Two levers ask for more:

- dispatch the workflow with `shards: N` (1–16).
- add the `run-e2e-sharded` label to a pull request (four shards).

Each shard runs its slice of the flow projects and of the breadth sweep against
its own stack. The account matrix runs on shard 1 only, because it mints users
and its logins sit close to the stack's per-IP auth limit.
