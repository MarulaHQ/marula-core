---
description: "The documented read model is a stable, versioned set of SQL views over operational data — the supported interface for direct SQL access and external…"
---

# Read model view catalog

The documented read model is a stable, versioned set of SQL views over
operational data — the supported interface for direct SQL access and
external reporting tools. "Your database" is a promise, but the promise
attaches to the views, not the physical tables.

Authoritative per-view docs live in
[`docs/reference/read-model.md`](../../reference/read-model.md). The invoice
views (`v1_invoices`, `v1_invoice_lines`) expose the org `base_currency` plus
the locked FX snapshot columns (`fx_rate_used`, `fx_rate_date`, `fx_source`,
`base_total_minor` / `base_amount_minor`), appended at the end of each v1
column list. `v1_client_margin` appends `unconverted_invoice_minor`,
`unconverted_currency`, `unconverted_invoice_count` and
`unconverted_credit_count`; foreign documents without a snapshot contribute
zero revenue and are reported in an explicit unconverted column rather than
converted at read time.

- [Analytics metric definitions](analytics-metrics.md) — currency, rounding, time-bucket and cohort rules shared by the analytics marts
- [v1-board-statuses](../../reference/read-model/v1-board-statuses.md)
- [v1-client-cohort-facts](../../reference/read-model/v1-client-cohort-facts.md)
- [v1-client-lifecycle](../../reference/read-model/v1-client-lifecycle.md)
- [v1-client-lifecycle-events](../../reference/read-model/v1-client-lifecycle-events.md)
- [v1-clients](../../reference/read-model/v1-clients.md)
- [v1-contacts](../../reference/read-model/v1-contacts.md)
- [v1-contract-revenue-versions](../../reference/read-model/v1-contract-revenue-versions.md)
- [v1-contract-revenue-movements](../../reference/read-model/v1-contract-revenue-movements.md)
- [v1-contract-revenue-coverage](../../reference/read-model/v1-contract-revenue-coverage.md)
- [v1-first-response](../../reference/read-model/v1-first-response.md)
- [v1-fx-reconciliation](../../reference/read-model/v1-fx-reconciliation.md)
- [v1-gap-days](../../reference/read-model/v1-gap-days.md)
- [v1-invoice-lines](../../reference/read-model/v1-invoice-lines.md)
- [v1-invoice-payment-facts](../../reference/read-model/v1-invoice-payment-facts.md)
- [v1-invoices](../../reference/read-model/v1-invoices.md)
- [v1-profitability-cost-facts](../../reference/read-model/v1-profitability-cost-facts.md)
- [v1-profitability-daily](../../reference/read-model/v1-profitability-daily.md)
- [v1-profitability-revenue-facts](../../reference/read-model/v1-profitability-revenue-facts.md)
- [v1-sites](../../reference/read-model/v1-sites.md)
- [v1-sla-outcomes](../../reference/read-model/v1-sla-outcomes.md)
- [v1-tickets](../../reference/read-model/v1-tickets.md)
- [v1-team-membership](../../reference/read-model/v1-team-membership.md)
- [v1-time-entries](../../reference/read-model/v1-time-entries.md)
- [v1-utilisation-activity-daily](../../reference/read-model/v1-utilisation-activity-daily.md)
- [v1-utilisation-capacity-daily](../../reference/read-model/v1-utilisation-capacity-daily.md)
- [v1-undo-stacks](../../reference/read-model/v1-undo-stacks.md)

The in-app report builder draws its field catalog from the same `ops.v1_*`
views; external BI stays parity-via-REST (ADR 0001). The analytics
marts (0281) are registered in the builder catalog with named measures, grain,
coverage notes and access gates, and are published as a machine-readable
dataset manifest at `GET /api/report-catalog/datasets`.
