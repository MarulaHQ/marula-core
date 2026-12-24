# Workflows

What runs, when, and why. Wave 52 lane `p52-ci-gates-restore` split the old
`.disabled` set in two: a small per-push set that decides whether a change may
merge, and a nightly set for the checks that need a long clock, a simulator, a
Docker daemon or a signature database.

| File | Trigger | Jobs | State |
| --- | --- | --- | --- |
| `ci.yml` | pull request, push to `main` | `boundary`, `uninstall-scripts`, `rust`, `frontend`, `lockfile`, `ui-gates`, `token-conformance`, `migrations`, `upgrade-scope`, `upgrade-matrix`, `openapi-pins`, `container-lint`, `container-security`, `rls-pool-reads`, `rls-coverage`, `rust-contract` | **enabled 2026-10-31** — the 2026-10-29 pause is over by user direction, so the merge-blocking set runs again. Renaming the file is still the switch. Adding `.disabled` parks it without deleting it. While it was off, nothing on a pull request was red and the pages that cite it as enforcement (`docs/perf.md`, `docs/theme.md`, `docs/upgrade-compatibility-policy.md`, `docs/tech-stack.md`) described a gate that was not running |
| `installer-lint.yml` | pull request and push to `main` touching `installer/`, `apps/installer/`, `crates/`, `plugins/`, `.cargo/`, `rust-toolchain.toml`, `Cargo.toml` or `Cargo.lock`, manual dispatch | `installer` | enabled — `ci.yml` excludes the Tauri member because its GTK/WebKit header install is network-bound (42s once, then 589s, 809s, 1135s) for exactly one test. This file is where that clippy and that test still run. It is not a required status check, which is what makes a path-filtered trigger safe: a skipped required check never reports and blocks the pull request forever. The cost is stated rather than hidden: the install still runs on any change in the crate's dependency graph (which is most Rust changes), so the gain is one install per push instead of two, in a job that does not gate the merge and does not sit on the critical path |
| `nightly.yml.disabled` | schedule 05:30 UTC, manual dispatch | `perf-smoke`, `perf-load-budget`, `perf-scale-100k`, `domain-coverage`, `clamd-live` | parked — the heavy scheduled set, by user direction 2026-10-21: minutes, not doubt |
| `e2e.yml` | schedule 05:30 UTC, pull request labelled `run-e2e` or `run-e2e-sharded`, manual dispatch (`shards`, `visual_update`) | `plan`, `e2e`, `flake-budget`, `visual`, `interaction-gate` | **enabled 2026-11-15** — the Playwright suite owns its triggers. It ran only on the night schedule while it lived in `nightly.yml`, which meant a flow regression waited a day and a reviewer had no way to ask for the suite on the pull request in front of them. The label is the gate: an unlabelled pull request pays nothing. `plan` resolves the shard matrix, `e2e` runs the flow and breadth slices, and `flake-budget` applies one retry budget to the combined reports. `run-e2e-sharded` is the same lever at four shards, and the `shards` dispatch input picks 1 to 16. `visual` compares the linux screenshot baselines on the schedule and through the `run-e2e-visual` label, and a `visual_update` dispatch captures and uploads them instead. `interaction-gate` clicks every control on its own stack and rides the schedule and a manual dispatch, never a label |
| `qa-studio.yml` | manual dispatch only (`surfaces`, `roles`, `widths`, `themes`, `skip_collect`, `skip_capture`) | `studio` | **enabled 2026-12-10** — one dispatch boots the seeded demo stack, runs the account matrix and the breadth sweep, takes the screenshot matrix and uploads the review pack (`pack.html`, `pack.json`, `walk.md` and the captures) with the service logs uploaded on failure. It has no push, pull-request or schedule trigger: it is tens of minutes of work and it decides nothing about a merge |
| `contract.yml` | schedule 04:15 UTC (read-only sweep), schedule 06:00 UTC nightly (one mutation shard, and a full sweep takes 12 nights), schedule 05:00 UTC on the first of the month (mutation floor over the completed cycle), pull request touching money or policy (mutation), pull request labelled `run-contract` or `run-mutants`, manual dispatch | `schemathesis`, `mutants`, `mutants-scope`, `mutants-floor` | **enabled 2026-12-05** — Schemathesis holds the served OpenAPI document to the HTTP contract, and mutation testing asks whether any test notices a one-expression change. The sweep needs a booted disposable stack. The mutation job needs only a database and rebuilds the mutated package per mutant. So the sweep runs nightly, the mutation trend runs one shard nightly, and either can be asked for on a label or a path-scoped diff. Neither is a merge gate: the sweep is expected to reach zero findings and stay there, and survivors are published as a trend |
| `native.yml` | pull request touching `native/`, `packages/ui-native/`, `packages/sdk/`, the lockfile or workspace manifests; schedule 05:45 UTC; manual dispatch | `native-checks`, `maestro-ios` | **enabled 2026-12-04** — `native-checks` (typecheck, lint, unit, Expo web export, ubuntu minutes) is back on the pull-request path, path-filtered and not a required check, so a skipped run cannot block a merge. `maestro-ios` keeps its `if: github.event_name != 'pull_request'` guard: the macOS simulator lane runs nightly and at lane close only |
| `changesets.yml` | push to `main` | `version` | enabled |
| `release-installer.yml` | `v*.*.*` tag, pull request touching the installer, manual dispatch | `version`, `scripts`, `build` (one leg per platform), `offline` (Linux legs), `publish` | enabled — builds, signs and checksums the release artifacts onto the run. Attaching them to a release page is the maintainer's step |
| `package-managers.yml` | pull request touching its scripts, release published, manual dispatch | `scripts`, `homebrew`, `linux-package-build`, `linux-package-test`, `windows-package-build`, `windows-package-test`; on a release `release-homebrew`, `release-linux-packages`, `release-winget`, `release-winget-test` | **enabled 2026-12-22** — builds and tests the Homebrew formula/cask, apt and dnf packages/repositories, Windows NSIS installer and winget manifests. Pull requests use local taps, local file repositories and an ephemeral GPG key; releases publish only when the channel's credential is configured and otherwise keep the generated files as artifacts |
| `dco.yml` | pull request | `sign-off` | enabled |
| `preview.yml.disabled` | none | `teardown`, `preview` | disabled — needs a host, DNS, TLS and deploy credentials that no workflow can create |
| `release.yml.disabled` | none | `images`, `scan`, `chart` | disabled — pushes artifacts to a registry and a release page, which is the maintainer's publishing decision |

