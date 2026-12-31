# Analytics metric definitions

> **Status:** Authoritative definitions · issue #423 · ADR 0040
> **Audience:** report authors, BI users and engineers reading the analytics marts

This page defines the shared metrics once. The marts implement them as
versioned `ops.v1_*` views. The in-app reports and the dataset manifest
reference these names rather than re-deriving the rules.

## Currency and rounding

- All money is stored and returned in **integer minor units** (cents, pence,
  …) with an ISO 4217 currency code. No metric stores a float amount.
- **Original currency** is the document or contract currency. **Base currency**
  is the organization's `orgs.base_currency`. Never sum original amounts from
  different currencies and call the result a total.
- A foreign-currency fact converts only through an **immutable FX snapshot**
  locked when the fact was written (`fx_rate_used`, `fx_rate_date`,
  `fx_source`, and the stored base amount). Reports never re-convert a
  historical row on read.
- A fact with a foreign currency and no snapshot is **`unconverted`**: its
  base amount is `NULL`, its `fx_status` is `unconverted`, and consumers
  surface its count instead of treating it as zero or guessing a rate.
- FX conversion uses `fx_half_even_div` (half-even to integer minor units).
  Labour cost preserves the existing per-entry half-up cent rule
  `(minutes * rate + 30) / 60` from `core-billing` and migration 0188, so a
  costed hour on a report and a priced hour on an invoice agree to the cent.

## Time buckets

- **Money and profitability** bucket by **UTC calendar day**: invoice
  `issued_at` (a date), credit-note `created_at` converted to UTC date,
  payment `received_at` converted to UTC date, and time-entry `day_utc`.
- **Utilisation** buckets by the user's **local calendar day** in their IANA
  timezone (`users.timezone`, falling back to UTC when blank/invalid).
  Availability intervals are resolved to absolute time before union,
  exclusion and clipping, so a 23-hour spring-forward day or 25-hour
  fall-back day reports the real available minutes. A calendar day is never
  forced to 24 hours.
- Recurring-revenue facts carry the UTC `version_effective_on` date and the
  contract term (`contract_effective_from` / `contract_effective_until`)
  separately.

## Utilisation

| Metric | Definition |
|---|---|
| `expected_minutes` | Available working minutes for one user's local day: the union of availability windows effective on that weekday minus time-off exclusions. Overlapping windows merge, and exclusions subtract. |
| `availability_status` | `available` (calendar exists and timezone is valid), `no_calendar` (no availability windows), or `timezone_missing` (blank/invalid timezone). The latter two carry `expected_minutes = 0` and are never treated as fully available. |
| `logged_minutes` | Sum of minutes on time entries starting in the bucket, billable or not, approved or not. Approval filtering is not applied: work costs and effort are facts when logged. |
| `billable_minutes` | Logged minutes whose entry has `billable = true`. |
| `non_billable_minutes` | Logged minutes whose entry has `billable = false`. |
| `service_type` | The organization's time-category slug when `time_entries.work_type` matches a category. Otherwise the raw legacy work type is used. Blank or null becomes the named `uncategorized` bucket. |
| `team_membership` | Current scheduling-group membership from `scheduling_groups` / `scheduling_group_members`. A person in two groups appears once per group, so aggregation across groups can double count. |

Utilisation percent is `100.0 * billable_minutes / expected_minutes` for rows
with `availability_status = 'available'` and positive expected minutes (the
raw ratio is `billable_minutes / expected_minutes`). Keep logged, billable,
non-billable and expected minutes alongside it so a low percentage is
explainable.

## Revenue

- **Revenue** is issued and paid invoices minus issued credit notes.
  `draft` invoices are not revenue yet and `void` documents never were.
- Invoice revenue is positive, dated by `issued_at`. Credit notes are
  negative, dated by the UTC date of `created_at`, and included only when
  `status = 'issued'`.
- Base amount: a base-currency document uses its document total. A foreign
  invoice or credit note uses its own locked `base_total_minor` snapshot (or
  `fx_rate_used` when present). A foreign credit note without its own snapshot
  is `unconverted`. It never borrows the issuing invoice's rate.
