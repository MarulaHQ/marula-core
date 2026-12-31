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
