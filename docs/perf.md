# Perf program — budgets, harness, baselines

> Established by the original perf-baseline work (test-infra only: no product
> code, no migrations). This is the Phase-4 perf program's anchor
> document: the budgets, the tooling that enforces them, and the measured
> baselines they were set against.

## 1. Budgets

| Budget | Target | Enforced by |
|---|---|---|
| Ticket list (primary reads) | **p95 < 150ms @ 50k tickets/org** | `perf-smoke` CI job (`.github/workflows/ci.yml`) via `measure::assert_budget` |
| Deep pagination, keyset (`cursor`, depth 40k) | same primary budget — keyset is in the budget since the 2026-09-16 keyset work | same smoke (the `deep_page_keyset40k` mix) |
| Search deep pagination, keyset (`cursor`, depth 40k) | same primary budget — set by the 2026-10-19 search-keyset work | same smoke (the `search_keyset40k` mix) |
| Search deep pagination, legacy `OFFSET 40000` | 400ms regression tripwire (not a product budget) | same smoke (the `search_deep_offset40k` mix) |
| Deep pagination, legacy `OFFSET 40000` | 400ms regression tripwire (not a product budget) | same smoke. See the finding below |
| HTTP capacity (saturated closed-loop) | p95 ≤ 150ms @ 50k, concurrency 8, keyset mix | `Nightly perf` job (`.github/workflows/nightly.yml`) via `perf-harness load --budget-ms` |
| Scale harness | 100k tickets/org, reproducible | `perf-harness seed/load` (nightly: measurement + 600ms tripwire, not gated) |

The primary budget covers every standard list shape: unfiltered page 1,
priority filter, assignee scope, client scope, and (since the keyset
cursor shipped) deep-page walks in the product shape. Legacy OFFSET
pagination stays measured and tracked with a tripwire, not
product-budgeted (finding F2: offset has no enforceable product budget
until clients migrate. The cursor is the budgeted path).

## 2. Tooling (`crates/perf-harness`)

Test-infra crate, AGPL, not part of the API surface. Four pieces:

- **Seed generator** (`perf-harness seed`): deletes + re-inserts the perf
  org in one transaction. Every measured entity gets a deterministic id
  (`md5('<tag>')::uuid`, computed in-database) so the same scale always
  reproduces the same dataset. Set-based `generate_series` inserts: 100k
  tickets + 150k custom-field values seed in ~12s. Distribution: priority
  10/20/60/10% (p1–p4), category 40/35/20/5% (closed/open/in_progress/
  waiting), 70% assigned round-robin, created_at spread over ~2 years,
  three ticket custom fields with values on ~50% of tickets.
- **Measurement** (`perf-harness measure`): runs the EXACT server-side
  path of `GET /api/tickets`
  (`tx.begin → set_org_and_user →
  core_db::tickets::list_tickets → custom_fields::list_values_many →
  commit`) through the `marula_app` pool under RLS, over five request
  mixes (page 1, priority p1, assignee, client, deep page), 5 warmups +
  40 timed runs, p50/p95/p99/max per mix, plus `EXPLAIN (ANALYZE,
  BUFFERS)` for the page-1 mix. Since the 2026-10-19 search-keyset work it also runs the search
  path (`search_page` / `search_page_after`) over three mixes (page 1, the
  legacy deep offset, and the keyset walk at the same depth) against one
  indexed row per seeded ticket. `perf-harness smoke` = seed + measure +
  budget assert (what CI runs).
- **HTTP load runner** (`perf-harness load`): logs the seeded harness user
  in through the real `POST /api/auth/login`, then drives
  `GET /api/tickets` with a deterministic request mix (xorshift-seeded,
  `--seed`, default 42): 60% page-1, 10% p1, 10% assignee, 10% client,
  10% deep page. Closed-loop workers (`--concurrency`, default 8),
  end-to-end latency (bearer auth, RLS tx, serialization, axum stack),
  JSON report, exit 1 over budget.
- **Multi-endpoint session** (`perf-harness journey`): the
  session-shaped workload a users-per-instance number needs. One shared
  login, then N virtual users each loop a deterministic mixed session over
  the ticket workspace (board list, open ticket, read thread, my-work, SLA,
  add comment, change status), reads ~80% and writes ~20%, with a
  `--think-ms` pause between steps. Per-endpoint p50/p95/p99/max plus the
  aggregate per-user rate and Little's-law users-per-instance figure. See §7.

### Running it

