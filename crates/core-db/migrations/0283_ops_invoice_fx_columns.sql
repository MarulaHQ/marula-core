-- Migration 0283: append FX/base snapshot columns to the invoice read models.
--
-- Issue #425. `ops.v1_invoices` and `ops.v1_invoice_lines` are v1 contracts:
-- changes are additive-only, so the existing column names, types and order
-- stay byte-stable and the new columns append at the end (0059 policy).
-- `base_currency` comes from the org row (0282 does not copy a base onto each
-- document; the org base-change guard refuses a change while snapshots or
-- base-denominated money exist). The snapshot columns are NULL for
-- base-currency documents and all-or-nothing for foreign-currency documents.
-- `ops.v1_fx_reconciliation` is unchanged.

CREATE OR REPLACE VIEW ops.v1_invoices WITH (security_invoker = true) AS
SELECT i.id,
       i.org_id,
       i.run_id,
       r.number AS run_number,
       i.client_id,
       cl.name AS client_name,
       i.contract_id,
       i.number,
       i.status,
       i.currency,
       i.period_from,
       i.period_to,
       i.issued_at,
       i.due_on,
       i.total_minor,
       i.total_paid_minor,
       i.total_minor - i.total_paid_minor AS balance_minor,
       i.dunning_state,
       i.dunning_updated_at,
       i.created_by,
       i.created_at,
       i.updated_at,
       o.base_currency,
       i.fx_rate_used,
       i.fx_rate_date,
       i.fx_source,
       i.base_total_minor
FROM invoices i
JOIN clients cl ON cl.id = i.client_id
JOIN orgs o ON o.id = i.org_id
LEFT JOIN invoice_runs r ON r.id = i.run_id;

CREATE OR REPLACE VIEW ops.v1_invoice_lines WITH (security_invoker = true) AS
SELECT l.id,
       l.org_id,
       l.invoice_id,
       i.number AS invoice_number,
       i.client_id,
       l.contract_id,
       l.kind,
       l.description,
       l.period_start,
       l.period_end,
       l.quantity_minutes,
       l.unit_amount_minor,
       l.amount_minor,
       i.currency,
       l.position,
       o.base_currency,
       l.fx_rate_used,
       l.fx_rate_date,
       l.fx_source,
       l.base_amount_minor
FROM invoice_lines l
JOIN invoices i ON i.id = l.invoice_id
JOIN orgs o ON o.id = l.org_id;

GRANT SELECT ON ops.v1_invoices, ops.v1_invoice_lines TO meridian_app;
GRANT SELECT ON ops.v1_invoices, ops.v1_invoice_lines TO marula_app;
