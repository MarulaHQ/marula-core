# `ops.v1_client_margin`

> Contract level **v1** · introduced 0188
> Binding rules live on the [read-model index](../read-model.md).

One row per client per money event: the revenue an invoice or credit note
books, and the cost of the time the client consumed. Its date column is
`period_day`, so a window over it becomes one row per client per period — that
rollup is the `client_margin` report.

This view is the only read model with **no personal dimension**. Margin belongs
to a client, not to a staff member, so RBAC self-scoping cannot apply to it.
Access is a permission: the report route requires `invoicing:view`, and the
report builder refuses stored specs on this view.

## Columns (in contract order)

| # | Column | Type | Nullable | Notes |
|---|---|---|---|---|
| 1 | `org_id` | uuid | no | owning org (RLS seam) |
| 2 | `client_id` | uuid | no | client the money belongs to |
| 3 | `client_name` | text | no | denormalized client name |
| 4 | `period_day` | date | no | event date: invoice issue date, credit-note creation date in UTC, or the entry's UTC work day |
| 5 | `revenue_minor` | bigint | no | base-currency revenue. Negative for a credit note |
| 6 | `cost_minor` | bigint | yes | costed labour for the event. NULL when no rate resolved |
| 7 | `costed_minutes` | integer | no | minutes priced into `cost_minor` |
| 8 | `uncosted_minutes` | integer | no | minutes with no rate. Never priced at zero |
| 9 | `margin_minor` | bigint | yes | `revenue_minor − COALESCE(cost_minor, 0)`. NULL when `cost_minor` is NULL or either unconverted bucket is non-zero |
| 10 | `unconverted_credit_minor` | bigint | no | credit notes in a non-base currency with no locked snapshot of their own |
| 11 | `unconverted_invoice_minor` | bigint | no | invoices in a non-base currency with no locked snapshot |
| 12 | `unconverted_currency` | text | yes | original currency of the unconverted amount on this row, NULL when neither bucket is non-zero |
| 13 | `unconverted_invoice_count` | integer | no | 1 for an invoice row with no locked snapshot, else 0; safe to sum as a count |
| 14 | `unconverted_credit_count` | integer | no | 1 for a credit-note row with no locked snapshot, else 0; safe to sum as a count |

## What counts

- **Revenue**: invoices with status `issued` or `paid`, dated by `issued_at`.
  `draft` is not revenue yet and `void` never was. A base-currency document
  contributes `total_minor`. A foreign document contributes its locked
  `base_total_minor`. A foreign document with no snapshot contributes 0 to
  revenue and its original amount lands in `unconverted_invoice_minor`.
- **Credit notes**: status `issued`, dated by `created_at`, subtracted. A base
  credit contributes `-total_minor`. A foreign credit contributes the negation
  of its own locked `base_total_minor`. A foreign credit with no snapshot
  contributes 0 to revenue and its original amount lands in
  `unconverted_credit_minor`. The view never borrows the issuing invoice's rate
  and never mixes original and base amounts in one sum. Each unconverted bucket
  is the original-currency amount of one event, and `unconverted_currency`
  names its currency on the same row. Keep currencies separate when
  aggregating and never add those amounts across currencies or into a base
  total. `margin_minor` is NULL when either unconverted bucket is non-zero.
- **Time**: every entry attributed to a client, billable or not. Cost is
  incurred by the work, not by its billing classification or by an approval
  having been recorded. Entries with no client (internal work, or project time
  on a project without a client) cannot be attributed and are absent. The report's totals are the sum of
  its rows, so the two never disagree.
- **Cost**: `minutes × hourly rate`, rounded once per entry half up —
  `(minutes × rate + 30) / 60`, the same rule core-billing prices labour with.
  Rounding per entry is why a client's total is the sum of the same integer
  cents the org total is.

## Cost rates

Two columns hold the rate, both nullable, both in org base-currency minor units
per hour:

- `users.cost_rate_minor` — the person's rate.
- `orgs.default_cost_rate_minor` — the org fallback.

A NULL user rate falls back to the org default. When both are NULL the entry's
minutes are `uncosted_minutes`, `cost_minor` is NULL and `margin_minor` is NULL.
Unknown cost is never read as zero: a client whose work cannot be costed has no
margin to report, and the report says so.

## Example

Revenue, cost and margin for one month, with uncosted work surfaced:

```sql
SELECT client_name,
       SUM(revenue_minor)   AS revenue_minor,
       SUM(cost_minor)      AS cost_minor,
       SUM(uncosted_minutes) AS uncosted_minutes,
       SUM(unconverted_credit_count) AS unconverted_credit_count,
       SUM(unconverted_invoice_count) AS unconverted_invoice_count,
       CASE WHEN SUM(uncosted_minutes) = 0
              AND SUM(unconverted_credit_count) = 0
              AND SUM(unconverted_invoice_count) = 0
            THEN SUM(revenue_minor) - SUM(cost_minor) END AS margin_minor
FROM ops.v1_client_margin
WHERE org_id = $1
  AND period_day >= DATE '2026-06-01'
  AND period_day <  DATE '2026-07-01'
GROUP BY client_id, client_name
ORDER BY margin_minor DESC NULLS LAST;
```

To inspect original-currency amounts, group by `unconverted_currency` instead of summing
the amounts across currencies. `unconverted_credit_count` and
`unconverted_invoice_count` give currency-safe counts for credit and invoice rows.

A client with cost and no invoice appears with a negative `margin_minor`. That
is the point of the view: starting from the invoice list would hide it.