```sh
# CI perf smoke (also: .github/workflows/ci.yml `perf-smoke` job)
./scripts/perf-smoke.sh            # DATABASE_URL env or throwaway testcontainer

# Local baseline against a scratch DB (use a port outside the dev port range)
MARULA_TEST_DATABASE_URL=postgres://postgres@127.0.0.1:54399/marula_perf \
  perf-harness seed --tickets 50000
MARULA_TEST_DATABASE_URL=... perf-harness measure --budget-ms 150

# Scale leg: 100k tickets/org through the HTTP stack
MARULA_TEST_DATABASE_URL=... perf-harness seed --tickets 100000 --clients 1000 --users 25
DATABASE_URL=... BIND_ADDR=127.0.0.1:18080 core-api   # scratch port
perf-harness load --base-url http://127.0.0.1:18080 --duration 30s --concurrency 8 --budget-ms 150
```

The load runner resolves the deep-page keyset anchor by itself: one
untimed offset call at login captures the server's `x-next-cursor`
header, and the mix's 10% deep-page share then rides
`?limit=50&cursor=<that>` (falling back to the legacy offset URL against
a pre-keyset server — the runner stays usable across versions).

### Which build to measure

Budgets and baselines in this document are taken on a release build. That
build now strips symbols and runs thin LTO, which leaves timing unchanged and
profiling impossible: sampled frames come back as addresses. To read a
flamegraph, build the same optimised code with the symbol table kept.

```sh
cargo build --profile profiling -p core-api
```

The `profiling` profile inherits `release` and overrides `strip` alone, so the
two builds differ only in that table. Profile with `profiling`, and report
budgets from `release`.

## 3. Measured baselines (2026-09-13, first measurement)

Environment: local dev machine (Apple Silicon, macOS), Postgres 17
(pgvector image parity), release build, warm planner/pool cache, seeded
perf org, RLS-scoped `marula_app` traffic. 5 warmups + 40 timed runs
per mix.

### SQL path @ 50k tickets/org — the budget dataset (all PASS)

| Mix | p50 | p95 | p99 | max |
|---|---|---|---|---|
| page1_default | 26.7ms | **29.9ms** | 39.6ms | 39.6ms |
| priority_p1 | 10.9ms | 11.4ms | 11.6ms | 11.6ms |
| assignee_mine | 8.6ms | 8.9ms | 9.0ms | 9.0ms |
| client_scoped | 7.2ms | 8.1ms | 8.3ms | 8.3ms |
| deep_page_offset40k | 124.9ms | 147.6ms | 204.0ms | 204.0ms |

Headroom at 50k: ~5× on the primary mix (29.9ms vs 150ms).

### SQL path @ 100k tickets/org

| Mix | p50 | p95 | max |
|---|---|---|---|
| page1_default | 23.3ms | 24.0ms | 25.3ms |
| deep_page_offset40k | 95.9ms | 108.0ms | 214.2ms |

Primary reads are flat in dataset size (they never scan past the first
page). Only OFFSET pagination grows.

### HTTP end-to-end @ 50k (core-api, 30s load runs)

| Concurrency | Throughput | p50 | p95 | p99 | max |
|---|---|---|---|---|---|
| 1 (no queueing) | 33 rps | 18.4ms | **117.1ms** | 143.9ms | — |
| 8 (saturated, closed-loop) | 138 rps | 34.9ms | **217.9ms** | 336.3ms | 610ms |

### HTTP end-to-end @ 100k tickets/org (30s, concurrency 8)

| Throughput | p50 | p95 | p99 | max |
|---|---|---|---|---|
| 74 rps | 55.0ms | **528.8ms** | 686.1ms | 930.3ms |

### After keyset pagination (2026-09-16)

Same environment, same 50k fixture, release build. The keyset mix
(`deep_page_keyset40k`) resumes at depth 40k from a real cursor. The
legacy offset mix is unchanged.

| Mix | p50 | p95 |
|---|---|---|
| page1_default | 29.0ms | 30.9ms |
| deep_page_offset40k (unchanged legacy) | 157.4ms | 173.0ms |
| **deep_page_keyset40k** | **24.2ms** | **25.6ms** |

Keyset deep pages are ~6× cheaper than offset at depth 40k and sit flat
at the page-1 cost — the O(offset) scan is gone. HTTP end-to-end @ 50k
with the keyset deep-page mix in place of the offset leg:

| Concurrency | Throughput | p50 | p95 | p99 | max |
|---|---|---|---|---|---|
| 1 | 42 rps | 29.2ms | **31.2ms** | 36.1ms | 212ms |
| 4 | 170 rps | 29.0ms | **32.2ms** | 36.6ms | 123ms |
| 8 (saturated) | 259 rps | 32.2ms | **49.2ms** | 64.9ms | 184ms |

### Search after keyset (2026-10-19)

