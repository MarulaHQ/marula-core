# `ops.v1_utilisation_activity_daily`

> Contract level **v1** · introduced 0281 (issue #423, ADR 0040)
> Binding rules and metric definitions live in the [read-model index](../read-model.md) and [analytics metrics](../analytics-metrics.md).

One row per organization, user-local day, user, client and work type. Internal time keeps `client_id IS NULL`; missing/blank work type keeps the named `uncategorized` service type so nothing vanishes from totals.

## Grain and time anchor

`org_id, day, user_id, client_id, work_type` (one row per bucket).

Time anchor: `day` (date, user-local).

## Columns (in contract order)

| # | Column | Type | Notes |
|---|---|---|---|
| 1 | `org_id` | uuid | Owning organization (RLS seam). |
| 2 | `day` | date | User-local calendar day of entry start. |
| 3 | `user_id` | uuid | User identifier. |
| 4 | `user_display_name` | text | Display name. |
| 5 | `user_timezone` | text | User timezone used for the day bucket (UTC when blank/invalid). |
| 6 | `client_id` | uuid | Client (NULL for internal/unattributed work). |
| 7 | `client_name` | text | Client name. |
| 8 | `work_type` | text | Raw work_type value (may be NULL). |
| 9 | `service_type` | text | Category slug, legacy raw work type, or `uncategorized`. |
| 10 | `service_label` | text | Category label, legacy value, or `Uncategorized`. |
| 11 | `logged_minutes` | bigint | All logged minutes. |
| 12 | `billable_minutes` | bigint | Minutes with billable = true. |
| 13 | `non_billable_minutes` | bigint | Minutes with billable = false. |
| 14 | `entry_count` | bigint | Count of underlying time entries. |

## Semantics

- Utilisation percent is `100.0 * billable_minutes / expected_minutes` only where an available day has positive expected minutes (the raw ratio is `billable_minutes / expected_minutes`); show all four minute measures together.
- Approval status is not filtered; work is costed/logged when recorded.
- Join `ops.v1_team_membership` on `user_id`/`org_id` to group by team; a member of multiple teams appears per team, so choose one team or de-duplicate deliberately.

## Access and coverage

In-app report access requires `reporting:view`; non-managers are self-scoped on `user_id` and there is no extra gate. These RBAC gates do not apply to direct SQL tools. The view is `security_invoker = true`, scoped by RLS on `org_id`, granted `SELECT` to `marula_app`, and read-only.

## Example

```sql
SELECT day, user_id, client_id, service_type,
       sum(logged_minutes) AS logged_minutes,
       sum(billable_minutes) AS billable_minutes
FROM ops.v1_utilisation_activity_daily
WHERE day >= $1 AND day < $2
GROUP BY day, user_id, client_id, service_type
ORDER BY day, logged_minutes DESC;
```