`ga-gates.yml` no longer exists. Its five jobs were folded into this split:
`api-contract-tests` and `u9-customization-crosscheck` into `ci.yml`,
`perf-smoke` into `nightly.yml`, `domain-coverage` and the trivy config scan
into `nightly.yml`, and the three hadolint steps into `ci.yml` as
`container-lint`. Folding beat renaming: its `on:` block had been commented out,
so it was a job list with no owner.

## What decides the side of the split

A job runs per push when it finishes in minutes, needs nothing a runner does not
already have, and fails the same way on a developer's machine. A red one is a
defect in the change.

A job runs nightly when it needs a saturated load loop, a 50k-row seed, a macOS
simulator, a ClamAV signature database, or a long enough clock that a pull
request cannot afford it. Those checks still catch regressions, just a day
later, and the trade is deliberate: a scanner or a capacity number should not
hold a merge.

The E2E suite breaks that pattern and is honest about it: it boots Docker inside
the job and it is the most expensive thing here, but it also catches things no
per-push gate can. It lives in its own file so the schedule, the `run-e2e` and
`run-e2e-sharded` labels and a manual dispatch are its triggers.

## Where the slow gates went

`ci.yml` used to carry `e2e`, `perf-smoke`, `perf-load` and `upgrade-matrix`
inline. All four are nightly now, except `e2e`, which has its own file. The
`api-conformance` job that booted a server split in two: the derived-spec and
SDK-snapshot comparison stayed per push (it reads a pinned fixture), and the
comparison against a running server became `api-live-conformance`.