Same 50k fixture (one indexed row per ticket, `network` in every title so a
deep page is a real deep page), release build, five warmups and forty timed
runs per mix. Search had the ticket list's old shape: `LIMIT/OFFSET` plus a
full-predicate `COUNT(*)`. It now walks a cursor and counts a bounded floor.

| Mix | p50 | p95 |
|---|---|---|
| search_page1 | 35.1ms | 39.8ms |
| search_deep_offset40k (unchanged legacy) | 54.8ms | 57.8ms |
| **search_keyset40k** | **16.6ms** | **23.0ms** |

A deep search page is 2.5× cheaper than offset at the same depth, and it
lands below the first page: the anchor predicate prunes by score before the
sort, so a cursor page orders roughly a quarter of the corpus instead of all
of it. Page 1 is the most expensive search shape at 39.8ms p95, because every
matching row is scored and ordered — that is the cost of relevance ranking,
not pagination.

The exact count is gone with it: `total` is now a floor capped at 1,000 with
`total_capped` saying so, which bounds the count query at 1,001 rows for
`search` instead of scanning the predicate a second time.

In the same run the ticket mixes held their previous numbers (page 1 at
34.4ms p95, legacy offset at 135.1ms, keyset at 26.8ms), which is the
the control: that change touched search only.

## 4. Findings (measure-first output)

- **F1 — Budget holds at the read layer.** The server-side ticket-list
  query path is well under 150ms p95 at 50k (≈30ms) and flat at 100k.
  The budget is realistic.
- **F2 — OFFSET pagination was the scaling debt. FIXED by keyset.**
  Deep pages cost O(offset) rows scanned + sorted (measured 148–237ms
  p95 @50k). The 2026-09-16 keyset work shipped keyset/cursor pagination: the
  opaque `cursor` query param resumes the ranked list
  `(priority rank, due_at NULLS LAST, created_at, id)` strictly after
  the anchor row and pages at page-1 cost (`deep_page_keyset40k`
  25.6ms p95 @50k vs 173.0ms legacy offset in the same environment).
  The offset tripwire stays for regression coverage of legacy clients. The product budget now applies to the keyset mix (enforceable —
  see §5). Legacy behavior is unchanged for callers that don't pass
  `cursor`.
- **F3 — Saturated closed-loop overshoot (RESOLVED twice over).** The
  218ms p95 @50k measured in the baseline was NOT pure queueing: after
  the keyset mix replaced the offset deep-page leg, the same
  saturation point runs at 49.2ms p95 / 259 rps. The remainder is the
  genuinely capacity-shaped cost (queueing + serialization) and it
  holds under the 150ms HTTP budget. See §5 for the capacity decision.
- **F3a — per-request HTTP overhead ≈ 6–8ms** (auth + JSON + stack):
  p50 18.4ms HTTP vs ≈10ms SQL for page 1. Bounded, not urgent.
- **F4 — Plan shape @50k. Candidate index measured, DELIBERATELY NOT
  SHIPPED.** RLS one-time-filter + seed scan + top-N heapsort over the
  org's tickets (EXPLAIN captured in every `measure` run). The
  candidate index (an expression index on
  `(org_id, (CASE priority…), due_at NULLS LAST, created_at, id)`)
  was built on the seeded 50k fixture and measured: it drops the page-1
  execution to **0.66ms** (~45× faster, planner goes straight to an
  ordered index scan, no sort, no seed scan). Decision, per the
  measure-first rule ("only act when page-1 p95 heads toward budget"):
  **not shipped** — page-1 p95 is ~31ms @50k (4–5× headroom) and the
  keyset cursor already removed the deep-page scaling term, so the
  budget pressure that would justify a new index + its write-path tax
  does not exist today. Revisit when page-1 p95 exceeds ~2/3 budget OR
  whenever the SQL sort plan regresses. The full measured recipe is in
  [`docs/site/reference/db-observability.md`](site/reference/db-observability.md),
  and the same index can now be tried without building it, with `hypopg`.

  That trigger is instrumented now, so it fires on evidence instead of
  recollection. `marula.db.page1_p95` carries the measured p95 against the
  150ms budget and `marula.db.page1_sort_index_scan` carries the plan shape
  as a boolean: 1 when the ORDER BY is served by an ordered index scan, 0
  when the planner materializes the sort, which is the shape measured
  above. Both come from the worker's `capacity_watch` sampler, which times
  the harness's page-1 statement on the install's largest org and reads
  its plan through `ops.explain_plan`. Two rules read them: the latency arm
  fires at **100ms, exactly two thirds of the budget**, and the plan arm is
  opt-in, because 0 is the baseline recorded above and is not a defect
  until the index ships. See
  `deploy/observability/runbooks/capacity-trigger.md`.

## 5. HTTP capacity decision

