# `ops.v1_invoice_payment_facts`

> Contract level **v1** · introduced 0281 (issue #423, ADR 0040)
> Binding rules and metric definitions live in the [read-model index](../read-model.md) and [analytics metrics](../analytics-metrics.md).

Money-event fact view for BI exports: issued or paid invoices, issued credit notes and received payments, each carrying its original and base amounts plus the locked FX snapshot and document status.

## Grain and time anchor

`fact_kind, fact_id` (invoice, credit_note or payment).

Time anchor: `occurred_on` (UTC date the invoice was issued, the credit note created or the payment received).

## Columns (in contract order)

| # | Column | Type | Notes |
|---|---|---|---|
| 1 | `org_id` | uuid | Owning organization (RLS seam). |
| 2 | `fact_id` | uuid | Invoice, credit-note or payment id. |
| 3 | `fact_kind` | text | `invoice`, `credit_note` or `payment`. |
| 4 | `invoice_id` | uuid | Invoice id (for a credit, the issuing invoice when present). |
| 5 | `invoice_number` | text | Invoice number. |
| 6 | `client_id` | uuid | Client. |
| 7 | `client_name` | text | Client name. |
| 8 | `contract_id` | uuid | Contract. |
| 9 | `currency` | text | Original currency. |
| 10 | `base_currency` | text | Org base currency. |
| 11 | `original_amount_minor` | bigint | Signed original amount (credits negative). |
| 12 | `base_amount_minor` | bigint | Signed base amount, NULL when unconverted. |
| 13 | `fx_rate_used` | numeric | Locked snapshot rate. |
| 14 | `fx_rate_date` | date | Snapshot date. |
| 15 | `fx_source` | text | Snapshot source. |
| 16 | `fx_status` | text | `base`, `converted` or `unconverted`. |
| 17 | `occurred_on` | date | UTC event date. |
| 18 | `document_status` | text | Invoice/credit status at read time. |
| 19 | `reference` | text | Document number or payment provider reference. |

## Semantics

- Credits are signed negative and payments are positive. A consumer summing base_amount_minor over invoices, credits and payments in one query would conflate revenue and cash, so group by fact_kind.
- Base currency uses each document's own locked snapshot. A foreign invoice, credit note or payment with no snapshot is `unconverted`, and a credit note never borrows the issuing invoice's rate.
- Mixed original currencies must not be summed into a base total. Use base_amount_minor and surface unconverted rows.

## Access and coverage

In-app report access requires `reporting:view`, `invoicing:view` and `financial:read`. These RBAC gates do not apply to direct SQL tools. The view is `security_invoker = true`, scoped by RLS on `org_id`, granted `SELECT` to `marula_app`, and read-only.

## Example

```sql
SELECT occurred_on, fact_kind, currency, fx_status,
       sum(original_amount_minor) AS original_minor,
       sum(base_amount_minor) AS base_minor
FROM ops.v1_invoice_payment_facts
WHERE occurred_on >= $1 AND occurred_on < $2
GROUP BY occurred_on, fact_kind, currency, fx_status
ORDER BY occurred_on;
```
