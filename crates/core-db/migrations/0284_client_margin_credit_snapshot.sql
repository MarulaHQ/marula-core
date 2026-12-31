-- Migration 0284: client margin uses locked snapshots only, never borrowed
-- or invented rates, and marks unconverted rows explicitly.
--
-- Issue #425. The 0188 view converted a foreign credit note at its issuing
-- invoice's rate and treated `COALESCE(base_total_minor, total_minor)` as
-- base even for a foreign invoice with a NULL snapshot. Both mixed original
-- currencies into base totals silently. Credit notes now carry their own
-- immutable snapshot (0282), so the view uses that; a foreign row without a
-- snapshot contributes 0 to revenue and its original amount lands in an
-- explicit unconverted bucket. Existing columns keep their order and types;
-- `unconverted_invoice_minor`, `unconverted_currency`,
-- `unconverted_invoice_count` and `unconverted_credit_count` append at the
-- end (v1 additive policy) so consumers can keep the original unconverted
-- amounts separate by currency and count unconverted events without summing
-- money across currencies.

CREATE OR REPLACE VIEW ops.v1_client_margin WITH (security_invoker = true) AS
SELECT f.org_id,
       f.client_id,
       cl.name AS client_name,
       f.period_day,
       f.revenue_minor,
       f.cost_minor,
       f.costed_minutes,
       f.uncosted_minutes,
       CASE
         WHEN f.unconverted_credit_minor = 0 AND f.unconverted_invoice_minor = 0
           THEN f.revenue_minor - COALESCE(f.cost_minor, 0)
       END AS margin_minor,
       f.unconverted_credit_minor,
       f.unconverted_invoice_minor,
       f.unconverted_currency,
       f.unconverted_invoice_count,
       f.unconverted_credit_count
FROM (
  -- Invoiced revenue: issued or paid documents, base-currency amount from
  -- the locked snapshot. A foreign document with no snapshot is not base
  -- money: revenue 0 and its original amount is reported as unconverted.
  SELECT i.org_id,
         i.client_id,
         i.issued_at AS period_day,
         CASE
           WHEN i.currency = o.base_currency THEN i.total_minor
           WHEN i.base_total_minor IS NOT NULL THEN i.base_total_minor
           ELSE 0::bigint
         END AS revenue_minor,
         0::bigint AS cost_minor,
         0 AS costed_minutes,
         0 AS uncosted_minutes,
         0::bigint AS unconverted_credit_minor,
         CASE
           WHEN i.currency <> o.base_currency AND i.base_total_minor IS NULL
             THEN i.total_minor
           ELSE 0::bigint
         END AS unconverted_invoice_minor,
         CASE
           WHEN i.currency <> o.base_currency AND i.base_total_minor IS NULL
             THEN i.currency
           ELSE NULL::text
         END AS unconverted_currency,
         CASE
           WHEN i.currency <> o.base_currency AND i.base_total_minor IS NULL
             THEN 1
           ELSE 0
         END AS unconverted_invoice_count,
         0 AS unconverted_credit_count
  FROM invoices i
  JOIN orgs o ON o.id = i.org_id
  WHERE i.status IN ('issued', 'paid')

  UNION ALL

  -- Credit notes: negative revenue from their own locked snapshot.
  SELECT cn.org_id,
         cn.client_id,
         CAST(cn.created_at AT TIME ZONE 'UTC' AS date) AS period_day,
         -CASE
            WHEN cn.currency = o.base_currency THEN cn.total_minor
            WHEN cn.base_total_minor IS NOT NULL THEN cn.base_total_minor
            ELSE 0::bigint
          END AS revenue_minor,
         0::bigint AS cost_minor,
         0 AS costed_minutes,
         0 AS uncosted_minutes,
         CASE
           WHEN cn.currency <> o.base_currency AND cn.base_total_minor IS NULL
             THEN cn.total_minor
           ELSE 0::bigint
         END AS unconverted_credit_minor,
         0::bigint AS unconverted_invoice_minor,
         CASE
           WHEN cn.currency <> o.base_currency AND cn.base_total_minor IS NULL
             THEN cn.currency
           ELSE NULL::text
         END AS unconverted_currency,
         0 AS unconverted_invoice_count,
         CASE
           WHEN cn.currency <> o.base_currency AND cn.base_total_minor IS NULL
             THEN 1
           ELSE 0
         END AS unconverted_credit_count
  FROM credit_notes cn
  JOIN orgs o ON o.id = cn.org_id
  WHERE cn.status = 'issued'

  UNION ALL

  -- Costed time: every client-attributed entry, at the user rate or the org
  -- default. Rounded once per entry, half up, exactly like core-billing
  -- prorate: (minutes * rate + 30) / 60.
  SELECT te.org_id,
         te.client_id,
         te.day_utc AS period_day,
         0::bigint AS revenue_minor,
         CASE WHEN r.rate_minor IS NOT NULL
              THEN ((te.minutes::bigint * r.rate_minor) + 30) / 60
         END AS cost_minor,
         CASE WHEN r.rate_minor IS NOT NULL THEN te.minutes ELSE 0 END AS costed_minutes,
         CASE WHEN r.rate_minor IS NULL THEN te.minutes ELSE 0 END AS uncosted_minutes,
         0::bigint AS unconverted_credit_minor,
         0::bigint AS unconverted_invoice_minor,
         NULL::text AS unconverted_currency,
         0 AS unconverted_invoice_count,
         0 AS unconverted_credit_count
  FROM ops.v1_time_entries te
  LEFT JOIN users u ON u.id = te.user_id
  LEFT JOIN orgs o ON o.id = te.org_id
  CROSS JOIN LATERAL (
    SELECT COALESCE(u.cost_rate_minor, o.default_cost_rate_minor)::bigint AS rate_minor
  ) r
  WHERE te.client_id IS NOT NULL
) f
LEFT JOIN clients cl ON cl.id = f.client_id;

GRANT SELECT ON ops.v1_client_margin TO meridian_app;
GRANT SELECT ON ops.v1_client_margin TO marula_app;