The saturated closed-loop point is **concurrency 8** — 8 back-to-back
workers sharing one bearer token, the documented reproducing
configuration (`perf-harness load --seed 42`). Measured after the keyset
fix: p95 49.2ms, 259 rps @50k — **the 150ms product budget holds at
saturation with ~3× headroom**. The pre-keyset 218ms reading was the
offset deep-page leg, not queueing capacity.

**Pool sizing / connection count (explicit; corrected 2026-10-17 by the
pool-knobs work, resolved 2026-10-21 with the PgBouncer profile).**
A default stack, by process, opens:

| Process | Pool | Ceiling | Env knob |
| --- | --- | --- | --- |
| core-api | app | 20 | `MARULA_DB_POOL_MAX` |
| core-api | reporting (RLS role) | 8 | `MARULA_REPORTING_POOL_MAX` |
| core-api | LISTEN (event trail + presence NOTIFY) | 1, direct | `MARULA_LISTEN_DATABASE_URL` |
| worker | app (owner role) | 20 | `MARULA_DB_POOL_MAX` |
| worker | delivery reporting | 5 | `DELIVERY_POOL_MAX` |

Summed across the five pools in the table, that is **54 database connections
per instance**, and PgBouncer holds the server side at **15 per (database,
user) pair**: 30 across the app role and the owner role, however many
instances are added. The arithmetic that forced this:
71 per instance meant a second instance asked for 142 against Postgres's default
`max_connections = 100`, so the pool ceiling was the first limit hit, not the
last.

Two of those numbers moved with the PgBouncer profile, and each has its own reason.
`MARULA_REPORTING_POOL_MAX` was 25, a quarter of the budget spent on reports, a
surface a user opens occasionally; the hot path saturates at concurrency 8, so
the reporting ceiling is 8. The LISTEN connection is dialled directly at
`MARULA_LISTEN_DATABASE_URL` because a subscription cannot survive a connection
the pooler hands to the next client. `docs/reference/connection-pooling.md`
carries the measurements, including the two settings a transaction pooler needs
(`server_reset_query = DISCARD ALL` after every transaction, and the statement
cache off) and the cross-tenant probe that verifies RLS still holds through it.

Every production ceiling has been an env knob since the pool-knobs work; a present-but-invalid
value (0, non-numeric, or above 1024) refuses boot rather than silently
reverting to the default, because a wrong pool size is a capacity incident and
not a cosmetic one. `MARULA_DB_STATEMENT_CACHE` takes 0 through 4096: the unpooled default is 64
and a deployment behind a transaction pooler overrides it to 0. Acquire
timeouts are 10s (app) / 30s (reporting). Saturation at c8 keeps the queue in
the axum worker pool, never in the pool acquire path.

**Enforcement:** the nightly `Nightly perf` workflow gates the c8 @50k
run at 150ms (`--budget-ms 150`) and surfaces the JSON report as a step
summary + artifact. The 100k scale leg is measured on a 600ms
order-of-magnitude tripwire (capacity observation, not budget).

## 6. CI contract

- `perf-smoke` job runs `scripts/perf-smoke.sh` on the night schedule: seeds
  50k, measures (page-1, priority, assignee, client, keyset deep-page,
  legacy offset mixes), asserts. The SQL gate covers every shape the
  budget covers — including the keyset deep page since the cursor
  shipped. The test is env-gated (`MARULA_PERF_SMOKE=1`) so the plain
  `cargo test --workspace` sweep skips it (fast sweeps).
- `Nightly perf` (`.github/workflows/nightly.yml`, cron 05:30 UTC
  + workflow_dispatch): gates the saturated HTTP capacity point
  (`perf-harness load --concurrency 8 --budget-ms 150` @50k through the
  release-built core-api, connected as `marula_app` so RLS is in the
  path) and measures the 100k scale leg on a 600ms tripwire (not gated).
  Results surface as a step summary + `nightly-load-report` /
  `nightly-scale-report` artifacts. A red nightly is investigated in the
  next session, never shrugged off.
  - A later repair fixed this definition before any re-enable: the
    `perf-load-budget` `services:` block was indented one level too deep
    (the file had never parsed), both Boot steps omitted the explicit
    `JWT_SECRET` / `MARULA_SECRET_KEY` that fail-closed core-api
    has required since the external-audit hardening (2026-09-22), and both inherited the superuser
    `DATABASE_URL` (RLS bypassed) instead of the app role.
  - The gate-restore work enabled the schedule and moved
    `perf-smoke` here from the per-push set: a p95 budget is a trend, and a
    saturated load loop has no place in a merge gate.
- Budget overrides are for local triage only: `PERF_SMOKE_BUDGET_MS` /
  `PERF_SMOKE_DEEP_PAGE_BUDGET_MS` (via `measure::assert_budget`
  constants). A CI failure is investigated, never shrugged off.