- Revenue facts also carry a `service_type` bucket for grouping: invoice-line
  `kind` when the invoice has one distinct line kind, `mixed` when it has
  several, `unclassified` when it has none, and `credit` for credit notes.
- Payments are separate positive money events in `v1_invoice_payment_facts`.
  they are not revenue and do not replace the invoice/credit revenue rule.

## Cost and margin

- **Labour cost** is time-entry minutes at the resolved hourly rate: the
  user's `cost_rate_minor` if set, otherwise `orgs.default_cost_rate_minor`.
  The rate is in org base currency. Cost is rounded once per entry, half up:
  `(minutes * rate + 30) / 60`.
- **Uncosted minutes** are entries with no user or org rate. They are
  reported explicitly (`uncosted_minutes`, `cost_status = 'uncosted'`, NULL
  cost) and never priced at zero.
- **Expenses** are ticket expenses dated by `incurred_at` UTC date. **Cost
  lines** are ticket cost lines dated by `created_at` UTC date. Their original
  amount is quantity × unit cost rounded half-even to integer minor units.
  Both convert through their locked FX snapshot. A foreign row without one is
  `unconverted`.
- **Cost** is costed labour + expenses + cost lines in base currency. A cost
  fact carries `contract_id` when its time entry or cost line is linked to an
  invoice; otherwise it stays unattributed (NULL). It groups in the non-contract
  bucket. Inventory/cost layers that cannot be attributed to a
  client/contract/time entry are out of scope for this mart and documented as
  excluded rather than allocated.
- **Margin** is `revenue_base_minor - cost_base_minor` at the row grain of
  `v1_profitability_daily`. A row containing unconverted revenue or unknown
  cost has `margin_base_minor = NULL` with non-zero
  `unconverted_revenue_count` / `unknown_cost_count`. Revenue service types
  come from billing line kinds and cost service types from time categories or
  cost kinds, so a coarser group must compute margin from the summed revenue
  and cost and show unknown when either summed count is positive:
  `CASE WHEN sum(unconverted_revenue_count) = 0 AND sum(unknown_cost_count) = 0 THEN sum(revenue_base_minor) - sum(cost_base_minor) END`.
  Do not sum `margin_base_minor` across rows that may carry unknowns, because
  SQL `sum` skips NULLs, and the report builder rejects `sum`/`avg` on
  `margin_base_minor` and `margin_minor` as non-additive. The existing
  `v1_client_margin` view keeps its earlier contract: missing cost makes its
  margin NULL. `unconverted_credit_minor` and `unconverted_invoice_minor`
  report unconvertible credit and invoice amounts, with
  `unconverted_currency` naming the currency on that row; keep those original
  amounts separate by currency. `unconverted_credit_count` and
  `unconverted_invoice_count` count unconverted credits and invoices. An
  aggregated client margin is unknown when summed `uncosted_minutes`,
  `unconverted_credit_count` or `unconverted_invoice_count` is non-zero.
- Revenue is shown **net of credits** and without tax computation, and this mart
  makes no tax or revenue-recognition judgement.

## Recurring revenue (MRR)

The #527 facts remain the single definition:

- Recurring, retainer and per-unit contract types count. Time-and-materials,
  fixed-fee and per-incident contracts are not MRR.
- `active` status is included, while `draft`, `ended` and `cancelled` are excluded
  as facts that explain history.
- Monthly normalisation is half-even integer math:
  `period_amount_minor × periods_per_year / 12` (52 weekly, 12 monthly, 4
  quarterly, 2 semiannual, 1 annual).
- Original MRR is `mrr_amount_minor`. Base MRR is `base_mrr_amount_minor`
  through the version's locked FX snapshot or NULL when unconverted.
- Versions are append-only. Opening backfill versions are baselines with
  `is_opening = true` and NULL deltas. Movement deltas compare against the
  previous version on the same contract. Base deltas are NULL when either side
  is unconverted or the org base currency changed.
- History starts at `coverage_starts_on` in
  `ops.v1_contract_revenue_coverage`. Pre-cutover months are never fabricated.
