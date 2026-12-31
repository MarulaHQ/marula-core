---
description: "Read utilisation, MRR variance, profitability and churn cohorts on /reports/analytics, including filters, drilldowns, warnings and gates."
---

# How to read the business analytics reports

> **Audience:** both — anyone with `reporting:view` can read utilisation and the
> team views. Financial and churn reports add their own gates.

The analytics page (`/reports/analytics`, linked from **Reports** as
**Analytics reports**) carries four tabs built over the versioned analytics
marts: **Utilization**, **MRR variance**, **Profitability** and **Churn
cohorts**. Each report reads the same `ops.v1_*` views the saved report
builder, dashboards and the dataset API read, so the same filter window gives
the same numbers everywhere. The formulas and coverage rules live in
[Analytics metric definitions](../reference/analytics-metrics.md).

## Prerequisites

- `reporting:view` to open the page. Utilisation, MRR, profitability and churn
  have extra gates listed in [Gates and restricted clients](#gates-and-restricted-clients).
- For recurring-revenue and churn numbers, read
  [Client lifecycle and recurring revenue](../explanation/client-lifecycle-and-mrr.md)
  first so the cutover date and movement classes are familiar.

## 1. Utilisation trends

Open the utilisation report to see capacity and logged time by period.

- **Window:** choose inclusive `from` and `to` dates. With no dates the report
  shows the trailing 30 days. A window longer than 366 days is refused.
- **Bucket:** `day` (default), `week` (Monday start) or `month`.
- **Group by:** `user` (default), `team` or `client`. You can narrow to one
  user, scheduling group, client or service type, and to billable or
  non-billable time.
- **What it shows:** expected minutes from availability minus time off,
  logged minutes, billable minutes, non-billable minutes, utilisation percent
  and entry count. A day with capacity and no time still appears with its
  expected minutes and zero logged time.
- **Client grouping has no utilisation percent.** Capacity belongs to a user,
  so every `client` row returns `expected_minutes: null` and
  `utilization_pct: null`. The page compares logged and billable minutes by
  client instead. The summary still shows the users' total expected minutes
  for the window.
- **Narrowed slices keep full capacity in the denominator.** The client,
  service-type and billable filters narrow logged and billable minutes only.
  Expected minutes are narrowed by date, user and team, so a utilisation
  percent beside a client or service-type slice compares that slice with the
  users' whole capacity.
- **Team grouping uses one team per person:** the earliest recorded
  scheduling-group membership. A user with no group appears as `Unassigned`.
- **Warnings:** the report names every user with a day marked `no_calendar` or
  `timezone_missing`. Those days carry zero expected minutes and are never
  treated as fully available.
- **Self-scoping:** a non-manager always sees their own rows, even if they pass
  another `user_id`. Owners and admins can narrow to one user.
- **Drill-down:** open the entries list behind the trend for the same dates,
  user, client, service type and billable filter. The drill-down reads the
  underlying time entries by their UTC day, so a local-day bucket near
  midnight can differ at the edges. Its service-type filter matches the raw
  work type and `uncategorized`.

## 2. Forecast-vs-actual MRR

Open the MRR variance report to compare expected recurring revenue with
invoiced recurring revenue and cash collected.

- **Window:** month buckets. With no dates the report shows the trailing 12
  months ending in the current UTC month. Only `from` runs through the current
  month. Only `to` selects one month. Spans over 36 months are refused.
- **Filters:** client, contract type and currency narrow all four series.
- **Columns per month:**
  - **Expected** is the month-end snapshot: the latest version of each
    contract effective on or before the month end, after applying the included
    flag and the contract term. A contract that ended before the month end
    contributes nothing.
  - **Actual** is contract-linked invoiced revenue for the month: invoices
    positive and credit notes negative, from revenue facts whose contract has
    recurring-revenue history.
  - **Collected** is contract-linked payments received in the month.
  - **Movements** break the month's effective-dated changes into `new`,
    `expansion`, `contraction`, `paused`, `resumed`, `churned` and `other`.
    Opening backfill baselines are not movements.
- **Unknown facts:** a foreign-currency row without a locked FX snapshot is
  counted as unconverted rather than converted on read. The month marks
  expected or actual incomplete, and the variance is blank. The page shows a
  warning naming the unconverted rows.
- **Coverage:** when the window starts before the recurring-revenue coverage
  date, the page warns that earlier months have no expected MRR and marks them
  `pre_coverage`. Their expected value of zero is not a forecast. When the
  coverage date falls mid-month, that cutover month is marked
  `partial_coverage` and warns that its variance is withheld. With no recorded
  coverage at all, every month is marked pre-coverage and a warning says so.
- **Variance:** `actual - expected` appears only when the expected month is
  covered, not a partial cutover month, and no expected or actual row is
  unconverted. The summary variance also stays blank if any month in the
  window is pre-coverage, partial-coverage or unconverted.

## 3. Profitability

Open the profitability report to see revenue, cost, margin and labour minutes
by group.

- **Window:** inclusive dates. Default trailing 30 days, maximum 366 days.
- **Group by:** `client` (default), `contract` or `service_type`. Client-less
  rows group under `Unassigned / internal`. Rows without a contract group under
  `Non-contract`.
- **Filters and sort:** narrow by client, contract or service type. Sort by
  label, revenue, cost, margin, costed minutes or uncosted minutes, ascending
  or descending. The page shows the endpoint's default 200 groups (callers can
  pass `limit` up to 500) while the summary still totals every group in the
  filter.