- No PG port claims: the smoke uses the CI service DB (5432) or a
  testcontainer on a random host port. Local runs use a scratch port
  outside the dev port range (e.g. 54399).

## 7. Sizing method: users per instance (the `perf-harness journey` sweep)

The single-endpoint runner answers "how fast is the board list". A
users-per-instance number needs a session, so `perf-harness journey` drives
the multi-endpoint agent workload described in §2.

```sh
MARULA_TEST_DATABASE_URL=... perf-harness seed --tickets 50000
DATABASE_URL=... BIND_ADDR=127.0.0.1:18080 core-api &
perf-harness journey --base-url http://127.0.0.1:18080 \
  --users 16 --think-ms 500 --duration 30s --tickets 50000 --label 50k \
  --budget-ms 150 --out journey-50k.json
```

The run exits non-zero when any endpoint rejects more than 1% of requests or
when aggregate p95 crosses the budget.

The report carries per-endpoint latency and two aggregate numbers the
capacity model multiplies:

- `req_per_user_rps` = throughput / users. This is the per-user request rate
  at the chosen think-time, the open assumption from the R1 capacity note.
- `users_per_instance` = throughput x (think_ms + p50) / 1000. Little's law:
  the users one instance holds at the measured pace.

`--users` is the closed-loop client count. Raising it raises throughput until
the box saturates; the largest run whose p95 still clears the budget is the
ceiling, and its `users_per_instance` is the number to quote. `--think-ms` is
the knob that turns throughput into a user count, so it is always stated
beside the number.

The **dataset-penalty exponent** (the second open assumption) comes from the
same command at two scales. Run it at 50k and 100k and read the ratio, with
`--label` recording the scale. A power law over a doubling gives
`log(p95_100k / p95_50k) / log(2)`. Say which mix grew: page-1 reads are flat
in dataset size (§3), so a rise is the write or deep-read legs.

### Measured (2026-10-17)

Apple Silicon dev box, release core-api, scratch Postgres (e2e-stack), the perf
org freshly seeded @50k, think 500ms, 30s per run, 0 errors in every run. The
e2e stack of a parallel build was up during the window, so absolute throughput
is contention-bound. The sweep is internally consistent: each point's
`users_per_instance` reconstructs its own `users`, which is what a closed loop
at that pace should do.

| users | rps | p50 | p95 | p99 | req/user | users/inst | budget |
|---|---|---|---|---|---|---|---|
| 16 | 30.9 | 13.0 | 47.2 | 55.5 | 1.93 | 15.9 | OK |
| 64 | 123.7 | 15.0 | 50.8 | 66.0 | 1.93 | 63.7 | OK |
| 256 | 485.0 | 8.9 | 48.2 | 163.7 | 1.89 | 246.8 | OK |
| 384 | 695.3 | 25.9 | 93.2 | 294.8 | 1.81 | 365.7 | OK |
| 512 | 747.8 | 148.1 | 257.4 | 442.8 | 1.46 | 484.7 | OVER |

The knee sits between 384 sessions (695 rps, 93ms p95) and 512 (257ms p95,
over). So on this box **one instance holds ~384 concurrent mixed sessions at
p95 ≤ 150ms**, and the per-user rate is 1.8-1.9 rps while the box has
headroom, falling toward 1.5 as it saturates.

The **dataset-penalty exponent was then measured on a quiet box**, in a
follow-up with no other stack running. Same procedure, one stack at a time, a
fresh seed and a 25s settle per scale, the two sub-saturation concurrencies,
and a second 50k pass to prove the box held steady across the session. The two
50k passes agreed within noise, so the cross-scale comparison is trustworthy:

| concurrency | scale | rps | p50 | p95 |
|---|---|---|---|---|
| 32 | 50k | 60.8 | 20.8 | 51.3 |
| 32 | 100k | 61.0 | 19.9 | 58.2 |
| 64 | 50k | 121.8 | 21.8 | 53.3 |
| 64 | 100k | 121.6 | 20.9 | 69.3 |

Throughput is unchanged and the median is unchanged. The penalty is in the
tail: p95 rises 1.13 to 1.30 times, an exponent of about 0.2 to 0.4 over the
doubling, and the growth is the `list_board` leg (p95 56.8ms to 68.0ms at
concurrency 32, 61.1ms to 92.4ms at 64). The other endpoints stay flat. So at
this scale the dataset cost is sub-linear and lives in the tail, and the
Little's-law users-per-instance figure, which reads the median, is
dataset-insensitive between 50k and 100k. The method and the raw reports are in
`internal/design/qa-p49-100k-penalty/`.

