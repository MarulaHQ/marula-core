# `ops.v1_client_lifecycle`

> Contract level **v1** · introduced 0278 (issue #527)
> Binding rules live on the [read-model index](../read-model.md).

One row per client company with its current lifecycle state and dates. The
append-only event history is [`ops.v1_client_lifecycle_events`](v1-client-lifecycle-events.md).
These columns are the latest state kept in step with that history.

## Columns (in contract order)

| # | Column | Type | Nullable | Notes |
|---|---|---|---|---|
| 1 | `client_id` | uuid | no | client id (PK of this view) |
| 2 | `org_id` | uuid | no | owning org (RLS seam) |
| 3 | `client_name` | text | no | client name |
| 4 | `state` | text | no | `active` or `churned` |
| 5 | `started_on` | date | no | UTC date the relationship started, backfilled from `created_at` |
| 6 | `ended_on` | date | yes | UTC churn date, NULL while active |
| 7 | `end_reason` | text | yes | reason recorded with the churn, NULL while active |
| 8 | `created_at` | timestamptz | no | client row created |
| 9 | `updated_at` | timestamptz | no | last client update |

## Semantics

- A client is churned only by an explicit lifecycle event recorded by a person.
  Contract status never changes this state.
- Reactivation appends an event and clears `ended_on` and `end_reason`. The
  earlier churn stays in `ops.v1_client_lifecycle_events`.
- Existing clients at the upgrade were backfilled `active` with `started_on`
  equal to `(created_at AT TIME ZONE 'UTC')::date`. No end date was invented.

## Example

```sql
SELECT state, COUNT(*) AS clients
FROM ops.v1_client_lifecycle
WHERE org_id = $1
GROUP BY state;
```