Three of those nightly jobs came back to `ci.yml` on 2026-11-15, because the
argument for the split is cost and none of them was expensive for the reason the
split exists:

- **`api-live-conformance`** is now the last two steps of `rust-contract`, not a
  job. The test binary and the database are already there, so a separate job would
  rebuild both to ask the same question. It is the third golden layer, and the
  only one that can see a route served without being in the derived document.
- **`container-security`** (trivy config over `deploy/`) sits beside
  `container-lint`. The policy bundle costs about a minute, and a Dockerfile
  edited in a pull request deserves the answer a Dockerfile gets. Trivy does not
  read compose files. Pointed at one it reports `Detected config files num=0`.
  So `scripts/check-compose-hardening.mjs` covers those, and its `--self-test` is
  what stops it becoming a check that cannot fail. It reads compose with the
  `yaml` parser, which is why `container-security` installs the workspace.
- **`upgrade-matrix`** runs on every pull request that touches
  `crates/core-db/{migrations,src}/`, `crates/marula-core-cli/src/` or
  `fixtures/upgrades/`, and on every push to `main`. `upgrade-scope` computes
  that from a two-dot diff against the base branch. A push to `main` has no base
  and always runs, because a merge is exactly where the forward path from a
  shipped release can break.

What stays nightly needs a long clock rather than a changed diff: the perf
budgets and the 100k scale seed, the instrumented coverage rebuild, and clamd
waiting on a signature database.

## Asking for the E2E suite on a pull request

Add the `run-e2e` label. The job starts on the `labeled` event, so the same
label added twice does nothing and an unlabelled pull request is unchanged. It
is worth spending the minutes when a change touches a flow under `e2e/flows/`,
a theme pack, the router, or anything that only misbehaves with a real stack and
a real browser behind it. `run-e2e-sharded` is the same lever at four shards,
for a change broad enough that one job is the wrong shape.

The suite builds core-api and the worker in release and a Next standalone
bundle, so it is the most expensive thing this repository runs. Two facts are
worth knowing before reading a red run: `MARULA_EMBEDDING_TIER: minimal` is
mandatory (a 2-core runner is below the `standard` tier's floor and core-api
refuses to boot rather than under-provision), and the flake gate is strict on
first runs — a test that needed a retry beyond the budget fails the job rather
than absorbing it.

## Asking for the contract sweep or the mutation trend

Add the `run-contract` label to run Schemathesis against the stack the job
boots. The read-only stages run first, then the write and stateful stages,
because the label is the second key the script needs before it mutates
anything. Spend the minutes when a change touches `crates/core-api/src/routes/`
or the OpenAPI document. That is where a schema and a handler drift apart.

The diff-scoped mutation pass needs no label when the change reaches the
decision layer: a pull request touching `crates/core-domain/src/money.rs`,
`scheduling.rs`, `crates/core-billing/` or `crates/core-api/src/auth/` starts
it from the diff. It answers a different question from the sweep: not "does the
endpoint work" but "would a test fail if the endpoint changed by one
expression". The run copies the tree into a throwaway worktree, uses the pull
request's diff to choose which mutants to run, and reports survivors with a
file and line. It runs one mutant at a time: every mutant shares one
`CARGO_TARGET_DIR` and one test database, so concurrent jobs could relink a test
executable another job is about to run, and the suites that reset the schema
(`connector_conformance` drops `public`) would delete each other's fixtures —
either race records another mutant's verdict. It boots `gate-db.sh`, not the
demo stack: the tests create their own organization and run the migrations, so a
migrated Postgres and Valkey are enough, and the release build of core-api and
the worker is not paid for. Survivors do not fail the job. The nightly schedule
runs the same tool over the money, scheduling and billing crates without a
diff, one shard per night: the scope is about 604 mutants at roughly 129 seconds
each, and a shard of about 50 fits the 240-minute job clock with room for the
cold baseline build. The shard is picked from the UTC day number, so a full
sweep takes 12 nights; `mutants_shard` on a manual dispatch re-runs one slice out
of cycle. Each run appends one line to a trend file, marked `complete` or
`partial`: a run stopped by its clock still publishes the outcomes it had
already written, and a signal before the baseline writes no row because there is
no result to report. A manual dispatch with `mutants_full` runs that same scope
on demand, which is how the database-only path gets exercised without waiting
for a money or policy pull request.