The full model, with the sizing table, the calculator and the limits, is
`docs/capacity-model.md`.

## 8. Reporting a change

A pull request that carries the `perf` label reports what it changed, in numbers, in its description. The check is `node scripts/check-measurement.mjs`, and it reads the `## Measurement` section of the pull request template.

```
## Measurement
Fixture: perf-harness seed --tickets 50000 --clients 1000 --users 25
Host: <machine>, release build, 5 warmups and 40 timed runs

| Metric | Before | After | Change | Command |
|---|---|---|---|---|
| bytes, ticket list | 412 KB | 61 KB | -85% | curl -w '%{size_download}' |
```

Four rules make the table mean something:

- **"Before" is measured, not remembered.** Run the same command against the merge base on the same host. A number copied from an older report answers a different question.
- **The command is a column.** If a reviewer cannot rerun it, the row is a claim rather than evidence.
- **Raw output goes in a `<details>` block.** The harness JSON is what lets a reviewer check the arithmetic.
- **A missed target is reported with its reason and its follow-up.** Silence reads as a pass.

The check verifies presence and shape. It does not judge whether a delta is plausible, and it does not replace the nightly trend.

### Where the numbers come from

| Question | Command |
|---|---|
| Is the SQL path faster? | `perf-harness measure --budget-ms 150` |
| Is a session faster? | `perf-harness journey --users 64 --think-ms 500` |
| Is saturation better? | `perf-harness load --concurrency 8` |
| Is the payload smaller? | `curl -s -o /dev/null -w '%{size_download}'`, and `marula.http.response_bytes` |
| How many requests does a page make? | a Playwright network count |
| Did the bundle grow? | `pnpm --filter @marula-core/web perf:budget` |

### Response bytes

`marula.http.response_bytes` is a histogram of response body size by route template, method, status and direction. `direction=representation` is what the handler produced. `direction=wire` is what left the process after content encoding, and it is recorded once compression is in the path. The counter `marula.http.response_bytes.total` carries the same series summed, for a panel that wants a total rather than a distribution.

Both are `Experimental` in the observability contract until a release of history exists.

### Baseline

Recorded against the 50k fixture on a release build, with `perf-harness bytes`. Identity is the default; the encoded columns use the same command with one flag, on the same build, so the before and after differ only by content encoding.

```
perf-harness bytes --base-url http://127.0.0.1:18080
perf-harness bytes --base-url http://127.0.0.1:18080 --accept-encoding 'zstd, gzip'
perf-harness bytes --base-url http://127.0.0.1:18080 --accept-encoding gzip
```

| Route | Identity (before) | zstd wire | gzip wire | Change (zstd) |
|---|---|---|---|---|
| `GET /api/v1/tickets?limit=50` | 59,772 | 6,966 | 7,625 | -88.3% |
| `GET /api/v1/tickets/{id}` | 1,195 | 650 | 646 | -45.6% |
| `GET /api/v1/search?q=network&limit=20` | 5,668 | 1,439 | 1,462 | -74.6% |
| `GET /api/v1/boards/nav` | 193 | 163 | 169 | -15.5% |
| `GET /api/v1/clients` | 236,894 | 24,531 | 25,886 | -89.6% |
| `GET /openapi.json` | 1,906,590 | 330,648 | 336,181 | -82.7% |

The target was 5× smaller on JSON bodies over 4 KB. The ticket list (8.6×), client directory (9.7×) and OpenAPI document (5.8×) clear it. Search lands at 3.9×: its rows are short and repetitive enough that the encoder does less with them. The two routes under 4 KB save little because the frame overhead is a larger share of the body.

The client directory is still the number to watch. It is fetched whole to name the clients on a ticket page, and it is larger than everything else a workspace surface reads put together. Compression makes that cost smaller on the wire; it does not make the read smaller, which is a query-shape question rather than a transport one.

### The index no query read

`0265_drop_unused_tickets_title_fts--breaking.sql` drops a GIN index that migration 0004 created over `to_tsvector(title || body)`. Search reads `search_index.tsv`, so the index served no query and paid maintenance on every ticket write.

On the 50k fixture the index had `idx_scan = 0` and occupied 11 MB. Two thousand body updates, after 200 warmup updates, ran in 80.1 ms with the index and 60.6 ms without it, a 24% reduction. Page-1's plan is unchanged either way: a sequential scan, a top-N sort, and a limit. The change is write amplification and storage, not read latency.

### Batch SLA reads and the workspace bootstrap

Measured on 2026-12-21 on the Apple Silicon dev box against a release
`core-api` booted by `scripts/e2e-stack.sh`. The ledger request count uses
the seeded demo org; the route sizes, SLA timing and session run use the 50k
fixture (`perf-harness seed --tickets 50000 --clients 1000 --users 25`).