- **Revenue and cost** are converted/base amounts only. Cost is costed labour
  plus expenses and cost lines. Revenue is invoices minus issued credits. Tax
  and revenue recognition are outside the mart.
- **Margin stays blank when facts are unknown.** A group with any unconverted
  revenue row or unknown cost row has `margin_base_minor: null` and
  `margin_pct: null`. Never read that blank as zero. The page names the counts
  of unconverted revenue rows, unknown cost rows and uncosted labour minutes.
- **Drill-down:** open the underlying facts for the same dates and filters,
  optionally limited to revenue or cost. Each row shows its document or cost
  description, contract, service type, date, original amount, base amount
  (blank when unconverted), FX status and cost status. The list is newest
  first and says when it is truncated.

## 4. Churn cohorts

Open the churn cohort report to see client retention and recurring revenue by
cohort.

- **Window:** month cells, default trailing 12 months ending in the current
  UTC month, maximum 36 months. `from` and `to` limit the cell months.
  Optional cohort bounds limit which cohort months appear.
- **Grain:** `month` (default) or `quarter`. `max_periods` defaults to 12 and
  accepts 1 to 24. Cells past that index are omitted.
- **Cohort and cell values:** each cohort starts in the month of the client's
  recorded lifecycle start. A cell's retained count is the clients active at
  that month's end. Churned counts clients with a churn event in the cell.
  Reactivation later in the same cell does not erase the churn.
- **Retention:** `retention_pct` is retained clients divided by the clients in
  the cell. The cohort size is the largest cell size seen in the returned
  window, so a `from` that cuts off the first cell reports the largest observed
  size rather than the original cohort size.
- **Revenue retained and churned:** retained revenue is the latest month-end
  base MRR of the clients active in the cell. Churned revenue is the monthly
  lost base MRR from `churned`, `contraction` and `paused` movements in the
  cell. Clients with no recurring contract still count in retention and churn
  but contribute no MRR.
- **Coverage:** before the recurring-revenue coverage date, cells carry no
  invented MRR and the page warns. With no coverage row at all, the warning
  says so. Unconverted recurring revenue is counted for active clients and,
  separately, for inactive clients whose MRR sits in churned revenue; either
  count raises the warning.
- **Period rows and summary:** the period list shows new, churned and active
  clients plus revenue for each cell. The summary's active clients and revenue
  come from the **last** period cell, not a sum across the window. Churned
  clients count once per period, so a client churned in two periods appears
  twice in the summary total.

## Gates and restricted clients

| Report / endpoint | Extra gate beyond `reporting:view` |
|---|---|
| Utilisation (`/api/v1/analytics/utilization`, `/utilization/entries`) | None. Non-managers are self-scoped |
| MRR variance (`/api/v1/analytics/mrr-variance`) | `invoicing:view` and `financial:read` |
| Profitability (`/api/v1/analytics/profitability`, `/profitability/facts`) | `invoicing:view` and `financial:read` |
| Churn cohorts (`/api/v1/analytics/churn-cohorts`) | `clients:view` and the financial gate (`invoicing:view`, `financial:read`) |

A missing gate returns `403`. Restricted clients are hidden from every report:
owners and admins see all clients, while other staff callers see only clients
whose `restricted_to` list includes them or is empty. Filtering explicitly for
a hidden client returns `404`. The report endpoints require a signed-in
session; the dataset feed is the machine-key surface and applies the same
restricted-client exclusion.

## Saving and pinning a report

The analytics page is read-only and does not create a separate report format,
and the specialized analytics reports themselves cannot currently be saved or
pinned. The saved-report builder supports filters, grouping and aggregate
measures; it cannot express the latest-version selection that expected MRR
requires, and it rejects `sum` and `avg` on `base_mrr_amount_minor`.

The header links to **All reports** (`/reports`) and **Dashboards**
(`/dashboards`) for related saved views, not equivalent replacements. For
example, you can build a saved MRR movement breakdown over
`contract_revenue_movements` and pin that definition's card on a dashboard, or
a simpler utilisation breakdown over `utilisation_activity_daily` or
`utilisation_capacity_daily`.

- Saving or running a definition checks the view's gate, so a financial report
  cannot be saved or run without `invoicing:view` and `financial:read`, and a
  cohort report needs `clients:view`.
- A dashboard only shows a saved report the viewer is allowed to see. A viewer
  without the gate does not receive the card's rows.
- A scheduled report re-checks every recipient's gate when the schedule is
  saved and again before every send. A recipient who lost access is recorded as
  `permission_denied` instead of receiving the email.
- `ops.v1_client_margin` remains the non-authorable exception. It is available
  through the prebuilt client-margin route only.

See [Manage dashboards & report schedules](admin-dashboards-reports.md) for the
saved-report and dashboard screens, and
[BI dataset API reference](../reference/analytics-datasets.md) for pulling the
same rows into an external BI tool.

## What you learned

- `/reports/analytics` shows utilisation trends and MRR variance, plus
  profitability and churn cohorts, over the same `ops.v1_*` marts every other
  report path reads.
- Blank values mean missing facts or uncovered periods: client utilisation has
  no expected minutes, unknown cost or unconverted FX withholds margin, and
  pre-coverage MRR months are not zero forecasts.
- Financial and churn reports need their view gates, restricted clients never
  appear, and saving, pinning or scheduling a report keeps the same gate at
  every step.