- MRR as of a date selects the latest version per contract on or before that
  date, then applies the contract term (`contract_effective_from <= date` and
  `contract_effective_until IS NULL OR contract_effective_until >= date`)
  before summing. Keep the term check outside the latest-version selection so
  an older version cannot replace a superseded term. Never sum all version
  rows, because superseded versions remain in the append-only history.
  Version snapshot amounts (`mrr_amount_minor`, `base_mrr_amount_minor`, and
  the other per-version amount columns) are non-additive in the catalog, so
  the report builder rejects `sum`/`avg` on them, and only movement delta columns
  (`delta_mrr_amount_minor`, `delta_base_mrr_amount_minor`) stay additive.
  Movement deltas sum across the selected period's rows.

## Client lifecycle and cohorts

- A client has an explicit `active` or `churned` lifecycle state from the
  latest append-only lifecycle event. Churn is a person's recorded event with
  an effective date and reason. Ending a contract or invoice silence does not
  churn a client.
- A client's **cohort month** is the calendar month of its recorded lifecycle
  start date. Backfilled clients use the UTC date of `created_at`. There is no
  invented start history.
- `v1_client_cohort_facts` emits one row per client per month from the cohort
  month through the current month (or the month of the latest lifecycle event
  when that is later).
  `state_at_month_end` is the latest event effective by month end.
  `churned_in_month` and `reactivated_in_month` preserve the event months so
  reactivation does not erase the historical churn.
- Cohorts include clients with no recurring contract: they count in logo
  retention/churn and contribute no MRR. Revenue retention joins the
  #527/contract-revenue facts and must show coverage warnings before
  `coverage_starts_on`.

## Access rules

Every mart is `security_invoker = true` and RLS-scoped by `org_id`. In-app
report access adds:

- `reporting:view` on every report route.
- Financial marts (`profitability_*`, `invoice_payment_facts`,
  `contract_revenue_*`) require `invoicing:view` and `financial:read` through
  the dataset gate that covers both the stored-definition and dashboard paths.
- The prebuilt `client_margin` report route is the historical exception: it
  requires `reporting:view` and `invoicing:view`, but not `financial:read`.
  The `ops.v1_client_margin` view is not authorable, so the dataset gate does
  not apply to that route.
- Client lifecycle/cohort marts require `clients:view`.
- Utilisation/team marts self-scope non-managers on `user_id`. Grouping by a
  team bridge still applies the caller's row scope.
- Scheduled delivery applies the same dataset gate to every recipient:
  creating or updating a schedule rejects a recipient who lacks the view's
  gate, and the worker re-checks each recipient's current roles before every
  send. A recipient who lost access is counted as `permission_denied` in the
  delivery ledger instead of being emailed.

## Run windows

Report runs default to a trailing window on the view's time anchor.
Current-state snapshots (`ops.v1_team_membership` (`added_at`),
`ops.v1_client_lifecycle` (`started_on`) and
`ops.v1_contract_revenue_coverage` (`coverage_starts_on`)) are not narrowed
by that implicit window: their anchor is a record date, not a period. Filter
explicitly on the anchor if a date subset is wanted.

## Business analytics reports

Four report endpoints read the marts above. Each is mounted at the canonical
`/api/v1/analytics/...` path, with the legacy `/api/analytics/...` alias mapped
to the same handler. Every route requires `reporting:view`. The MRR, financial
and cohort routes add the view gates named below.

### Shared rules

- **Restricted clients.** An owner or admin sees every client. Every other
  staff caller excludes clients whose `restricted_to` list is non-empty and
  does not contain the caller's user id. A `client_id` filter naming a hidden
  client returns `404`. The dataset API applies the same exclusion to every
  machine key, since a key id is nobody's `restricted_to` member.
- **Date windows.** Day-windowed reports take inclusive `from` and `to` dates.
  With both omitted the window is the trailing 30 days ending today in UTC.
  With one bound omitted the other collapses the window to that single day.
  Spans over 366 days are rejected with `422`, not clamped.
- **Month windows.** Month-bucketed reports take `from` and `to` dates that are
  normalised to the first of the month. Both omitted means the trailing 12
  months ending in the current UTC month. Only `from` runs through the current
  month. Only `to` selects that one month. The inclusive span is capped at 36
  months. `to` before `from` is a `422`.
