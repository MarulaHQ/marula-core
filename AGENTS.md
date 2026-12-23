## Repo lookups: trail first when it is installed (BINDING, top-of-file)

Trail is optional for contributors. The repository ships trail wiring (a
`.trail/` scaffold and an optional MCP example), but you do not need trail to
build, test, or open a pull request. Use it when it is installed; otherwise use
the file tools normally.

When `trail` is on PATH and this checkout has `.trail/` or `graft/`:

- Prefer the trail MCP tools when your client exposes them: `trail_find_code`,
  `trail_find_all`, `trail_trace_calls`, `trail_file_api`, `trail_repo_map`,
  `trail_check_freshness`.
- Otherwise use the CLI:
  `trail ask "<q>" --source` / `trail grep "<literal>"` / `trail callers <sym>` /
  `trail skeleton <file>` / `trail map`.
- Grep-first is the wrong default here: one trail hit carries exact file:line
  spans for ~3% of the tokens reading or grepping the same code costs. Use plain
  grep only AFTER a trail attempt missed the file (unindexed paths: `fixtures/`,
  `.sqlx/`, `dist/`, evidence dirs). Full routing detail lives in "trail vs
  graphify" below. Record trail token savings in the lane landing record when
  the tool prints them ("🌱 trail saved ~N tokens").
- If `trail status` reports the map is not built, or a worktree copy is stale,
  run `trail build` in this checkout. Never commit, symlink, or force-add the
  map.

If `trail` is not installed, skip the trail step and use grep/read. The
plain-markdown notes in `.trail/learnings/` are worth reading when that
directory exists, but they are machine-local and gitignored, so a fresh clone
will not have them. Installing trail is optional:
`npm install -g @trailhq/trail-code && trail init --no-agents`.

Harness note: clients prefix MCP tool names with the server (`mcp__trail__…` in
Claude Code; the `trail` namespace in OpenCode). Use the names your client
exposes, otherwise the CLI. If a client defers MCP tools (names listed, schemas
withheld), load the six together in one lookup, never one at a time. OpenCode
users can copy `opencode.json.example` for the optional trail MCP entry; omit
it if trail is not installed.

**Worktree lanes: build your own graph at lane start (2026-09-18), when trail
is installed.** Every worktree lane runs `trail build` ONCE at lane start in its
worktree (deterministic AST-only, free) so its indexes reflect the lane's
branch, then re-runs it after big changes — instead of sharing the main repo's
graph via symlink (the old setup-script symlink is retired; stale shared spans
caused wrong file:line hits after merges). Some trail versions copy the graph
from another checkout when the local one is missing; a copy is not this
branch's map. If `trail status` does not report the map as in sync for this
directory, build it here. The map is GITIGNORED wherever it lands —
`.trail/cache/` through `.trail/.gitignore`, or the top-level `graft/` directory
through `.gitignore` in a checkout with no committed `.trail/` wiring yet —
never commit, symlink, or force-add it; if a lane ever sees either in
`git status`, fail the check and re-ignore rather than committing the graph.

## Optional tooling — nothing here is required to contribute

Several sections name tools the maintainers use: trail, graphify, lazyweb,
inspo, the vendored design and backend skills, SlopMonster and the review
gauntlet. None of them is required to build, test, or open a pull request; the
gauntlet section names `pre-review`, or the same pass done by hand, as the
binding minimum when the gauntlet cannot be installed. Each section says what to
do when its tool is absent. If a rule and a missing integration conflict, follow
the committed project conventions (`CONTRIBUTING.md`, `docs/theme.md`,
`.coderabbit.yaml`) and say in the pull request which tool you could not run.

## Repository boundary — this repo is the public product (BINDING, added 2026-10-21)

`marula-core` is the public product repository: it is what users clone. **Never add
company-internal material here** — not a build tracker, not lane evidence, not a security
audit, not strategy or commercial documents, not per-agent configs.

If something you expect is missing, it is not lost: ask the maintainer. Do not recreate it
here to make a path resolve, and do not cite a path that is not in this repository from
public prose — describe the thing instead.

Treat the commit history as public too. Do not add comments, docs or evidence that reveal internal
planning, customer data, credentials, or unfixed vulnerabilities.

## Lane isolation: worktrees, branches, pushes (BINDING, corrected 2026-10-18)

Three rules, from user directive:

