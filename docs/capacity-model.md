# Capacity model

How many agents one instance serves, and how many instances a target user
count wants. The numbers come from measurements, the arithmetic is small, and
the knobs the plan touches are the deployment parameters from the descriptor.

## The anchor

`perf-harness journey` runs a realistic agent session over the ticket
workspace and reports what one instance sustains. The recorded anchor is the
knee of the 50k sweep in `docs/perf.md` §7, run against a release core-api on a
scratch Postgres:

| users | requests/s | p95 |
|---|---|---|
| 256 | 485 | 48ms |
| 384 | 695 | 93ms |
| 512 | 748 | 257ms (over budget) |

The knee is 384 concurrent sessions at 695 requests/second and 93ms p95, so the
anchor is **695 requests/second, 25.9ms p50, 500ms think-time**. The source run
is `internal/design/qa-p49-perf-journey/journey-50k-u384.json`.

## The arithmetic

Two lines. One instance holds

    users_per_instance = throughput_rps × (think_ms + p50_ms) / 1000

which is Little's law: a user occupies the box for its think-time plus the time
its request takes. On the anchor that is `695 × (500 + 25.9) / 1000`, about
**366 per instance**. A target user count then wants

    instances = ceil(target_users / users_per_instance)

## Sizing table

From the anchor, at the same 500ms think-time:

| target users | instances | Client connections |
|---|---|---|
| 250 | 1 | 54 |
| 500 | 2 | 108 |
| 1000 | 3 | 162 |
| 2000 | 6 | 324 |

Regenerate it, or size another point, with the calculator:

```sh
perf-harness capacity \
  --report internal/design/qa-p49-perf-journey/journey-50k-u384.json \
  --target-users 1000
```

## Connections

Each instance opens about 54 connections at the default pool ceilings:
core-api app 20 and reporting 8, worker 20 and delivery 5, and one direct LISTEN
connection. A single-node install dials Postgres directly, so Postgres sees all
54 per instance: one instance fits inside the default `max_connections` of 100,
and two need that ceiling raised or the `pooler` compose profile. With the
pooler on, PgBouncer runs in transaction mode between the pools and the database
and holds the server side at 15 per (database, user) pair, so 30 across the app
role and the owner role, and the default 100 stays clear at every instance count
in the table above. `docs/perf.md` §5 has the per-process table, and
`docs/reference/connection-pooling.md` has the settings that make the pooler
safe plus the measurements behind them. The pool ceilings are deployment
parameters. The descriptor names them.

## Isolating reporting

The reporting pool is the one cold pool that can be separated from the primary
without changing the hot path. Set `MARULA_REPORTING_DATABASE_URL` to a
read-only replica URL and core-api's reporting pool (8 connections per
instance) stops landing on the primary: a split instance then holds 20 app
connections plus 1 direct LISTEN on the primary, while the worker keeps its 20
app and 5 delivery connections. Report load therefore no longer competes with
ticket reads at the primary, and a replica can be scaled separately. Two costs
are explicit: the replica must carry the same migrations and `ops.v1_*` views,
and replication lag means an aggregate can trail the primary by a few seconds —
acceptable for dashboards and trend reports, not for a figure that must be
exact at the instant of a just-committed write, which belongs on the primary
(unset the URL). The reporting pool ceiling (`MARULA_REPORTING_POOL_MAX`) and
the descriptor's `MARULA_REPORTING_DATABASE_URL` parameter carry the choice.

## Where the knobs come from

The plan reads deployment parameters, not invented ones. `marula deploy
describe --json` (`docs/deploy-descriptor.md`) lists them with kinds and
defaults: the pool ceilings that set connections, the worker cadence that sets
idle load, and the `all-in-one` toggle that decides how many processes share an
instance. A consumer does not guess these. It reads them.

## The two measurements

- **Per-user request rate: measured.** The session holds 1.8 to 1.9
  requests/second per user while the box has headroom, falling toward 1.5 as it
  saturates. This was the first open assumption from the R1 capacity note.
- **Dataset penalty: measured.** On a quiet box, doubling the dataset to 100k
  leaves throughput and the median untouched and raises the session p95 by 1.13
  to 1.30 times (an exponent of about 0.2 to 0.4), concentrated in the board
  list. Since users-per-instance reads the median, it is unchanged between 50k
  and 100k. `docs/perf.md` §7 has the run and the raw reports are in
  `internal/design/qa-p49-100k-penalty/`.

## Limits

- The anchor is one machine under contention (a parallel lane's stack shared the
  box). Absolute throughput is hardware-bound. The shape is what travels.
- The model scales linearly with instances, which holds until Postgres saturates
  or the pooler becomes the bottleneck. With the pooler in front, the first
  ceiling is `max_db_connections` (40 in the shipped config) rather than each
  instance's pool arithmetic.
- The think-time is a model knob, not a measurement. Every quoted
  users-per-instance figure states it, because halving it halves the user count.