- **Drill-down limits.** Drill-down endpoints default to 200 rows and accept
  `limit` up to 500. Values above 500 clamp to 500 and non-positive values are
  rejected with `422`. A drill-down that has more rows sets `truncated = true`.
- **Percentages** are rounded to two decimals and are `null` when the
  denominator is zero or negative.

### Utilisation trends

`GET /api/v1/analytics/utilization`

| Parameter | Values | Default / behaviour |
|---|---|---|
| `from`, `to` | ISO dates | Trailing 30 days. One bound collapses to a single day. Max 366 days |
| `bucket` | `day`, `week`, `month` | `day`. Week starts on ISO Monday (`date_trunc('week')`) |
| `group_by` | `user`, `team`, `client` | `user` |
| `user_id` | uuid | Managers narrow to one user. Non-managers are always forced to their own `user_id` |
| `team_id` | uuid | Narrows to one scheduling group |
| `client_id` | uuid | Narrows activity to one client. A restricted client is `404` |
| `service_type` | text | Narrows activity to one service-type bucket |
| `billable` | `true`, `false` | Narrows logged minutes to billable or non-billable time |

- **Expected minutes** come from `ops.v1_utilisation_capacity_daily`
  (`sum(expected_minutes)`), bucketed on the user's local `day`. **Logged,
  billable and non-billable minutes** come from
  `ops.v1_utilisation_activity_daily`. Each period and group is a full outer
  join so a day with capacity and no time still reports its expected minutes
  with zero logged minutes.
- **`billable` filter:** when true, `logged_minutes` is billable minutes and
  `non_billable_minutes` is zero. When false, `logged_minutes` is non-billable
  minutes and `billable_minutes` is zero. With no filter, `logged_minutes` is
  all logged minutes. `entry_count` counts the activity rows' entries in the
  slice regardless of the `billable` filter.
- **`utilization_pct`** is `billable_minutes / expected_minutes * 100` rounded
  to two decimals. It is `null` when expected minutes are missing or not
  positive, and on every `client` row because capacity belongs to a user, not
  a client.
- **Client grouping:** `expected_minutes` and `utilization_pct` are `null` on
  every row. The summary still requests the total expected minutes of the
  users and team in the window from the capacity mart.
- **Expected minutes ignore activity filters:** `client_id`, `service_type`
  and `billable` narrow the activity numbers only. Expected minutes are
  narrowed by date, `user_id` and `team_id` only. A `utilization_pct` beside a
  client or service-type slice therefore compares that slice's billable
  minutes with the users' full capacity for the window.
- **Team grouping** picks one membership per user: the earliest by
  `added_at`, then `group_id`. Users with no scheduling group appear as
  `Unassigned` with `group_id = null`. With `team_id`, only that group's
  members are included. In `user` and `client` grouping, `team_id` filters
  with an `EXISTS` membership check.
- **Warnings:** `warnings` lists each user with at least one non-`available`
  day in the window, carrying `availability_status` (`no_calendar` or
  `timezone_missing`). `coverage` carries the capacity mart's coverage text.
- **Summary:** `expected_minutes` is the sum of row expected minutes for
  `user`/`team` grouping and the separate capacity total for `client`
  grouping. `logged_minutes`, `billable_minutes`, `non_billable_minutes` and
  `entry_count` sum the returned rows. `utilization_pct` is computed from the
  summed billable and expected minutes.

`GET /api/v1/analytics/utilization/entries` returns the underlying time entries
for the same `from`, `to`, `user_id`, `client_id`, `service_type`, `billable`
and `limit` filters. Like the activity mart, it resolves the entry's local day
in the user's effective timezone (UTC when blank/invalid) and applies the
inclusive `from`/`to` window to that local day, ordered newest first. Its
`service_type` filter compares the entry's raw `work_type` (trimmed, blank or
null becomes `uncategorized`), so a category slug mapped from a different
legacy work type may not match the trend rows. Non-managers are self-scoped,
restricted clients are excluded, and `truncated` reports whether another row
exists past the limit.

### Forecast-vs-actual MRR

`GET /api/v1/analytics/mrr-variance`