- **Work in a worktree on the local machine.** That is the default for lane
  work; the user may direct otherwise. Create it at lane start
  (`git worktree add`, or your agent harness's worktree tool) and work there.
  The primary checkout stays
  on `main` and is not a lane's workspace — it is what you read for orientation
  and what you merge into.
- **Do not create branches unless instructed.** A lane worktree carries its own
  branch, and that branch is the lane's: it disappears with the worktree. Never
  make a second branch, a scratch branch, or one on the primary checkout unless
  the user asks for it by name.
- **Every commit is signed off, from the first one.** Use `git commit -s` (or
  put `Signed-off-by: <name> <email>` in the message yourself, matching your
  configured `user.name` and `user.email` exactly). The DCO and sign-off
  checks gate the whole pull request and refuse every commit in it for one
  missing trailer, so a lane that signs late has to rewrite its own history
  to fix it. That rewrite is what splits a local branch from the remote and
  turns a simple landing into a merge of two histories. Sign as you go.
- **Work lands by pull request.** Push the lane branch and open the PR — the
  branch only, never `main`, and never a force-push to a branch someone else
  is reviewing. "Landed" means **merged on the remote through a PR**, not
  merged into a local checkout. The PR is squash-merged, so the lane's
  individual commits never reach `main`: write each commit message so it
  stands on its own, and expect the squashed result to be the only history
  anyone else sees.
- **`main` is a mirror, not a workspace.** Do not commit to it, do not merge
  into it locally, and do not treat a local merge as a landing. After a PR
  merges, `git reset --hard origin/main` is the correct way to catch up:
  resetting a mirror loses nothing, while merging into it creates a second
  history of work that already shipped.

Pushing is a normal part of landing now, which is the one exception to "do
not act on the remote without being asked". Opening a PR is the deliverable;
merging it is the user's call unless they have said otherwise. For the nested
repos the coordinator decides when a branch is published.

A fresh worktree has no `node_modules` and no build output. Install and build
there at lane start; do not fall back to the primary checkout to dodge the
install, which is how a lane ends up editing `main`'s working tree.

## Lane preflight — the premise comes first (BINDING, added 2026-10-18)

A lane's first act is to test the premise it was launched on, not to start building. Check
what git can prove before writing anything: is the work already on `main`, has the file it
cites been deleted by the lane that already closed it, does the gate it quotes already pass,
does the prose still describe merged work as in flight? A flag is a prompt to read the code
it cites and decide — the check reports, it does not rule.

When the premise is already satisfied — the work is on `main`, or the file the row points at
was deleted by the lane that closed it — STOP. Report `STALE ROW <ID> — <evidence>` to the
coordinator and end the turn. Do not invent adjacent work to fill the lane, and do not close
the row yourself: a human decides whether the row is stale or the check is wrong.

The rule exists because five lanes launched against satisfied premises: `p43-signature-pad`,
`p45-rag-vector-namespace`, `p47-org-resource-quota-api`, `p44-ui-shared-css-closeout`, and
the eight Wave 49 rows that sat live for a day after every one of them had merged.

## UI skills (vendored design-engineering skills)

`/skills` on ui-skills.com: ui-skills-root, improve-ui, web-design-guidelines,
better-ui, interface-design, fixing-accessibility, rams. They are installed into the
agent workspace rather than committed to this repository, so resolve one by name
(`skill: ui-skills-root`) when your environment has it and let it point at its own
files. If they are not installed, `docs/theme.md` and the token rules below still
govern the work.
When doing UI work (building pages, components, polish, audits), consult these
when present:
- Routing: start from the ui-skills-root skill.
- Audits/reviews: improve-ui (audit → self-contained plan for another agent),
  web-design-guidelines, fixing-accessibility.
- Polish/craft: better-ui, interface-design (dashboards/admin/SaaS), rams.

**Override rules (always win over skill guidance):** `docs/theme.md` + Workbench
tokens (no off-palette colors, Ember interactive-only ≤5%) · Inter/JetBrains Mono
typography · motion law (≤120ms, transform/opacity, prefers-reduced-motion) ·
instant-first envelope patterns in `docs/instant-first.md`. Skills advise on
craft; they never change palette, typography, stack, or feature decisions.
Skill output that violates the token set or motion law is rejected, not applied.
Enforcement stays mechanical: CI hex-scan, typecheck/tests, the p11-ui-quality
lane's screenshot review.

## Design research — lazyweb + inspo MCPs (binding for UI/frontend lanes when available)

Every UI/frontend lane (any lane touching pages, views, flows, or UI polish)
should run design research through both MCPs BEFORE writing UI, so surfaces are
designed for ultimate UX and looks, not invented from scratch. This environment
treats both as mandatory (user directive 2026-09-25 — inspo joins lazyweb, not a
substitute).

If one of these MCPs is not installed in your environment, say so in the pull
request (or lane record), use the other leg and the project's own references
(`docs/theme.md`, the mockup pack when you have it), and cite the real product
screens you compared. If both are unavailable, say that both were unavailable,
research by hand from the project's references and any real product screens you
can reach, and name what you compared. The rule is to research before inventing;
an unavailable integration is not a reason to block the work.

Use both legs:

- **lazyweb MCP:** `/lazyweb-search-screens` for the surface's UI pattern (real
  product references ranked by visual search), `/lazyweb-search-flows` for
  multi-step journeys (onboarding, checkout, paywalls, sign-up), and
  `/lazyweb-search-experiments` when a conversion decision is involved.