`run-mutants` forces the pass on a pull request outside those paths.
`skip-mutants` is the explicit exception inside them, for a diff that is only
tests or comments and cannot produce a survivor worth measuring.

A shard is a contiguous slice of the sorted mutant list, not a sample of every
package, so one run says nothing about a package's score. Once a month, on the
first at 05:00 UTC, `mutants-floor` downloads the recent cycle of scheduled
artifacts and sums each package's outcomes across the twelve shards. It compares
the result with `.cargo/mutants-floors.json`: a package below its floor fails
the job and opens or updates a `Mutation floor below target` issue, and a green
cycle closes that issue. A floor is the measured baseline, and raising one is a
deliberate change argued with the cycle's numbers in the pull request. A package
marked `provisional` has not had a complete cycle since its floor was set.

A manual dispatch with `mutants_full` and `mutants_package` set to one package,
plus `mutants_shard=0/1`, runs that package in full instead of one slice of the
trend. That is how a package's floor is measured without waiting for a cycle:
`core-domain` fits the job clock, while the whole trend scope does not, which is
why the nightly splits it.

Neither label is required and neither check decides a merge. A red sweep is a
finding to triage, and a survivor is a test gap to record or close.

## The runner image is pinned on purpose

Every job that uses `rust-cache` runs on `ubuntu-24.04` (`rust`,
`rust-tests-core-api`, `rust-tests-rest`, `rust-contract`, `upgrade-matrix`,
`rls-coverage`, `schemathesis`, `mutants`), along with `installer-lint` and
`e2e`. The label moved to Ubuntu 26.04 on 2026-10-19 and was still serving
mixed builds of it: one run landed on `ubuntu26/20261111.82`, which came up with
no Ubuntu archive sources, so `apt-get update` fetched only the Microsoft
repository and every distro package failed as "Unable to locate". The same step
passed eighty minutes earlier on `ubuntu26/20261111.196`.

`rust` and `rust-tests-rest` no longer install distro packages: the GTK and
WebKit headers went with `installer` excluded, so `ci.yml` has no `apt-get
install` left. Per push, `installer-lint.yml` is the only workflow that installs
anything. `e2e` still pulls Playwright's browser dependencies, but only on its
schedule or the `run-e2e` label.

The cache-using jobs stay on 24.04 regardless of the archive question. A
`rust-cache` key carries the OS and architecture, not the distro, so a target
dir built on 26.04 would be restored on 24.04 and treated as fresh — a linker
or glibc mismatch waiting for the first run that needs it. Pinning the distro is
cheaper than discovering which image build a run landed on.

## Renaming a job can block every pull request

The `Main` ruleset requires status checks **by their exact display name**. A job
renamed in `ci.yml` does not move the requirement with it: the required context
stops reporting and every pull request waits on it forever, with no red check to
point at the cause.

That is what happened on 2026-11-16, when `rust-contract` gained `· live server`
at the end of its name. The pull request was blocked on a check that could never
run, while everything that did run was green.

Before renaming a job, read the required list:

```sh
gh api repos/MarulaHQ/marula-core/rulesets/26448788 \
  --jq '.rules[] | select(.type=="required_status_checks")
        | .parameters.required_status_checks[].context'
```

Either keep the name, or update the ruleset in the same change. The names in
that list are the contract. The job ids in `ci.yml` are not.

## A green workflow is not the same as a working one
These files were written and validated on a laptop. A workflow's behaviour is
proven by a run, and a run needs a push. Nothing in this repository's history
proves that `ci.yml` passes: the per-push commands were all executed locally
against the same commit, which is evidence about the commands and not about the
runner. The first push answers it.

`release-installer.yml` is in the same position, and further from a run: its
signing legs read secrets no pull request can see, so the signed path is only
exercised by a tag. Until a tag is cut, the unsigned path and the scripts are
what has been checked, and `docs/release.md` says which commands that was.