Opening `/tickets` in Chromium drew 71 `/api/v1` GETs (50 of them per-ticket
SLA reads) and 131,591 bytes of response bodies. With the workspace snapshot
and batched SLA read the same page drew 3 GETs (bootstrap, ticket list, SLA
batch) and 24,159 bytes, a 95.8% cut in requests and an 81.6% cut in bodies.

| Metric | Before | After | Change | Command |
|---|---|---|---|---|
| ledger cold-load requests | 71 | 3 | -95.8% | Playwright `page.on("request")` count |
| ledger cold-load response bytes | 131,591 B | 24,159 B | -81.6% | Playwright response bodies |
| 50 SLA reads (50k fixture) | 50 requests, 745.5 ms | 1 request, 5.0 ms | 50x fewer requests | `curl /api/v1/tickets/{id}/sla` vs `/api/v1/tickets/sla?ids=` |
| ticket list, 50 rows | 59,772 B | 28,618 B | -52.1% | `curl /api/v1/tickets?limit=50` vs `fields=summary` |
| workspace bootstrap | — | 22,444 B | new route | `curl /api/v1/workspace/bootstrap` |

The batch SLA query is one SQL statement over `tickets LEFT JOIN
ticket_sla_state` with `t.id = ANY($2)`: `EXPLAIN (ANALYZE, BUFFERS)` at 50
ids plans in 0.72 ms and executes in 0.49 ms, with a bitmap index scan on
`tickets_pkey` and 152 shared buffer hits. The single-ticket route remains
for the workbench and portal.

The workspace bootstrap answers a second load with `304` and an empty body
when `If-None-Match` matches its weak `ETag`; the revision moves on profile
patches and on outbox-writing mutations such as ticket creation.

### Guardrail

The session harness (`--users 16 --think-ms 500 --duration 30s`) on the 50k
fixture after the batch SLA and bootstrap changes completed 912 requests
with 0 errors: p50 17.3 ms, p95 52.1 ms, p99 66.7 ms, within the 150 ms
budget (30.4 rps, 1.9 req/user/s). The earlier compression guardrail run
recorded p95 55.9 ms cold, then 50.7 ms and 50.3 ms warm, with zero errors
and a 150 ms budget. The §7 reference at the same concurrency is 47.2 ms p95, so the warm figure is 6.6% above a baseline measured on 2026-10-17. That reference was taken months earlier on a different build, and the comparison cannot separate this change from host and build drift: the cause of the 3.1 ms gap is unverified. The session client sends no `Accept-Encoding`, so nothing in this run was encoded, though every request still crosses the added middleware. Follow-up: run the §7 sweep twice on one box with one build, once with the compression layer removed, so the runs differ only by the change.

### The client directory cache and the dashboard snapshot

Measured 2026-12-22. The request counts come from the integration tests
below, which mock the API and count recorded calls; the byte and latency
columns are not claimed here because the Playwright stack walk and the 50k
fixture run need the heavy local stack and were left to the CI gate in this
pass. Follow-up: record the browser transfer sizes for `/tickets` → a
ticket → `/tickets` and the snapshot p50/p95 for 1, 4 and 8 widgets with
`perf-harness` on the 50k fixture before the next release cut.

| Metric | Before | After | Change | Command |
|---|---|---|---|---|
| repeat navigation directory reads (`org/users`, `tags`) | 1 per surface per navigation | 0 after first load | cached | `pnpm --filter @marula-core/web exec vitest run tests/lib/query-cache.test.ts` |
| concurrent directory reads of one key | 2 requests | 1 shared request | deduped | same test, first case |
| dashboard widget requests, 4 default widgets | 4 (`/reports/{kind}`) | 1 (`/dashboards/me/snapshot`) | -75% | `pnpm --filter @marula-core/web exec vitest run tests/app/dashboards-page.test.tsx` |
| snapshot repeat load | 200 with body | 304, empty body | revalidation | `cargo test -p core-api --test reports_flow dashboard_snapshot` |

The cache lives in `apps/web/lib/query-cache.ts` and `lib/directory-cache.ts`.
It covers the caller-independent reads (`org/users`, `tags`); `clients`,
`boards/nav` and `stock-items` stay uncached because their answers depend on
the caller's permissions (issue 315). Entries are keyed by path plus normalised
query, successful reads only, with a 30 s TTL backstop matching the server
reference cache. `user.*` (plus `role.*`/`directory_group.*`), `tag.*` and
`ticket.tags_changed` events invalidate the matching family on the instant
stream; invalidation detaches pending reads and a cache clear advances a
generation so an older response cannot repopulate the next session. Failed
reads expose `{ error }` and are not cached. The snapshot route
(`GET /api/v1/dashboards/{id}/snapshot`) resolves `me` from the user's saved
arrangement or a preset id, binds org and user on one reporting-pool
transaction, runs each widget sequentially inside it (capped at 16 widgets
and 100 rows per widget), and returns a weak ETag over the body.


