# `ops.v1_client_cohort_facts`

> Contract level **v1** · introduced 0281 (issue #423, ADR 0040)
> Binding rules and metric definitions live in the [read-model index](../read-model.md) and [analytics metrics](../analytics-metrics.md).

One row per organization, client and calendar month from the client's lifecycle start month through the current month (or the month of its latest lifecycle event when that is later). Carries cohort month, state at month end, churn/reactivation flags and revenue coverage start.

## Grain and time anchor

`org_id, client_id, month`.

Time anchor: `month` (first day of the calendar month).

## Columns (in contract order)

| # | Column | Type | Notes |
|---|---|---|---|
| 1 | `org_id` | uuid | Owning organization (RLS seam). |
| 2 | `client_id` | uuid | Client id. |
| 3 | `client_name` | text | Client name. |
| 4 | `month` | date | First day of the calendar month. |
| 5 | `month_end` | date | Last day of the month. |
| 6 | `cohort_month` | date | First day of the lifecycle start month. |
| 7 | `started_on` | date | Recorded lifecycle start date (UTC-derived for backfill). |
| 8 | `ended_on` | date | Current lifecycle end date when churned. |
| 9 | `state_at_month_end` | text | Latest lifecycle state effective by month end. |
| 10 | `is_new_in_month` | boolean | True when month equals cohort_month. |
| 11 | `churned_in_month` | boolean | A churn event is effective in this month. |
| 12 | `reactivated_in_month` | boolean | An active event is effective in this month and an earlier event exists for the same organization and client ordered by `(effective_on, created_at, id)`. |
| 13 | `is_active_in_month` | boolean | State at month end is active. |
| 14 | `revenue_coverage_starts_on` | date | Org recurring-revenue coverage start, for partial-period warnings. |

## Semantics

- Cohorts include clients with no recurring contract; they contribute to logo counts but no MRR.
- Reactivation appends an active event and does not erase the historical churn month. `state_at_month_end` reflects the latest event effective by that date.
- Backfilled clients start at their UTC creation date; pre-upgrade lifecycle history is not invented. Revenue analyses must warn before `revenue_coverage_starts_on`.

## Access and coverage

In-app report access requires `reporting:view` and `clients:view`; these RBAC gates do not apply to direct SQL tools. The view is `security_invoker = true`, scoped by RLS on `org_id`, granted `SELECT` to `marula_app`, and read-only.

## Example

```sql
SELECT cohort_month, month, count(*) AS clients,
       count(*) FILTER (WHERE is_active_in_month) AS active_clients,
       count(*) FILTER (WHERE churned_in_month) AS churned_clients
FROM ops.v1_client_cohort_facts
WHERE month >= $1 AND month < $2
GROUP BY cohort_month, month
ORDER BY cohort_month, month;
```
