# `ops.v1_team_membership`

> Contract level **v1** · introduced 0281 (issue #423, ADR 0040)
> Binding rules and metric definitions live in the [read-model index](../read-model.md) and [analytics metrics](../analytics-metrics.md).

Bridge from scheduling groups to their members. It is a many-to-many bridge: one row per group and user. Reports grouping utilisation by team must account for people who belong to several groups.

## Grain and time anchor

`group_id, user_id`.

Time anchor: `added_at` (when the member was added to the group).

## Columns (in contract order)

| # | Column | Type | Notes |
|---|---|---|---|
| 1 | `org_id` | uuid | Owning organization (RLS seam). |
| 2 | `group_id` | uuid | Scheduling group id. |
| 3 | `group_name` | text | Scheduling group name. |
| 4 | `user_id` | uuid | Member user id. |
| 5 | `user_display_name` | text | Member display name. |
| 6 | `added_at` | timestamptz | When the member was added. |

## Semantics

- Membership is current only; the source tables do not retain membership history.
- During self-scoped report runs the caller's `user_id` predicate still narrows rows to the caller.

## Access and coverage

In-app report access requires `reporting:view`; non-managers are self-scoped on `user_id` and there is no extra gate. These RBAC gates do not apply to direct SQL tools. The view is `security_invoker = true`, scoped by RLS on `org_id`, granted `SELECT` to `marula_app`, and read-only.

## Example

```sql
SELECT group_id, group_name, count(*) AS members
FROM ops.v1_team_membership
GROUP BY group_id, group_name
ORDER BY group_name;
```