- **inspo MCP:** `recommend` for a brief (or `search_screens` /
  `find_components` for a named pattern) to study real shipped composition,
  palette, type and density; pull `get_design_system` / `get_reference_jsx`
  only for the references actually kept. Take their composition, not their
  compliance — project tokens always win.
- **Aesthetic reference (2026-09-30, user directive — repointed from the retired
  Workbench mockup):**
  the mockup pack `marula-app-mockup-images` is the canonical look-and-feel
  reference. It is maintained privately and is **not part of this repository** —
  ask the maintainer for the current pack. If you do not have access, use
  `docs/theme.md` and the design references you do have, and say the pack was
  unavailable. Inside it, `source/marula-app-mockups.html`
  is the interactive mockup and `DESIGN-NOTES.md` carries the rules behind each
  state; `desktop/neutral/states/` and `mobile/light/states/` hold the per-state
  PNGs, `manifest.json` indexes all 70. It sets the bar for layout, hierarchy,
  density and both modes — use it alongside lazyweb research, which supplies
  pattern breadth. The pre-rebrand `meridian-ticket-workbench-html-mockup-v2.html`
  is kept in the private archive as history and is checked for geometry only.
- **Motion:** subtle, tasteful animation is encouraged — entrance/transition
  motion, staggered reveals, hover micro-feedback. Guardrails: transform/opacity
  only, ≤120ms, `prefers-reduced-motion` honored (`docs/theme.md` §5).
- Prefer finalizing useful references with
  `lazyweb_agentic_search_finalize` and citing them in the lane's evidence dir
  (`design/qa-*/`) alongside the REVIEW — the chosen references become part of
  the lane's verification record.

### Vision-review image batching (binding — provider hard limit)

Every browser vision review that evaluates screenshot evidence MUST batch the
captures: **NEVER send more than 30 images to the model provider in a single
request/context** — larger batches (e.g. 32) are rejected by the provider, the
review session dies mid-verdict, and recovery costs a minified-context re-run.
Proven pattern (Wave 17 lanes 8/12): evaluate captures in **≤8-image batches**,
record a per-batch verdict line in `REVIEW.md` as you go, then summarize the
overall verdict — a review tool call that would attach more than 30 images is a
bug, not a shortcut. This applies to review sessions, review subagents, and any
peer-agent request that carries captures.
- `/lazyweb-growth-report` only when the user explicitly asks for one; never
  auto-start reports.

**Override rules apply to lazyweb output too:** `docs/theme.md` + Workbench
tokens (no off-palette colors, Ember interactive-only ≤5%) · Inter/JetBrains
Mono typography · motion law (≤120ms, transform/opacity, prefers-reduced-motion)
· instant-first envelope patterns in `docs/instant-first.md`. Lazyweb
references inspire layout, hierarchy, density, and flow; they never change
palette, typography, stack, or feature decisions. Output that violates the
token set or motion law is rejected, not applied.

## Backend skills (vendored)

When your environment carries them, the installed skill set also has stack
skills: rust-best-practices (Apollo handbook), postgres-best-practices (Supabase;
includes RLS performance + connection pooling references), stripe-best-practices
(for the future PaymentProvider adapter), insecure-defaults (Trail of Bits; audit
command + pattern catalogs for the Phase-4 security pass). Backend lanes: load
rust-best-practices for all Rust work, postgres-best-practices when writing
migrations/queries/RLS policies. Without the skills, `CONTRIBUTING.md` and the
codebase conventions still apply.
Builds share one target dir per machine (`.kilo/target-shared`, disk guardrails DX6)
when the checkout ran `scripts/p13-build-env.sh enable --share-target`; the key cannot
live in the tracked `.cargo/config.toml`, because cargo ranks that file above its own
includes, so it lives in the untracked `.cargo/p13-fast.local.toml`. CI and a fresh
clone get cargo's default `target/`. Disk housekeeping is `scripts/dev-clean.sh`
(dry-run default, `--go` applies).

## Prose must pass SlopMonster (BINDING, all agents)

**Scope: prose written for humans.** Landing and marketing copy, READMEs, docs prose,
emails, UI copy with full sentences, and the lane evidence documents that carry a verdict
(`LANDING.md`, `REVIEW.md`, `GATES.md`, `PLAN.md`, `RESEARCH.md`). Any prose an agent
writes or edits in those files must be evaluated with the SlopMonster
skill (`skill: slopmonster`). Load it before writing the prose, then run the scorer it
ships with: `python3 <slopmonster skill>/tools/deslop.py <file>`.
Ship only at **5/5 CLEAN** (use `--allow-proof` only when a number is real and
evidenced). If the score is below 5, clean it following the skill's loop
(kill vocabulary → kill constructions → put a person back in) and re-lint.

If the SlopMonster skill is not installed, apply the same loop by hand: cut
filler vocabulary and stock constructions, prefer concrete nouns and verbs, and
keep only claims a person could defend. The scorer is a gate where it exists,
not a prerequisite for an outside contribution.

