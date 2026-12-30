# `ops.v1_contract_revenue_coverage`

> Contract level **v1** · introduced 0279 (issue #527)
> Binding rules live on the [read-model index](../read-model.md).

One row per organization recording the UTC date from which recurring-revenue
history is covered. Reports use it to show a coverage start or partial-period
note instead of presenting pre-cutover months as real variance.

## Columns (in contract order)

| # | Column | Type | Nullable | Notes |
|---|---|---|---|---|
| 1 | `org_id` | uuid | no | owning org (PK of this view, RLS seam) |
| 2 | `coverage_starts_on` | date | no | UTC date revenue history coverage begins |
| 3 | `origin` | text | no | `backfill` for the upgrade cutover or `live` for a new org's first version |
| 4 | `recorded_at` | timestamptz | no | when the coverage row was written |

## Semantics

- Existing organizations get a `backfill` row on the migration's UTC cutover
  date, the same date as their opening revenue versions. No months before it
  exist in the fact table.
- A new organization gets a `live` row when its first revenue version is
  appended, dated the UTC day it was recorded.
- The row is write-once and org-scoped through RLS.

## Example

```sql
SELECT m.org_id, c.coverage_starts_on, MIN(m.version_effective_on) AS first_fact
FROM ops.v1_contract_revenue_movements m
JOIN ops.v1_contract_revenue_coverage c ON c.org_id = m.org_id
WHERE m.org_id = $1
GROUP BY m.org_id, c.coverage_starts_on;
```