Parameters: `from`, `to` (month window), `client_id`, `contract_type`,
`currency`. The route requires `reporting:view` plus the financial gate for
`ops.v1_contract_revenue_versions`: `invoicing:view` and `financial:read`.
The response carries `coverage_starts_on`, monthly `rows`, `summary` and
`warnings`.

- **Expected MRR** for a month is the month-end snapshot. For each contract,
  the query selects the latest version with
  `version_effective_on <= month_end` (`DISTINCT ON (contract_id)` ordered by
  `version_no DESC`). It then applies the included flag and the contract term:
  `contract_effective_from <= month_end` and `contract_effective_until IS NULL
  OR contract_effective_until >= month_end`. Only versions with
  `fx_status <> 'unconverted'` contribute `base_mrr_amount_minor`.
  `expected_unconverted_count` counts included, in-term versions whose
  `fx_status` is `unconverted`. The term check is applied after selecting the
  latest version, so an older version cannot replace a superseded term.
- **Actual recurring revenue** comes from `ops.v1_profitability_revenue_facts`
  rows with `occurred_on` in the month and a non-null `contract_id`. For each
  fact the query selects the latest `ops.v1_contract_revenue_versions` row for
  the same contract and client with `version_effective_on <= occurred_on`
  (`version_no DESC`); the fact counts only when that version is `included`
  and has an MRR contract type (`recurring`, `retainer` or `per_unit`), and
  matches the requested `contract_type` when given. Invoices issued after a
  contract changes to a non-recurring type, or before it changes to a
  recurring type, therefore do not count. It includes invoices positive and
  credit notes negative, sums converted/base amounts and counts unconverted
  rows. It is invoiced revenue for contracts in force as recurring at the fact
  date, net of credits, not cash.
- **Collected** comes from `ops.v1_invoice_payment_facts` with
  `fact_kind = 'payment'`, an `occurred_on` in the month and a non-null
  `contract_id`; it applies the same latest-version-on-the-fact-date rule
  (`included` and an MRR contract type). It sums converted/base payment
  amounts and counts unconverted rows.
- **Movements** come from `ops.v1_contract_revenue_movements`: rows with
  `NOT is_opening` and `version_effective_on` in the month, grouped by
  `movement`. `base_minor` sums `delta_base_mrr_amount_minor` (NULL deltas
  contribute zero), `unconverted_count` counts NULL base deltas, and `count`
  is the number of movement rows. Classes are the #527 vocabulary: `new`,
  `expansion`, `contraction`, `paused`, `resumed`, `churned` and `other`.
  Opening backfill baselines are excluded.
- **Completeness and variance per month:** `pre_coverage` is true when the
  month starts before the first of `coverage_starts_on`, or when no coverage
  row exists. `partial_coverage` is true for the cutover month when
  `coverage_starts_on` falls after the first of that month: facts earlier in
  that month predate the recorded history and cannot be classified by a
  later version. `expected_complete` is `not pre_coverage`, `not
  partial_coverage`, and zero expected unconverted rows. `actual_complete` is
  not `partial_coverage` and zero actual unconverted rows.
  `variance_base_minor` is `actual - expected` only when both are complete,
  otherwise `null`. A pre-coverage month has expected `0` and must not be read
  as a zero forecast; a partial cutover month keeps its snapshot values but
  withholds the variance.
- **Summary:** expected, actual and collected totals and their unconverted
  counts sum the rows. `variance_base_minor` is `actual - expected` only when
  no month is pre-coverage, no month is partial-coverage, and no month has
  expected or actual unconverted rows. Collected unconverted rows do not
  suppress the variance but do raise a warning.
- **Warnings:** one warning when any month is pre-coverage (naming the
  coverage date, or saying no coverage is recorded), one when a mid-month
  cutover makes the cutover month partial, and one when any expected, actual
  or collected row is unconverted.

### Profitability

`GET /api/v1/analytics/profitability`

Parameters: `from`, `to` (day window), `group_by` (`client` default,
`contract`, `service_type`), `client_id`, `contract_id`, `service_type`,
`sort` (`label` default, `revenue_base_minor`, `cost_base_minor`,
`margin_base_minor`, `costed_minutes`, `uncosted_minutes`), `direction`
(`asc` default, `desc`), `limit` (default 200, max 500 on `ops.v1_profitability_daily`).
The route requires the financial gate: `reporting:view`, `invoicing:view` and
`financial:read`.

