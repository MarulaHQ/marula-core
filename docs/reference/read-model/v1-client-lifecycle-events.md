# `ops.v1_client_lifecycle_events`

> Contract level **v1** · introduced 0278 (issue #527)
> Binding rules live on the [read-model index](../read-model.md).

One row per append-only client lifecycle event, ordered by effective date,
recording time and id.

## Columns (in contract order)

| # | Column | Type | Nullable | Notes |
|---|---|---|---|---|
| 1 | `id` | uuid | no | event id (PK of this view) |
| 2 | `org_id` | uuid | no | owning org (RLS seam) |
| 3 | `client_id` | uuid | no | client the event belongs to |
| 4 | `state` | text | no | `active` or `churned` after the event |
| 5 | `effective_on` | date | no | UTC date the state takes effect |
| 6 | `reason` | text | yes | required for churn; optional for reactivation |
| 7 | `actor_user_id` | uuid | yes | user who recorded the event; NULL only for the backfilled opening event |
| 8 | `origin` | text | no | `live` or `backfill` |
| 9 | `created_at` | timestamptz | no | when the event row was recorded |

## Semantics

- Events are append-only: the table refuses UPDATE and DELETE except through
  tenant/parent cascade erasure.
- The migration backfilled one opening `active` event per existing client with
  `effective_on = started_on`, `actor_user_id = NULL` and `origin = 'backfill'`.
- Fresh client creation and import write an opening `live` event in the same
  transaction; churn and reactivation each append one live event with the
  signed-in user as actor.

## Example

```sql
SELECT client_id, state, effective_on, reason
FROM ops.v1_client_lifecycle_events
WHERE org_id = $1 AND effective_on >= $2
ORDER BY client_id, effective_on, created_at, id;
```
