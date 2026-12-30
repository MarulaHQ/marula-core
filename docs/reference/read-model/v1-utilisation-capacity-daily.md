# `ops.v1_utilisation_capacity_daily`

> Contract level **v1** · introduced 0281 (issue #423, ADR 0040)
> Binding rules and metric definitions live in the [read-model index](../read-model.md) and [analytics metrics](../analytics-metrics.md).

One row per organization, user and **user-local calendar day**. `expected_minutes` is the union of matching availability windows minus recorded time-off exclusions, resolved in absolute time so DST-shortened and DST-lengthened days are counted correctly.

## Grain and time anchor

`org_id, day, user_id` (one row per user per local day).

Time anchor: `day` (date); days run from the earliest user/availability/time-entry boundary through the later of today and the latest known boundary, capped at 366 days ahead of the current local date. Today and future availability boundaries extend the spine only for active users; an inactive user stops at their latest recorded user/time-entry boundary, so absent later rows are intentional.

## Columns (in contract order)

| # | Column | Type | Notes |
|---|---|---|---|
| 1 | `org_id` | uuid | Owning organization (RLS seam). |
| 2 | `day` | date | User-local calendar day. |
| 3 | `user_id` | uuid | User identifier. |
| 4 | `user_display_name` | text | Denormalized display name. |
| 5 | `user_timezone` | text | Trimmed stored timezone, or NULL only when blank; consult `timezone_valid` before using it as a timezone (a nonblank invalid value remains here). |
| 6 | `availability_status` | text | `available`, `no_calendar` or `timezone_missing`. |
| 7 | `has_calendar` | boolean | True when availability windows exist for the user. |
| 8 | `timezone_valid` | boolean | True when `user_timezone` resolves to an IANA zone. |
| 9 | `expected_minutes` | integer | Available working minutes after exclusions; 0 for flagged users. |

## Semantics

- A user with no calendar is `no_calendar`, not implicitly available.
- A blank/invalid timezone is `timezone_missing`, not UTC-assumed availability for this flag (activity buckets still fall back to UTC so logged time is never dropped). `user_timezone IS NOT NULL` does not establish validity: only blank values become NULL, while a nonblank invalid value is kept and `timezone_valid` is false.
- Overlapping availability windows merge before exclusions subtract; exclusions may stack.
- Calendar and exclusion timestamps are absolute UTC; local day boundaries use the user timezone.

## Access and coverage

In-app report access requires `reporting:view`; non-managers are self-scoped on `user_id` and there is no extra gate. These RBAC gates do not apply to direct SQL tools. The view is `security_invoker = true`, scoped by RLS on `org_id`, granted `SELECT` to `marula_app`, and read-only.

## Example

```sql
SELECT day, availability_status, sum(expected_minutes) AS expected_minutes
FROM ops.v1_utilisation_capacity_daily
WHERE day >= $1 AND day < $2
GROUP BY day, availability_status
ORDER BY day;
```