- **Group keys and labels:** `client` uses the client id or `unassigned` with
  the client name or `Unassigned / internal`. `contract` uses the contract id
  or `non_contract` with the contract name from revenue facts, `Contract
  <id>`, or `Non-contract`. The `service_type` group uses the service-type
  bucket as both key and label with `group_id = null`.
- **Row values:** `revenue_base_minor = sum(pd.revenue_base_minor)`,
  `cost_base_minor = sum(pd.cost_base_minor)`, unknown counters are the summed
  `unconverted_revenue_count` and `unknown_cost_count`, and minutes are the
  summed `costed_minutes` and `uncosted_minutes`.
- **Margin:** `margin_base_minor = sum(revenue_base_minor) -
  sum(cost_base_minor)` only when both summed unknown counters are zero.
  Otherwise `null`. `margin_pct` is `margin_base_minor / revenue_base_minor *
  100` rounded to two decimals, null with the margin or when revenue is not
  positive. Never sum row margins: a SQL `sum` skips the NULL rows that mark
  unknown facts.
- **Ordering:** rows sort by the requested column in the requested direction
  with `NULLS LAST`, then `group_key`. `limit` applies after sorting.
- **Summary:** the summary is computed over every filtered fact, not over the
  limited row page: same revenue, cost, margin, margin percentage and unknown
  counters, plus `groups` (distinct contract, service-type or client keys in
  the filter).
- **Warnings:** three independent warnings name the summed count of
  unconverted revenue rows, unknown cost rows and uncosted labour minutes when
  non-zero.

`GET /api/v1/analytics/profitability/facts` is the drill-down. It accepts the
same `from`, `to`, `client_id`, `contract_id` and `service_type` filters plus
`kind` (`revenue`, `cost`, or absent for both) and `limit`. It unions
`ops.v1_profitability_revenue_facts` (revenue rows: `fact_kind` invoice or
credit, document id and number, `is_credit`) with
`ops.v1_profitability_cost_facts` (cost rows: `fact_kind` labour, expense or
cost line, `cost_status`, description, no document). Rows carry
`fact_type`, original currency and amount, base amount (NULL when
unconverted), `fx_status`, `occurred_on` and contract metadata, are ordered by
`occurred_on DESC, fact_type, fact_id`, and set `truncated = true` when more
than `limit` rows exist. It requires the same financial gate and excludes
restricted clients.

### Churn cohorts

`GET /api/v1/analytics/churn-cohorts`

Parameters: `from`, `to` (month window for the cell months), `cohort_from`,
`cohort_to` (optional bounds on `cohort_month`, normalised to first of month.
`cohort_to < cohort_from` is `422`), `cohort_grain` (`month` default,
`quarter`), `max_periods` (default 12, allowed 1–24. Outside that is `422`).
The route requires `reporting:view`, the `ops.v1_client_cohort_facts` gate
`clients:view`, and the financial gate for `ops.v1_contract_revenue_versions`
(`invoicing:view` and `financial:read`) because cells and periods carry MRR.
Restricted clients are excluded.