### Statement cache, queue wakeup, and the edge/reporting hop

Measured 2026-12-22. These are configuration and interval changes; the local
heavy stack and the 50k journey were not run in this pass because the shared
build target is removed and CI owns the gates. The before/after rows below are
from the code and existing measurements; the 50k journey delta for the
statement cache and the six-tab connection count are follow-ups on the
reference host.

| Metric | Before | After | Change | Command |
|---|---|---|---|---|
| idle job-queue passes/min per worker | 120 (`QUEUE_IDLE_MS=500`) | 12 (`QUEUE_IDLE_MS=5000`) | -90% | `QUEUE_IDLE_MS` default; `pg_stat_statements` on a quiet stack over ten minutes |
| primary report connections per split API instance | 29 (20 app + 8 reporting + 1 LISTEN) | 21 when `MARULA_REPORTING_DATABASE_URL` is set | -8 per instance | `pg_stat_activity` / `docs/capacity-model.md` |
| prepared-statement parse/plan per statement unpooled | re-parsed every statement | cached (64 per connection) | ~0.15 ms/statement measured in `docs/reference/connection-pooling.md` | `perf-harness journey --users 64 --think-ms 500` |
| edge→core-api upstream connections, six tabs | up to six HTTP/1.1 connections | fewer than six over h2c | multiplexed | `deploy/edge/README.md` manual netstat check |

The statement-cache trade is the one measured in
`docs/reference/connection-pooling.md`: 628 tps cached against 572 tps uncached
at four clients (6.37 ms vs 6.99 ms average), about 0.15 ms per statement. The
pooled profile keeps 0 and the guardrail is the cross-tenant probe in that
document. Follow-up: run `perf-harness journey --users 64 --think-ms 500` on the
single-node shape with the cache off and on, and record the p50/p95 delta here
(or the noise finding if it is inside noise).

### Test binary consolidation (Wave 5, #323)

Measured 2026-12-23 on the Apple Silicon dev box. Both runs used a fresh empty
`CARGO_TARGET_DIR` and built every integration target reported by
`node scripts/check-test-targets.mjs --list`, cold:

```sh
/usr/bin/time -p env CARGO_TARGET_DIR=<empty> SQLX_OFFLINE=true \
  cargo test -p core-api $(node scripts/check-test-targets.mjs --list | sed 's/^/--test /') \
  --no-run --message-format=json
```

Baseline is `origin/main` at 45 integration targets; after is the Wave 5
consolidation at 32. Executable sizes are summed from the `--message-format=json`
artifacts; target-dir size is `du -sm` on the fresh target directory.

| Metric | Before | After | Change | Command |
|---|---|---|---|---|
| integration targets | 45 | 32 | -13 (-28.9%) | `node scripts/check-test-targets.mjs --list \| wc -l` |
| cold test build wall time | 332 s | 285 s | -14.2% | `/usr/bin/time -p cargo test -p core-api ... --no-run` |
| test executables, total | 13,905.4 MiB | 10,374.6 MiB | -3,530.9 MiB (-25.4%) | sum executable sizes from JSON artifacts |
| fresh target dir on disk | 18,151 MiB | 14,523 MiB | -3,628 MiB (-20.0%) | `du -sm <target>` |

Per consolidated group (executable MiB, old standalone targets → new target):

| Group | Targets | Before | After | Change |
|---|---|---|---|---|
| `contracts` | 4 → 1 | 63.2 | 48.6 | -14.6 (-23.1%) |
| `auth_bounds` | 4 → 1 | 1,406.5 | 352.5 | -1,054.0 (-74.9%) |
| `serial_flows` | 2 → 1 | 706.5 | 354.4 | -352.1 (-49.8%) |
| `runtime_flows` | 6 → 1 | 2,114.4 | 355.4 | -1,759.0 (-83.2%) |
| `http_flows` + `authz_matrix` | 2 → 1 | 703.9 | 352.7 | -351.2 (-49.9%) |

The 14 remaining standalone targets keep their own binary because six reset the
schema once per process and eight need process-global env/config or the shared
realtime hub; their sizes are unchanged. `scripts/p13-test.sh --print-plan
--batch 12 -p core-api` now plans three chunks over the 32 targets. CI wall
time is compared on the PR run against main baseline run 51095106460
(`core-api` shards 564 s and 502 s on 45 targets).