**Out of scope (ruled 2026-10-16, user directive).** This file. It is a dense technical
register whose sections are tables, `file:line` citations and code spans; the scorer is
written for prose, and it scores lines no agent has touched below the bar. Holding it to
that was unsatisfiable, so it is not a ship gate here. Write it plainly and economically as
before; the rule simply does not gate it.

This is not needed for code, code comments, logs, git messages, or prose inside
`code` spans/fenced blocks — the scorer skips those too.

## Env orchestration: ONE entry point for lane stack boots (BINDING, all lanes)

Every lane that boots the demo/test stack — Playwright E2E checks, manual
boot, openapi pin regen, scratch verification — routes through
`scripts/e2e-stack.sh` (Wave 37 lane 1, `p37-env-orchestration`):

- `scripts/e2e-stack.sh` up: per-run DB name + random high ports + run-id-keyed
  container names (pgvector + Valkey), mechanical deterministic reseed
  (seed-demo --force + auth-lockout/onboarding/tours reset), boots core-api +
  worker, and writes `e2e/.e2e-stack.env` (which Playwright's config and
  `scripts/e2e-build-web.sh` read — never set NEXT_PUBLIC_API_URL/ports by
  hand).
- Teardown: `scripts/e2e-stack.sh down <RUN_ID>` — removes ONLY that run id's
  processes/containers; never a parallel lane's DB. (E2E_FOREGROUND traps on
  its own run id too.)
- `scripts/e2e-stack.sh` up RETURNS once core-api and the worker answer their
  health checks: they detach with their own stdio (`</dev/null`, logs at
  `.kilo/e2e-logs/<run>/{core-api,worker}.log`), so piping `up` can never
  block. `up` narrates each stage with its elapsed time and prints the tail of
  both service logs when it finishes; `E2E_FOLLOW=1` streams those logs live
  instead of returning (Ctrl-C stops following, the stack keeps running). Read a
  boot failure from the log path, not from a call that never returns.
- `scripts/dev-status.sh` shows every registered run (pids, ports, env
  fingerprint) — check it BEFORE killing anything that looks like a straggler,
  and never kill processes outside your own run id. It resolves the SHARED root
  (the main checkout) and also scans worktree registries, so a stack booted
  inside a lane worktree is visible from `main`. The run registry and service
  logs live under that shared root; only `e2e/.e2e-stack.env` stays in the
  checkout that ran the boot.
- **Owned runs and the reaper (Wave 47 lane A23).** `up` records the owner
  beside the run — the agent session id and the pid of the process that dies
  with it — so an owner that is gone reads differently from an owner that is
  idle. `scripts/dev-status.sh --reap` reclaims only runs whose owner is gone,
  refuses every run whose owner is alive, and exits non-zero when a run it
  claimed is still holding resources; it never prints a success line for work
  it did not verify. An entry with no recorded owner is refused and named for a
  human — silence is not proof that the owner died (an instrument can fail
  after measuring and before writing). A live owner that has landed nothing for
  `MARULA_STALL_HOURS` (default 4) prints `WARN STALLED` with its teardown
  command, so a stalled lane announces itself instead of holding ports. Lanes
  that want the evidence half of that check export `MARULA_EVIDENCE_DIR` before
  `up`; without it the check reads commits only.
- `scripts/regen-openapi-pins.sh` is the only sanctioned way to re-pin the
  OpenAPI snapshots (compact byte-identical pair + SDK regen + gate).
- Frontend verification stays frontend-tooling-only (typecheck/lint/targeted
  Playwright), per ui-tranches_cargo_check_limits.
- Flow-author rules (order independence, durable-gate login retry): `e2e/README.md`.

## Lanes never park work in an anonymous stash (BINDING, added 2026-10-26)

One stash stack is shared by every worktree of a repository: the ref lives in
the common `.git`, entries are anonymous, and `pop` means "the top of the
stack", not "mine". On 2026-10-17 the stack here carried 13 entries from other
lanes, and a path-limited `git stash push` that created nothing was followed by
a `pop` that restored a foreign entry and conflicted on a peer's file. Nothing
was lost that time, by luck rather than design.

- A lane that needs scratch work parks it somewhere addressable: its own
  branch, a WIP commit, or at minimum a named stash —
  `git stash push -m "<lane> <purpose>"` — taken back by that name
  (`git stash list`, then `git stash pop stash@{N}`), never by bare `pop`.
- `node scripts/check-lane-stash.mjs` enforces the naming half. An entry whose
  subject git generated itself (`WIP on`, `index on`, `untracked files on`) has
  no owner a lane can prove, and the check fails on it; its `--self-test`
  proves the classifier in a temporary repo, with no stack involved.
- Dropping an entry is a ruling, not a cleanup: read it with
  `git stash show -p <ref>`, decide dead or unlanded, and drop only the dead
  ones. When the entry belongs to someone else, a human makes that call.

