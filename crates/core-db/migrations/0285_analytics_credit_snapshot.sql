-- Migration 0285: analytics credit facts read the credit note's own locked
-- snapshot instead of borrowing the issuing invoice's rate.
--
-- Issue #425. Migration 0282 gave credit notes their own immutable FX snapshot
-- (fx_rate_used, fx_rate_date, fx_source, base_total_minor), and 0284 made
-- client margin and the accounting package use it. The two analytics views
-- created by 0281 still converted a foreign credit through the issuing
-- invoice, so a free-standing credit with an explicit rate appeared as
-- unconverted and a credit with its own snapshot could disagree with the
-- credit document. This migration replaces both views with the same columns
-- and types; only the credit-note branches change. Invoices, payments, labour
-- and costs keep their definitions.
--
-- Additive for consumers: no column is added, removed or retyped.

CREATE OR REPLACE VIEW ops.v1_profitability_revenue_facts WITH (security_invoker = true) AS
SELECT i.org_id,
       i.id AS fact_id,
       'invoice'::text AS fact_kind,
       i.id AS document_id,
       i.number AS document_number,
       i.status AS document_status,
       i.client_id,
       cl.name AS client_name,
       i.contract_id,
       ct.name AS contract_name,
       svc.service_type,
       i.issued_at AS occurred_on,
       i.currency,
       i.total_minor::bigint AS original_amount_minor,
       o.base_currency,
       CASE
         WHEN i.currency = o.base_currency THEN i.total_minor
         WHEN i.base_total_minor IS NOT NULL THEN i.base_total_minor
         WHEN i.fx_rate_used IS NOT NULL
           THEN fx_half_even_div(i.total_minor::numeric * i.fx_rate_used, 1)
       END::bigint AS base_amount_minor,
       i.fx_rate_used,
       i.fx_rate_date,
       i.fx_source,
       CASE
         WHEN i.currency = o.base_currency THEN 'base'
         WHEN i.base_total_minor IS NOT NULL OR i.fx_rate_used IS NOT NULL THEN 'converted'
         ELSE 'unconverted'
       END AS fx_status,
       false AS is_credit
FROM invoices i
JOIN orgs o ON o.id = i.org_id
JOIN clients cl ON cl.id = i.client_id
LEFT JOIN contracts ct ON ct.id = i.contract_id
LEFT JOIN LATERAL (
  SELECT CASE
           WHEN count(*) = 0 THEN 'unclassified'
           WHEN count(DISTINCT il.kind) = 1 THEN min(il.kind)
           ELSE 'mixed'
         END AS service_type
  FROM invoice_lines il
  WHERE il.invoice_id = i.id
) svc ON TRUE
WHERE i.status IN ('issued', 'paid')

UNION ALL

SELECT cn.org_id,
       cn.id AS fact_id,
       'credit'::text AS fact_kind,
       cn.id AS document_id,
       cn.number AS document_number,
       cn.status AS document_status,
       cn.client_id,
       cl.name AS client_name,
       inv.contract_id,
       ct.name AS contract_name,
       'credit'::text AS service_type,
       (cn.created_at AT TIME ZONE 'UTC')::date AS occurred_on,
       cn.currency,
       (-cn.total_minor)::bigint AS original_amount_minor,
       o.base_currency,
       CASE
         WHEN cn.currency = o.base_currency THEN -cn.total_minor
         WHEN cn.base_total_minor IS NOT NULL THEN -cn.base_total_minor
         WHEN cn.fx_rate_used IS NOT NULL
           THEN -fx_half_even_div(cn.total_minor::numeric * cn.fx_rate_used, 1)
       END::bigint AS base_amount_minor,
       cn.fx_rate_used,
       cn.fx_rate_date,
       cn.fx_source,
       CASE
         WHEN cn.currency = o.base_currency THEN 'base'
         WHEN cn.base_total_minor IS NOT NULL OR cn.fx_rate_used IS NOT NULL THEN 'converted'
         ELSE 'unconverted'
       END AS fx_status,
       true AS is_credit
FROM credit_notes cn
JOIN orgs o ON o.id = cn.org_id
JOIN clients cl ON cl.id = cn.client_id
LEFT JOIN invoices inv ON inv.id = cn.issued_against_invoice_id
LEFT JOIN contracts ct ON ct.id = inv.contract_id
WHERE cn.status = 'issued';

-- One row per cost fact: labour time entry, ticket expense, or ticket cost
-- line. Labour keeps the existing per-entry half-up cents rule
-- `(minutes * rate + 30) / 60`; a missing rate is `uncosted` with NULL base
-- cost, never zero. Expenses/cost lines use their locked FX snapshot and are