- **Cohort and cell periods:** `cohort_month` and cell `month` are truncated to
  the first of the month, or to the quarter's first month when `cohort_grain =
  quarter`. `period_index` is the month difference from cohort to cell (or
  month difference divided by three for quarters). Cells with a negative index
  or an index of `max_periods` or more are omitted.
- **Client state in a cell:** for each client in a cohort and cell, the latest
  month row in that cell supplies `active = is_active_in_month` (state at month
  end). `churned_in_cell` is true when any month in the cell has
  `churned_in_month`, so a reactivation later in the same cell does not erase
  the churn. `churn_lost` sums the magnitude of negative
  `delta_base_mrr_amount_minor` movements in the cell's months whose
  `movement` is `churned`, `contraction` or `paused` (opening rows are
  excluded and NULL unconverted deltas contribute zero).
- **Monthly MRR in a cell:** the latest version per contract with
  `version_effective_on <= month_end`, then the term check at month end
  (`contract_effective_from <= month_end` and `contract_effective_until IS NULL
  OR >= month_end`). `base_mrr_amount_minor` is zero for a version that is not
  included. `unconverted_count` counts included versions with
  `fx_status = 'unconverted'` in that cell.
- **Cell values:** `size` is the number of distinct clients in the cell.
  `retained_clients` counts active clients, `churned_clients` counts clients
  with `churned_in_cell`, `retention_pct = retained_clients / size * 100`
  rounded to two decimals (null when `size = 0`).
  `revenue_retained_base_minor` sums the latest `base_mrr` of the **active**
  clients in the cell, and `unconverted_revenue_count` sums those active
  clients' unconverted counts. `revenue_churned_base_minor` sums the clients'
  `churn_lost` contract-movement losses plus the remaining `base_mrr` of
  clients inactive at cell end (lifecycle churn does not end their contracts,
  so that still-billed MRR is churned rather than retained).
  `inactive_unconverted_revenue_count` separately counts the unconverted MRR
  facts carried by those inactive clients in the cell.
  `cohort_size` is the largest cell size seen for that cohort in the returned
  window, so a `from` that cuts off the first cell reports the largest
  observed size rather than the original cohort size.
- **`periods`:** one row per cell across all cohorts. `new_clients` counts
  `is_new_in_month` rows in the cell months. `churned_clients` counts distinct
  clients with `churned_in_month` in the cell. `active_clients`,
  `revenue_base_minor` and `unconverted_revenue_count` come from each active
  client's latest month in the cell (inactive clients do not contribute
  retained revenue). `inactive_unconverted_revenue_count` counts the
  unconverted MRR facts of inactive clients separately.
- **`summary`:** `clients` is distinct clients in the returned rows.
  `new_clients` totals all new-client rows. `churned_clients` sums the
  distinct churned clients per period (a client churned in two periods is
  counted twice). `active_clients`, `revenue_base_minor` and
  `unconverted_revenue_count` are copied from the **last** period cell, not
  summed across the window.
- **Coverage:** `revenue_coverage_starts_on` is the minimum coverage start seen
  in the rows. A warning appears when `from` is before the first month of that
  date and names the date the history starts, or when no coverage is recorded.
  A second warning appears when any period or cohort cell carries unconverted
  recurring revenue, including the separate inactive-client count that is
  excluded from reported retained and revenue totals. Lifecycle
  coverage carries the same backfill caveat as `ops.v1_client_cohort_facts`:
  existing clients start at their UTC creation date and no pre-upgrade end
  date is invented.

## View map

| View | Grain | Primary key / grain columns | Time anchor |
|---|---|---|---|
| `ops.v1_utilisation_capacity_daily` | org × user × local day | `org_id, day, user_id` | `day` |
| `ops.v1_utilisation_activity_daily` | org × local day × user × client × work type | `org_id, day, user_id, client_id, work_type` | `day` |
| `ops.v1_team_membership` | group × member | `group_id, user_id` | `added_at` |
| `ops.v1_profitability_revenue_facts` | invoice/credit document | `fact_kind, fact_id` | `occurred_on` |
| `ops.v1_profitability_cost_facts` | labour/expense/cost-line fact | `fact_kind, fact_id` | `occurred_on` |
| `ops.v1_profitability_daily` | org × UTC day × client × contract × service type | `org_id, day, client_id, contract_id, service_type` | `day` |
| `ops.v1_invoice_payment_facts` | invoice/credit/payment event | `fact_kind, fact_id` | `occurred_on` |
| `ops.v1_client_cohort_facts` | org × client × month | `org_id, client_id, month` | `month` |
| `ops.v1_client_lifecycle` | client | `client_id` | `started_on` |
| `ops.v1_client_lifecycle_events` | lifecycle event | `id` | `effective_on` |
| `ops.v1_contract_revenue_versions` | contract version | `id` | `version_effective_on` |
| `ops.v1_contract_revenue_movements` | contract version with deltas | `version_id` | `version_effective_on` |
| `ops.v1_contract_revenue_coverage` | org | `org_id` | `coverage_starts_on` |
| `ops.v1_client_margin` | client per money event | none exposed (event rows share `org_id, client_id, period_day`) | `period_day` |