## Lane gate pause — wait for user go-ahead (BINDING, all new lanes)

Every NEW lane/agent session — or every merge group of parallel lanes — stops
once and waits for the user before running heavy verification (user directive
2026-09-25 — now the standing standard for all lanes):

- Research, implementation, and light checks (typecheck/lint/unit tests on the
  touched packages) proceed freely.
- Before the FIRST heavy gate run — any workspace `cargo` command (build/
  check/test/clippy/sqlx prepare) or any full suite / E2E / Playwright /
  Maestro run / `scripts/e2e-stack.sh` boot — the lane, or the group's
  integration owner, ENDS ITS TURN with a `READY FOR GATES — awaiting user
  go-ahead` report listing the exact commands it will run, in order, and the
  evidence it will capture. It must not start them, background them, or
  continue until the user replies.
- The lane's native to-do list marks the gate step pending with the pause
  noted, so an idle lane reads as "waiting for go-ahead", not stalled.
- Merge only after the user-approved gate run is green. Close-out is the landing
  record and the **pull request**; the merge itself is the user's call unless
  they have said otherwise.
- **Worktree cleanup after landing (corrected 2026-10-18, user directive).** The
  old "no worktree removal by tooling" rule was written for **Kilo Code**, whose
  worktree handling is fragile, and it still applies there: leave Kilo Code's
  worktree pool alone (it lives under the agent's own data directory). Agent
  worktrees are cleared by the agent that owns them once the lane has fully
  landed — the pull request merged on the remote, landing record written,
  tracker row moved. Confirm with `git worktree list` that the branch's content
  is on `origin/main` and the tree clean, then remove it. Never remove a
  worktree whose work is not on the remote, whose tree is dirty, or that hosts a
  stack registered in `scripts/dev-status.sh`: a worktree holds the only copy
  until the PR merges.

### Cheap gates: the arithmetic, and the three commands

Added 2026-10-28; counts updated 2026-12-23 after Wave 5 (#323).
It is big, and measured: `core-api` has 32 integration targets after the Wave 5
consolidation, each its own crate that statically links the whole product, and
each binary is ~350 MB (the small pure/support ones are 4–49 MB). A fresh test
build measured 10,374.6 MiB of executables in a 14,523 MiB target directory and
285 s cold on the Apple Silicon dev box; the 45-target baseline before Wave 5 was
13,905.4 MiB, 18,151 MiB and 332 s. `[profile.test]` already carries no debug
info (DX6d), so that size is the layout, not leftover symbols. The before/after
table lives in `docs/perf.md` §Test binary consolidation.

Two things follow. A full suite needs ~15 GB of headroom before it starts, and
cargo additionally never collects superseded generations, so a cache that has
run several cycles holds a multiple of that until something sweeps it.

So a lane gate is three commands, cheapest first:

- **Touched targets only** — `scripts/p13-test.sh -p <pkg> --test <flow>` builds
  one binary instead of every target. This is the default for a lane.
- **Sweep before a heavy run** — `scripts/p13-test.sh --sweep 2 -p <pkg>` collects
  artifact generations older than two days first, so the run starts from one
  generation instead of many.
- **Batch a full package on a tight disk** —
  `scripts/p13-test.sh --batch 12 -p core-api` runs the targets in chunks and
  collects the package's artifacts between them, so peak disk is one chunk
  (~12 × 350 MB) instead of all 32 (~15 GB). `--print-plan` shows the chunks and
  runs nothing.

The durable fix is fewer binaries, not a bigger disk: collapsing targets that
carry no process-global state into `tests/<group>/main.rs` cuts both the count
and the link cost. The `test-binaries` rollout took 113 targets to 41, and Wave 5
(#323) took 45 to 32 by grouping the pure `contracts`, serial `auth_bounds` and
`serial_flows`, and DB `runtime_flows` suites and folding `authz_matrix` into
`http_flows`. The 14 targets that remain standalone say why in their module
header: six reset the schema once per process and eight need process-global
env/config or the shared realtime hub. The original pilot measured 4 → 1 as
900.7 MiB → 225.4 MiB and −77% CPU on the link.

The workspace sweep stays an integration-owner act, not a per-lane one. A
worktree that builds into its own `target/` pays for a second copy of every
dependency; `scripts/p13-build-env.sh enable --share-target` is what makes lanes
share one cache, and `scripts/dev-clean.sh` now names the directory it measured
when the cache is large.

## Every commit is reviewed before it is made (BINDING, all agents)

Added 2026-10-22 by user directive. The gate set proves that a merged tree builds
and passes; it never looks at one diff. So the agent that writes a commit reviews
it first, on four axes:

- **Security** — trust boundaries, authz and RLS scoping on every new query,
  input validation, secrets in code, logs or fixtures, and the risk a new
  dependency brings. Load `skill: insecure-defaults` for the pattern catalog and
  `skill: security-audit` for the review itself when your environment has them.
  Without them, apply the same questions by hand: who controls the input, what
  the query is scoped to, what leaks into logs, and what the new dependency
  brings. The audit skill's guidance mode is what one commit needs; its full
  six-phase audit is a lane of its own, asked for by name, never step one of a
  commit.
- **Speed** — query plans and N+1s, work added to a hot path, payload and bundle
  growth, round trips that one call could replace.
- **Functionality** — the change does what the row asked, the error, empty and
  retry paths hold, and a test or a reproduced command proves it.
- **Quality** — naming, layering, duplication, dead code, doc comments, and a
  tree that is `fmt` and clippy clean.

Record the verdict in the commit body when the commit stands on its own, or in
the lane's `REVIEW.md` when the lane is bigger than one commit. A commit that
fails an axis is fixed before it is written, not left for the gate run to find.

This holds for merge-group lanes as well: the light-check allowance below says
which **gates** a lane may skip, not whether it reviews the diff it commits. A
lane that commits still reviews every commit it makes.

## Version bumps are declared in the pull request (BINDING, added 2026-11-17)

Added by user directive after a month of user-facing work shipped with no
release notes and no bump. The release note is now part of the change, not a
reconstruction at tag time.

- **Every pull request that changes product code carries one fragment** in
  `release-notes/unreleased/`, written with
  `node scripts/release-note.mjs add --bump <patch|minor|none> --section <…> --note "…"`.
  The `Release note` check fails a product diff with no fragment; tests, docs,
  `e2e/`, `scripts/`, `.github/`, the version manifests and the generated
  OpenAPI/SDK files are exempt by path.
- **Pick the bump by what a user gets, not by how much code moved.**
  `minor` is a capability someone can use (a module, a surface, a connection, a
  field that saves). `patch` is a fix to something that already works.
  `none` is product code with no user-visible change (a refactor, groundwork
  nothing reads yet) — its fragment uses `### Internal` and never reaches the
  changelog. In the 0.x series `minor` moves the middle number: 0.3.7 → 0.4.0.
- **Write the bullet in the user's voice**, under the changelog section it
  belongs to (`Added`, `Changed`, `Fixed`, `Security`). No wave, lane, PR or
  file numbers; the changelog is published on getmarula.com.
- **Ask for a suggestion when unsure**:
  `node scripts/release-note.mjs advise --base origin/main` classifies the diff
  by path and prints which file made it think so. The suggestion is a starting
  point; the fragment is the decision, and it is reviewable.
- **The release itself is a lane**: `plan` (the next version and why), then
  `apply --date YYYY-MM-DD` (folds fragments into `CHANGELOG.md`, deletes them,
  bumps `Cargo.toml` and the eight `package.json` files), then
  `scripts/regen-openapi-pins.sh`, the docs reference regen, and the signed tag.
  Never hand-edit a version file or a changelog heading; `apply` is the only
  writer, so the number cannot move in seven files and not the eighth.

## Before a pull request: run the review gauntlet (BINDING, added 2026-11-17; gauntlet named 2026-11-21)

Added by user directive. CodeRabbit reviews every PR against this repository's
path instructions, so most of its findings are a rule this repo already wrote
down. The lane runs `skill: marula-review-gauntlet` on its own diff before it
opens a pull request, and again before a push that changes code on an open PR.
The overlay runs the portable `review-gauntlet` loop and then the CodeRabbit
oracle. That loop runs `skill: pre-review` as its first pass, so it replaces the
pre-review step rather than adding to it: one loop, not two. Install both skills
from `github.com/MarulaHQ/marula-review-gauntlet-skill` with its `deploy.sh`,
which links them into every agent skills directory. A contributor who cannot
install them runs `skill: pre-review` alone, or does the same pass by hand: that
is the binding minimum, and the lane records under "Not verified" that the
gauntlet did not run.

- **Load the contract first.** The gauntlet reads `reviews.path_instructions`
  in `.coderabbit.yaml` for the paths the diff touches, and `CONTRIBUTING.md`
  for the ground rules. Every matching bullet is satisfied or deliberately
  overridden before the diff leaves the machine.
- **Run the mechanical half when the skill is installed.**
  `tools/gauntlet.sh <base>` in the skill extends
  the pre-review sweep with the checks this repository's findings needed: dead
  doc links and backticked paths, environment variables documented but not
  read, `actionlint`, `shellcheck`, `helm lint` and `helm template`, and PR
  body completeness. `tools/prereview-sweep.sh <base>` still ships beside the
  pre-review skill and runs inside pass 1; it reports added-line candidates
  plus the migration, `map_unique_constraint` and `.sqlx/` whole-diff checks.
- **Run the passes the diff needs.** Correctness and state; logic and pitfalls;
  security with Cloudflare `security-audit` in guidance mode; docs and claims;
  CI, shell and Helm; frontend when UI changed. Prose is a pass of its own,
  because it produced a third of the external findings. The security pass is
  never skipped on a trust boundary.
- **Fix the class, not the instance.** A finding in one page or handler is
  checked in its siblings and in the file's other branches. One unencoded id
  across five pages is one habit, not five decisions.
- **Record a decline.** A finding the lane will not fix names its reason and
  where that reason lives: a module header, a narrowed path instruction, or a
  follow-up issue. A repeat of the same decline means the rule is wrong, so the
  path instruction changes in that PR instead of the argument.
- **Carry the report into the PR.** Fixed, swept, open and declined, in the
  skill's output format, belong in the PR description or the lane's landing
  record, so the reviewer and the maintainer read one account of the diff.
- **Use the oracle before the push.** When the CodeRabbit CLI is installed, run
  `coderabbit review --agent --committed --deep --gate major --base <the branch
  the PR targets>`. Without `--base` the CLI uses its own default, which is
  `main`, so a PR to a release branch reviews a different diff. Exit `2` blocks
  on a finding at or above major, and exit `1` is an incomplete review, not a
  pass. Do not loop it: the hourly allowance is shared with the PR review.

The loop stops when a full cycle finds nothing new and every earlier finding is
fixed with a verification or declined with a recorded reason. Three cycles is
the cap; if the third still finds new classes, that is a design problem, and it
is reported rather than looped. The mechanical half is cheap. The model passes
are the cost, which is why the skill scopes each pass to its files and re-reviews
only the fix diff from cycle two. The gauntlet does not replace the four-axis
commit review above, nor the gate run a lane still needs approval to start.

If the `pre-review` skill is not installed, do the same pass by hand: read
`reviews.path_instructions` in `.coderabbit.yaml` for the paths the diff
touches, read `CONTRIBUTING.md`, and walk the added lines against both. The
skill and sweeper automate the pass; they are not a prerequisite for an outside
contribution.

## Parallel lanes: merge groups (BINDING, default for parallel work)

Parallel lanes are planned in **merge groups**, not as independent lanes that
each drag the full gate set through their own tree. The waste the rule removes
is the repeated workspace build/test/clippy run; the guarantee it keeps is that
the merged tree, not each lane, is what gets verified (user directive
2026-10-20):

- The wave plan assigns every parallel lane to a group and names a **file
  owner** for shared files. Two lanes never edit the same file in the same
  group; if they must, they are sequenced.
- One **integration worktree** and one integration branch per group, created
  from `main`. Lanes branch from it. This is the standing exception to "do not
  create branches unless instructed" — the group branch is instructed by the
  plan. Lanes push only their own branch; the group's PR is opened from the
  integration branch once the lanes are merged into it.
- Lanes run **light checks only** (`fmt`, `cargo check` on touched crates,
  package-level unit tests, typecheck/lint on touched apps). They do not run
  workspace `cargo test`, clippy `-D warnings`, E2E, Playwright, or the stack.
- The plan names an **integration owner** (a lane in the group, not a separate
  coordination lane). When every lane reports ready, the owner merges them into
  the integration branch, resolves conflicts, and runs the **group gate once**.
- Fixes happen on the integration branch. Each lane keeps its evidence
  directory, but its `GATES.md` points at the group's merged run instead of
  claiming a private one.
- One `READY FOR GATES` pause per group. After the user-approved run is green,
  the group opens its pull request and, once that merges, its worktrees are
  removed.
- P16-style final acts and any lane the plan marks solo keep the old
  per-lane gate rule.

The rules above are complete for contributors; nothing here depends on a
separate document. Maintainers keep the full merge-group mechanics and a worked
example privately, but a pull request can be opened with only what this section
says.

## Lane to-do lists (all agent worktrees)

Every worktree lane decomposes its assigned scope into a to-do list at lane
start — one item per concrete deliverable — and updates it in real time: in
progress while working, done the moment an item completes, blockers called out
inline. Use your harness's native task or todo tool when it has one (Kilo:
`todowrite`). If the harness exposes no native list, keep the plan in the
session and report progress in messages. Do NOT create a markdown task file
(LANE-TASKLIST.md or similar) as a substitute. An out-of-date list reads as a
stalled lane.

## Codebase lookups: trail vs graphify (routing rule)

Two graph tools coexist in this repo. Route by question shape — never run both
speculatively in parallel for the same question:

- **trail (default for all concrete work when installed):** any question whose
  answer lives at
  specific code locations — "where is X handled", "how does this function work",
  "who calls this", scoping an edit, skimming an API surface, exhaustive
  occurrence sweeps. Start with `trail ask "<q>" --source`; `trail grep` when
  you need every occurrence; `trail callers` / `trail skeleton` for structure.
  Answers carry exact file:line spans — cite them and edit straight from them.
- **graphify (structural / semantic questions, only when the graph exists):**
  architecture-level asks where the answer is about shape, not locations — "what
  are the major subsystems", "which modules are god nodes / highest fan-in",
  community/cluster views, concept explanations spanning many areas, onboarding
  orientation. Use it only when `graphify-out/graph.json` exists and the
  `graphify` command is installed; if either is missing, say which is missing
  and use trail when installed. If trail is unavailable too, say so and use
  file tools.
  When both are present, use `graphify query` / `path` / `explain`,
  `graphify-out/wiki/index.md`, or GRAPH_REPORT.md for broad review. Also always
  when the user types `/graphify`.
- **Tie-breaker:** if a question is both (e.g. "explain payment sync"), run one
  cheap `trail ask` first when trail is installed; escalate to graphify only if
  the answer spans multiple subsystems or the trail results don't connect the
  pieces. If trail is unavailable, say so and use graphify when available, or
  file tools when it is not; report any missing graphify prerequisites.

Freshness after code changes: run `graphify update .` only when
`graphify-out/graph.json` exists and the `graphify` command is installed; run
`trail build` after big changes when trail is installed. Both are
deterministic/AST-only, no API cost.

## graphify (optional; only when the graph exists)

`graphify-out/` is machine-generated and gitignored, so it is often absent on a
fresh checkout or a new worktree. Use graphify only when
`graphify-out/graph.json` exists and the `graphify` command is available. If
either is missing, say so and use trail when installed. If trail is also
unavailable, say so and use file tools.

When the user types `/graphify`, use the installed graphify skill or
instructions before anything else.

Rules:
- If `graphify-out/` is absent or the `graphify` command is not installed, do
  not run `graphify query` or cite its output. Say which is missing and use
  trail when installed (the default for concrete code questions); otherwise,
  say trail is unavailable and use file tools.
- Route codebase questions per the "trail vs graphify (routing rule)" section
  above: graphify handles structural/semantic questions (subsystems, god nodes,
  communities, cross-cutting concepts), NOT the default for concrete code
  lookups — those go to trail.
- Use `graphify path "<A>" "<B>"` for relationships and `graphify explain
  "<concept>"` for focused concepts. These return a scoped subgraph, usually
  much smaller than GRAPH_REPORT.md or raw grep output.
- Dirty graphify-out/ files are expected after hooks or incremental updates;
  dirty graph files are not a reason to skip graphify. Only skip graphify if the
  task is about stale or incorrect graph output, or the user explicitly says not
  to use it.
- If graphify-out/wiki/index.md exists, use it for broad navigation instead of
  raw source browsing.
- Read graphify-out/GRAPH_REPORT.md only for broad architecture review or when
  query/path/explain do not surface enough context.
- After modifying code, run `graphify update .` only if the graph already
  exists; keep an existing graph current rather than creating one unasked.

<!-- trail:start -->
## Trail — repo context graph

This repo is indexed in `.trail/cache/`: small linked markdown nodes that explain each
system and carry exact file:line spans, kept in sync with the code through git.

With trail installed, for any task here — understanding how something works,
finding where code lives, or scoping a change — get context from the graph
before grepping or opening source files. Re-ask freely (it's cheap) and reuse
literal identifiers you already have (symbol, error string, file name) as the
query. New to this repo? Run `trail map` first — a token-budgeted orientation
(dir clusters, hubs, hotspots), no LLM, no key. Without trail, use grep and file
reads normally and read `.trail/learnings/` when that directory exists.

- Run `trail ask "<your question>" --source` → ranked nodes with the relevant
  code spans inlined (each hit's ≤8-line crux by default; `--full` for whole
  definitions when the crux isn't enough). Match the tool to the task shape:
  for understanding or editing, the top node IS the answer — cite its
  `covers:` file:line spans and edit straight from `--source`. For
  exhaustive tasks ("every occurrence / every caller of this pattern"), ranked
  results are top-N, not complete — run `trail grep "<literal>"` instead
  (exhaustive over indexed files, grouped by enclosing symbol), falling back
  to raw `grep -rn` only for unindexed files.
- `trail skeleton <file>` → every definition's signature + span, ~10× cheaper
  than reading the file; use it to skim an API surface.
- `trail callers <symbol>` gives precomputed, exact edges — who calls this.
  Add `--direction out` for what it calls, or `--depth N` to walk
  transitively for the full blast radius. For structural questions, skip
  ranking and use this directly.
- Or browse: `.trail/cache/INDEX.md` lists every node; follow the links.
- Monorepos and folders of multiple repos rank fairly across sub-projects —
  hits carry `[scope/]` labels naming which one they're from. Narrow with
  `trail ask "<task>" --in <scope>/` once you know where you're working.

If a returned span is truncated ("+N more lines"), open the file at that exact
range before finalizing. Only open source files when a node genuinely lacks a
needed detail, and then at the exact file:line the node points to — never
re-read whole files.

After big code changes, refresh the graph with `trail build` when trail is
installed (deterministic, no API key, $0).
<!-- trail:end -->
