# `ops.v1_profitability_revenue_facts`

> Contract level **v1** · introduced 0281 (issue #423, ADR 0040)
> Binding rules and metric definitions live in the [read-model index](../read-model.md) and [analytics metrics](../analytics-metrics.md).

One row per revenue document fact: each issued/paid invoice as a positive fact and each issued credit note as a negative fact. Original and base amounts are both kept with the locked FX status.

## Grain and time anchor

`fact_kind, fact_id` (invoice or credit document).

Time anchor: `occurred_on` (UTC date: invoice `issued_at` or credit-note `created_at` UTC date).

## Columns (in contract order)

| # | Column | Type | Notes |
|---|---|---|---|
| 1 | `org_id` | uuid | Owning organization (RLS seam). |
| 2 | `fact_id` | uuid | Invoice or credit-note id. |
| 3 | `fact_kind` | text | `invoice` or `credit`. |
| 4 | `document_id` | uuid | Document id. |
| 5 | `document_number` | text | Document number. |
| 6 | `document_status` | text | `issued`, `paid` or credit `issued`. |
| 7 | `client_id` | uuid | Client. |
| 8 | `client_name` | text | Client name. |
| 9 | `contract_id` | uuid | Contract (NULL for some credits). |
| 10 | `contract_name` | text | Contract name. |
| 11 | `service_type` | text | Single invoice-line kind, `mixed`, `unclassified`, or `credit`. |
| 12 | `occurred_on` | date | UTC event date. |
| 13 | `currency` | text | Original document currency. |
| 14 | `original_amount_minor` | bigint | Signed original-currency amount. |
| 15 | `base_currency` | text | Org base currency. |
| 16 | `base_amount_minor` | bigint | Signed base amount, NULL when unconverted. |
| 17 | `fx_rate_used` | numeric | Locked snapshot rate, NULL for base/unconverted. |
| 18 | `fx_rate_date` | date | Snapshot rate date. |
| 19 | `fx_source` | text | Snapshot rate source. |
| 20 | `fx_status` | text | `base`, `converted` or `unconverted`. |
| 21 | `is_credit` | boolean | True for credit notes. |

## Semantics

- Draft and void invoices are excluded, and so are draft and void credit notes.
- Base currency uses the document total. Foreign invoices and foreign credit notes each use their own locked snapshot. A foreign credit note with no snapshot is `unconverted` with base_amount_minor NULL and never borrows the issuing invoice's rate.
- Never sum original amounts across currencies. Filter `fx_status <> 'unconverted'` (or surface unconverted counts) for a base total.

## Access and coverage

In-app report access requires `reporting:view`, `invoicing:view` and `financial:read`. These RBAC gates do not apply to direct SQL tools. The view is `security_invoker = true`, scoped by RLS on `org_id`, granted `SELECT` to `marula_app`, and read-only.

## Example

```sql
SELECT occurred_on, client_id, service_type, fx_status,
       sum(base_amount_minor) AS revenue_base_minor
FROM ops.v1_profitability_revenue_facts
WHERE occurred_on >= $1 AND occurred_on < $2
GROUP BY occurred_on, client_id, service_type, fx_status
ORDER BY occurred_on;
```