CREATE OR REPLACE VIEW ops.v1_invoice_payment_facts WITH (security_invoker = true) AS
SELECT i.org_id,
       i.id AS fact_id,
       'invoice'::text AS fact_kind,
       i.id AS invoice_id,
       i.number AS invoice_number,
       i.client_id,
       cl.name AS client_name,
       i.contract_id,
       i.currency,
       o.base_currency,
       i.total_minor::bigint AS original_amount_minor,
       CASE
         WHEN i.currency = o.base_currency THEN i.total_minor
         WHEN i.base_total_minor IS NOT NULL THEN i.base_total_minor
         WHEN i.fx_rate_used IS NOT NULL
           THEN fx_half_even_div(i.total_minor::numeric * i.fx_rate_used, 1)
       END::bigint AS base_amount_minor,
       i.fx_rate_used,
       i.fx_rate_date,
       i.fx_source,
       CASE
         WHEN i.currency = o.base_currency THEN 'base'
         WHEN i.base_total_minor IS NOT NULL OR i.fx_rate_used IS NOT NULL THEN 'converted'
         ELSE 'unconverted'
       END AS fx_status,
       i.issued_at AS occurred_on,
       i.status AS document_status,
       i.number AS reference
FROM invoices i
JOIN orgs o ON o.id = i.org_id
JOIN clients cl ON cl.id = i.client_id
WHERE i.status IN ('issued', 'paid')

UNION ALL

SELECT cn.org_id,
       cn.id AS fact_id,
       'credit_note'::text AS fact_kind,
       cn.issued_against_invoice_id AS invoice_id,
       inv.number AS invoice_number,
       cn.client_id,
       cl.name AS client_name,
       inv.contract_id,
       cn.currency,
       o.base_currency,
       (-cn.total_minor)::bigint AS original_amount_minor,
       CASE
         WHEN cn.currency = o.base_currency THEN -cn.total_minor
         WHEN cn.base_total_minor IS NOT NULL THEN -cn.base_total_minor
         WHEN cn.fx_rate_used IS NOT NULL
           THEN -fx_half_even_div(cn.total_minor::numeric * cn.fx_rate_used, 1)
       END::bigint AS base_amount_minor,
       cn.fx_rate_used,
       cn.fx_rate_date,
       cn.fx_source,
       CASE
         WHEN cn.currency = o.base_currency THEN 'base'
         WHEN cn.base_total_minor IS NOT NULL OR cn.fx_rate_used IS NOT NULL THEN 'converted'
         ELSE 'unconverted'
       END AS fx_status,
       (cn.created_at AT TIME ZONE 'UTC')::date AS occurred_on,
       cn.status AS document_status,
       cn.number AS reference
FROM credit_notes cn
JOIN orgs o ON o.id = cn.org_id
JOIN clients cl ON cl.id = cn.client_id
LEFT JOIN invoices inv ON inv.id = cn.issued_against_invoice_id
WHERE cn.status = 'issued'

UNION ALL

SELECT p.org_id,
       p.id AS fact_id,
       'payment'::text AS fact_kind,
       p.invoice_id,
       i.number AS invoice_number,
       i.client_id,
       cl.name AS client_name,
       i.contract_id,
       p.currency,
       o.base_currency,
       p.amount_minor::bigint AS original_amount_minor,
       CASE
         WHEN p.currency = o.base_currency THEN p.amount_minor
         WHEN p.base_amount_minor IS NOT NULL THEN p.base_amount_minor
         WHEN p.fx_rate_used IS NOT NULL
           THEN fx_half_even_div(p.amount_minor::numeric * p.fx_rate_used, 1)
       END::bigint AS base_amount_minor,
       p.fx_rate_used,
       p.fx_rate_date,
       p.fx_source,
       CASE
         WHEN p.currency = o.base_currency THEN 'base'
         WHEN p.base_amount_minor IS NOT NULL OR p.fx_rate_used IS NOT NULL THEN 'converted'
         ELSE 'unconverted'
       END AS fx_status,
       (p.received_at AT TIME ZONE 'UTC')::date AS occurred_on,
       i.status AS document_status,
       COALESCE(p.provider_ref, p.provider) AS reference
FROM invoice_payments p
JOIN invoices i ON i.id = p.invoice_id
JOIN orgs o ON o.id = p.org_id
JOIN clients cl ON cl.id = i.client_id;

