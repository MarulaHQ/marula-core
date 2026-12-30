# `ops.v1_profitability_cost_facts`

> Contract level **v1** · introduced 0281 (issue #423, ADR 0040)
> Binding rules and metric definitions live in the [read-model index](../read-model.md) and [analytics metrics](../analytics-metrics.md).

One row per cost fact: labour time entry, ticket expense or ticket cost line. The view keeps costed/uncosted/unconverted states explicit instead of pricing unknown cost at zero.

## Grain and time anchor

`fact_kind, fact_id` (labour, expense or cost_line).

Time anchor: `occurred_on` (UTC date of the time entry, expense incurred_at or cost-line created_at).

## Columns (in contract order)

| # | Column | Type | Notes |
|---|---|---|---|
| 1 | `org_id` | uuid | Owning organization (RLS seam). |
| 2 | `fact_id` | uuid | Source fact id. |
| 3 | `fact_kind` | text | `labour`, `expense` or `cost_line`. |
| 4 | `occurred_on` | date | UTC event date. |
| 5 | `client_id` | uuid | Client (NULL if unattributed). |
| 6 | `client_name` | text | Client name. |
| 7 | `contract_id` | uuid | Contract when the cost is linked to an invoice line/contract; NULL for unattributed cost. |
| 8 | `user_id` | uuid | Staff user (labour) or actor. |
| 9 | `user_display_name` | text | User display name. |
| 10 | `service_type` | text | Time-category slug/legacy/`uncategorized` for labour; `expense` or `cost_line`. |
| 11 | `description` | text | Work type or expense/cost-line description. |
| 12 | `currency` | text | Original currency (base currency for labour). |
| 13 | `original_amount_minor` | bigint | Original-currency cost; NULL when labour is uncosted. |
| 14 | `base_currency` | text | Org base currency. |
| 15 | `base_amount_minor` | bigint | Base cost; NULL for uncosted or unconverted. |
| 16 | `fx_rate_used` | numeric | Locked snapshot rate. |
| 17 | `fx_rate_date` | date | Snapshot rate date. |
| 18 | `fx_source` | text | Snapshot rate source. |
| 19 | `fx_status` | text | `base`, `converted` or `unconverted`. |
| 20 | `cost_status` | text | `costed`, `uncosted` (missing rate) or `unconverted` (missing FX). |
| 21 | `billable` | boolean | Source billable flag. |
| 22 | `costed_minutes` | integer | Labour minutes priced at a rate. |
| 23 | `uncosted_minutes` | integer | Labour minutes with no rate. |

## Semantics

- Labour cost is `(minutes * resolved_rate + 30) / 60` in base currency, rounded once per entry. Resolved rate is user `cost_rate_minor`, else org `default_cost_rate_minor`; NULL is `uncosted`.
- Expense amounts use their locked snapshot; cost-line totals use half-even quantity × unit cost then the snapshot. Foreign rows with no snapshot are `unconverted`.
- Unattributed time remains visible with `client_id IS NULL`; inventories or cost layers not attributable to a ticket/client are outside this mart.

## Access and coverage

In-app report access requires `reporting:view`, `invoicing:view` and `financial:read`; these RBAC gates do not apply to direct SQL tools. The view is `security_invoker = true`, scoped by RLS on `org_id`, granted `SELECT` to `marula_app`, and read-only.

## Example

```sql
SELECT occurred_on, fact_kind, cost_status,
       sum(base_amount_minor) AS cost_base_minor,
       sum(costed_minutes) AS costed_minutes,
       sum(uncosted_minutes) AS uncosted_minutes
FROM ops.v1_profitability_cost_facts
WHERE occurred_on >= $1 AND occurred_on < $2
GROUP BY occurred_on, fact_kind, cost_status
ORDER BY occurred_on;
```
