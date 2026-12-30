# `ops.v1_profitability_daily`

> Contract level **v1** · introduced 0281 (issue #423, ADR 0040)
> Binding rules and metric definitions live in the [read-model index](../read-model.md) and [analytics metrics](../analytics-metrics.md).

Daily profitability rollup by organization, UTC day, client, contract and service type. Revenue and cost sums include only converted/base and costed rows; a group with unknown facts has a NULL margin and explicit unknown counters.

## Grain and time anchor

`org_id, day, client_id, contract_id, service_type`.

Time anchor: `day` (UTC date).

## Columns (in contract order)

| # | Column | Type | Notes |
|---|---|---|---|
| 1 | `org_id` | uuid | Owning organization (RLS seam). |
| 2 | `day` | date | UTC date. |
| 3 | `client_id` | uuid | Client (NULL bucket allowed). |
| 4 | `client_name` | text | Client name. |
| 5 | `contract_id` | uuid | Contract (NULL for non-contract/unattributed). |
| 6 | `service_type` | text | Service type bucket. |
| 7 | `revenue_base_minor` | bigint | Converted/base revenue only. |
| 8 | `cost_base_minor` | bigint | Costed/base cost only. |
| 9 | `margin_base_minor` | bigint | Revenue minus cost; NULL when any unknown fact is present. |
| 10 | `unconverted_revenue_count` | bigint | Count of unconverted revenue facts in the group. |
| 11 | `unknown_cost_count` | bigint | Count of uncosted/unconverted cost facts. |
| 12 | `costed_minutes` | integer | Costed labour minutes. |
| 13 | `uncosted_minutes` | integer | Uncosted labour minutes. |

## Semantics

- Totals are the sum of converted/base facts. A row with `unconverted_revenue_count > 0` or `unknown_cost_count > 0` has a NULL `margin_base_minor`; do not treat that NULL as zero.
- `margin_base_minor` is a row-grain value. When grouping across rows, compute margin from `sum(revenue_base_minor) - sum(cost_base_minor)` and return NULL when either summed unknown counter is positive; a plain sum of `margin_base_minor` skips NULL rows and hides missing facts.
- Totals across groups equal the sum of detail facts for the same filters and grain.

## Access and coverage

In-app report access requires `reporting:view`, `invoicing:view` and `financial:read`; these RBAC gates do not apply to direct SQL tools. The view is `security_invoker = true`, scoped by RLS on `org_id`, granted `SELECT` to `marula_app`, and read-only.

## Example

```sql
SELECT day, client_id,
       sum(revenue_base_minor) AS revenue_base_minor,
       sum(cost_base_minor) AS cost_base_minor,
       CASE WHEN sum(unconverted_revenue_count) = 0
              AND sum(unknown_cost_count) = 0
            THEN (sum(revenue_base_minor) - sum(cost_base_minor))::bigint
       END AS margin_base_minor,
       sum(unconverted_revenue_count) AS unconverted_revenue_count,
       sum(unknown_cost_count) AS unknown_cost_count
FROM ops.v1_profitability_daily
WHERE day >= $1 AND day < $2
GROUP BY day, client_id
ORDER BY day, client_id;
```
