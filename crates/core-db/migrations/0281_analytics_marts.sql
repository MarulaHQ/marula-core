-- Migration 0281: curated analytics marts (issue #423; ADR 0040).
--
-- Plain, read-only, security_invoker views over source records and the #527
-- lifecycle/recurring-revenue facts. Every view keeps `org_id` as its tenancy
-- seam and is granted SELECT to `marula_app`. No physical table is exposed as
-- the analytics interface, and no existing `ops.v1_*` view is altered.
--
-- Metric definitions, grain, rounding, currency and timezone rules live in
-- `docs/reference/analytics-metrics.md` and `docs/adr/0040-analytics-marts.md`.
-- These views are additive: a later breaking change ships `ops.v2_*`.

-- Supporting source indexes for the mart predicates. Plain CREATE INDEX
-- holds a SHARE lock on the source table until this migration commits (the
-- runner wraps one file in a transaction, where CONCURRENTLY is illegal).
-- These tables are small on a fresh install; on a large retained history
-- pre-build the same index definitions out of band with CREATE INDEX
-- CONCURRENTLY first, after which IF NOT EXISTS makes these statements no-ops.
-- Only indexes that serve a mart date/filter predicate are kept; the date
-- indexes match the UTC-date expressions the marts expose.
CREATE INDEX IF NOT EXISTS idx_analytics_invoices_issued
  ON invoices (org_id, issued_at) WHERE status IN ('issued', 'paid');
CREATE INDEX IF NOT EXISTS idx_analytics_credit_notes_issued_day
  ON credit_notes (org_id, ((created_at AT TIME ZONE 'UTC')::date))
  WHERE status = 'issued';
CREATE INDEX IF NOT EXISTS idx_analytics_invoice_payments_received_day
  ON invoice_payments (org_id, ((received_at AT TIME ZONE 'UTC')::date));

-- ---------------------------------------------------------------------------
-- Utilisation marts
-- ---------------------------------------------------------------------------

-- One row per org x user x LOCAL calendar day. `day` is the user's IANA
-- timezone date (UTC when the stored timezone is blank/invalid), and the
-- day spine uses that same local timezone for its start, end and current
-- day. A user with no availability windows is `no_calendar`; an
-- invalid/blank timezone is `timezone_missing`; both carry
-- expected_minutes = 0 rather than being treated as fully available.
-- Available minutes are the union of matching availability windows minus
-- calendar_exclusions, computed in absolute time so DST transitions shrink
-- or grow the day honestly. Inactive users do not extend the spine to today
-- or the future: their history stops at the latest recorded boundary.
--
-- The day spine runs from the earliest user/availability/time-entry LOCAL
-- date through the later of today (active users only) and the latest known
-- boundary, capped at 366 days ahead of the current local date. Reports
-- bound a narrower window on `day`.
CREATE VIEW ops.v1_utilisation_capacity_daily WITH (security_invoker = true) AS
WITH user_info AS (
  SELECT u.org_id,
         u.id AS user_id,
         u.display_name AS user_display_name,
         NULLIF(btrim(u.timezone), '') AS user_timezone,
         (tz.name IS NOT NULL) AS timezone_valid,
         COALESCE(tz.name, 'UTC') AS effective_timezone,
         u.is_active,
         EXISTS (
           SELECT 1 FROM availability_windows aw
           WHERE aw.org_id = u.org_id AND aw.user_id = u.id
         ) AS has_calendar,
         LEAST(
           (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date,
           COALESCE((
             SELECT min(aw.effective_from)
             FROM availability_windows aw
             WHERE aw.org_id = u.org_id AND aw.user_id = u.id
           ), (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date),
           COALESCE((
             SELECT min((te.started_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date)
             FROM time_entries te
             WHERE te.org_id = u.org_id AND te.user_id = u.id
           ), (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date)
         ) AS start_day,
         LEAST(
           GREATEST(
             CASE WHEN u.is_active
               THEN (now() AT TIME ZONE COALESCE(tz.name, 'UTC'))::date
               ELSE (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date
             END,
             CASE WHEN u.is_active THEN COALESCE((
               SELECT max(aw.effective_from)
               FROM availability_windows aw
               WHERE aw.org_id = u.org_id AND aw.user_id = u.id
             ), (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date)
             ELSE (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date
             END,
             CASE WHEN u.is_active THEN COALESCE((
               SELECT max(aw.effective_until)
               FROM availability_windows aw
               WHERE aw.org_id = u.org_id AND aw.user_id = u.id
             ), (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date)
             ELSE (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date
             END,
             COALESCE((
               SELECT max((te.started_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date)
               FROM time_entries te
               WHERE te.org_id = u.org_id AND te.user_id = u.id
             ), (u.created_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date)
           ),
           CASE WHEN u.is_active
             THEN ((now() AT TIME ZONE COALESCE(tz.name, 'UTC'))::date + 366)
             ELSE (now() AT TIME ZONE COALESCE(tz.name, 'UTC'))::date
           END
         ) AS end_day
  FROM users u
  LEFT JOIN pg_timezone_names tz ON tz.name = u.timezone
),
user_days AS (
  SELECT ui.*,
         d::date AS day
  FROM user_info ui
  CROSS JOIN LATERAL generate_series(ui.start_day::timestamp, ui.end_day::timestamp, interval '1 day') AS d
),
day_bounds AS NOT MATERIALIZED (
  SELECT ud.*,
         CASE WHEN ud.timezone_valid
              THEN (ud.day::timestamp AT TIME ZONE ud.effective_timezone)
         END AS day_start,
         CASE WHEN ud.timezone_valid
              THEN ((ud.day + 1)::timestamp AT TIME ZONE ud.effective_timezone)
         END AS day_end
  FROM user_days ud
),
net AS (
  SELECT b.org_id,
         b.day,
         b.user_id,
         b.user_display_name,
         b.user_timezone,
         b.timezone_valid,
         b.has_calendar,
         COALESCE(av.spans, '{}'::tstzmultirange)
           - COALESCE(ex.spans, '{}'::tstzmultirange) AS spans
  FROM day_bounds b
  LEFT JOIN LATERAL (
    SELECT range_agg(
             CASE WHEN bounds.lo < bounds.hi
                  THEN tstzrange(bounds.lo, bounds.hi, '[)')
                  ELSE 'empty'::tstzrange
             END
           ) AS spans
    FROM availability_windows aw
    JOIN pg_timezone_names awtz ON awtz.name = aw.timezone
    CROSS JOIN LATERAL (VALUES (b.day - 2), (b.day - 1), (b.day), (b.day + 1), (b.day + 2)) AS wd(window_day)
    CROSS JOIN LATERAL (
      SELECT GREATEST(
               b.day_start,
               ((wd.window_day::timestamp + aw.start_local) AT TIME ZONE aw.timezone)
             ) AS lo,
             LEAST(
               b.day_end,
               CASE
                 WHEN aw.end_local >= time '23:59:59'
                   THEN (((wd.window_day + 1)::timestamp) AT TIME ZONE aw.timezone)
                 ELSE ((wd.window_day::timestamp + aw.end_local) AT TIME ZONE aw.timezone)
               END
             ) AS hi
    ) bounds
    WHERE aw.org_id = b.org_id
      AND aw.user_id = b.user_id
      AND b.timezone_valid
      AND aw.weekday = (EXTRACT(ISODOW FROM wd.window_day)::integer - 1)
      AND (aw.effective_from IS NULL OR wd.window_day >= aw.effective_from)
      AND (aw.effective_until IS NULL OR wd.window_day <= aw.effective_until)
      AND bounds.lo < bounds.hi
  ) av ON TRUE
  LEFT JOIN LATERAL (
    SELECT range_agg(
             tstzrange(
               GREATEST(ce.starts_at, b.day_start),
               LEAST(ce.ends_at, b.day_end),
               '[)'
             )
           ) AS spans
    FROM calendar_exclusions ce
    WHERE ce.org_id = b.org_id
      AND ce.user_id = b.user_id
      AND ce.starts_at < b.day_end
      AND ce.ends_at > b.day_start
      AND b.timezone_valid
  ) ex ON TRUE
)
SELECT n.org_id,
       n.day,
       n.user_id,
       n.user_display_name,
       n.user_timezone,
       CASE
         WHEN NOT n.timezone_valid THEN 'timezone_missing'
         WHEN NOT n.has_calendar THEN 'no_calendar'
         ELSE 'available'
       END AS availability_status,
       n.has_calendar,
       n.timezone_valid,
       COALESCE((
         SELECT SUM((EXTRACT(EPOCH FROM (upper(r) - lower(r))) / 60)::integer)
         FROM unnest(n.spans) AS r
       ), 0)::integer AS expected_minutes
FROM net n;

-- One row per org x user x local day x client x work type. Internal time is
-- kept with client_id = NULL (the named uncategorised/no-client bucket).
-- `service_type` is the time-category slug when the work type matches one,
-- the raw legacy work_type when it does not, and 'uncategorized' when blank.
CREATE VIEW ops.v1_utilisation_activity_daily WITH (security_invoker = true) AS
SELECT te.org_id,
       (te.started_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date AS day,
       te.user_id,
       te.user_display_name,
       COALESCE(tz.name, 'UTC') AS user_timezone,
       COALESCE(te.client_id, p.client_id) AS client_id,
       te.client_name,
       te.work_type,
       COALESCE(tc.slug, NULLIF(btrim(te.work_type), ''), 'uncategorized') AS service_type,
       COALESCE(tc.label, NULLIF(btrim(te.work_type), ''), 'Uncategorized') AS service_label,
       SUM(te.minutes)::bigint AS logged_minutes,
       COALESCE(SUM(te.minutes) FILTER (WHERE te.billable), 0)::bigint AS billable_minutes,
       COALESCE(SUM(te.minutes) FILTER (WHERE NOT te.billable), 0)::bigint AS non_billable_minutes,
       COUNT(*)::bigint AS entry_count
FROM ops.v1_time_entries te
LEFT JOIN project_phases pp
  ON pp.id = te.phase_id AND pp.org_id = te.org_id
LEFT JOIN projects p
  ON p.id = pp.project_id AND p.org_id = te.org_id
JOIN users u ON u.id = te.user_id
LEFT JOIN pg_timezone_names tz ON tz.name = u.timezone
LEFT JOIN time_categories tc
  ON tc.org_id = te.org_id AND tc.slug = te.work_type
GROUP BY te.org_id,
         (te.started_at AT TIME ZONE COALESCE(tz.name, 'UTC'))::date,
         te.user_id,
         te.user_display_name,
         COALESCE(tz.name, 'UTC'),
         COALESCE(te.client_id, p.client_id),
         te.client_name,
         te.work_type,
         tc.slug,
         tc.label;

-- Scheduling-group membership bridge. Reports grouping by team join this
-- view; a member of two groups appears once per group (aggregate carefully
-- or filter to one group to avoid double counting).
CREATE VIEW ops.v1_team_membership WITH (security_invoker = true) AS
SELECT g.org_id,
       g.id AS group_id,
       g.name AS group_name,
       u.id AS user_id,
       u.display_name AS user_display_name,
       m.added_at
FROM scheduling_groups g
JOIN scheduling_group_members m ON m.group_id = g.id
JOIN users u ON u.id = m.user_id;

-- ---------------------------------------------------------------------------
-- Profitability and money marts
-- ---------------------------------------------------------------------------

-- One row per revenue document fact: issued/paid invoices (positive) and
-- issued credit notes (negative). Original and base amounts are both kept.
-- Base conversion uses the locked FX snapshot or, for a credit note, the
-- issuing invoice's locked snapshot when the currencies match. Anything else
-- is `unconverted` with base_amount_minor NULL; original currencies are never
-- summed into a mixed base total.
CREATE VIEW ops.v1_profitability_revenue_facts WITH (security_invoker = true) AS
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
         WHEN inv.currency = cn.currency AND inv.fx_rate_used IS NOT NULL
           THEN -fx_half_even_div(cn.total_minor::numeric * inv.fx_rate_used, 1)
       END::bigint AS base_amount_minor,
       inv.fx_rate_used,
       inv.fx_rate_date,
       inv.fx_source,
       CASE
         WHEN cn.currency = o.base_currency THEN 'base'
         WHEN inv.currency = cn.currency AND inv.fx_rate_used IS NOT NULL THEN 'converted'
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
-- `unconverted` when a foreign amount has no snapshot.
CREATE VIEW ops.v1_profitability_cost_facts WITH (security_invoker = true) AS
SELECT te.org_id,
       te.id AS fact_id,
       'labour'::text AS fact_kind,
       te.day_utc AS occurred_on,
       COALESCE(te.client_id, p.client_id) AS client_id,
       te.client_name,
       inv.contract_id,
       te.user_id,
       te.user_display_name,
       COALESCE(tc.slug, NULLIF(btrim(te.work_type), ''), 'uncategorized') AS service_type,
       COALESCE(te.work_type, 'uncategorized') AS description,
       o.base_currency AS currency,
       CASE WHEN r.rate_minor IS NOT NULL
            THEN ((te.minutes::bigint * r.rate_minor) + 30) / 60
       END::bigint AS original_amount_minor,
       o.base_currency,
       CASE WHEN r.rate_minor IS NOT NULL
            THEN ((te.minutes::bigint * r.rate_minor) + 30) / 60
       END::bigint AS base_amount_minor,
       NULL::numeric AS fx_rate_used,
       NULL::date AS fx_rate_date,
       NULL::text AS fx_source,
       'base'::text AS fx_status,
       CASE WHEN r.rate_minor IS NOT NULL THEN 'costed' ELSE 'uncosted' END AS cost_status,
       te.billable,
       CASE WHEN r.rate_minor IS NOT NULL THEN te.minutes ELSE 0 END::integer AS costed_minutes,
       CASE WHEN r.rate_minor IS NULL THEN te.minutes ELSE 0 END::integer AS uncosted_minutes
FROM ops.v1_time_entries te
LEFT JOIN project_phases pp
  ON pp.id = te.phase_id AND pp.org_id = te.org_id
LEFT JOIN projects p
  ON p.id = pp.project_id AND p.org_id = te.org_id
JOIN users u ON u.id = te.user_id
JOIN orgs o ON o.id = te.org_id
LEFT JOIN time_categories tc
  ON tc.org_id = te.org_id AND tc.slug = te.work_type
-- invoice_time_entries has UNIQUE (time_entry_id) in 0036, so each time
-- entry links to at most one invoice and this join cannot duplicate labour.
LEFT JOIN invoice_time_entries ite ON ite.time_entry_id = te.id
LEFT JOIN invoices inv ON inv.id = ite.invoice_id
CROSS JOIN LATERAL (
  SELECT COALESCE(u.cost_rate_minor, o.default_cost_rate_minor)::bigint AS rate_minor
) r

UNION ALL

SELECT e.org_id,
       e.id AS fact_id,
       'expense'::text AS fact_kind,
       (e.incurred_at AT TIME ZONE 'UTC')::date AS occurred_on,
       t.client_id,
       cl.name AS client_name,
       inv.contract_id,
       e.incurred_by AS user_id,
       u.display_name AS user_display_name,
       'expense'::text AS service_type,
       e.description,
       e.currency,
       e.amount_minor::bigint AS original_amount_minor,
       o.base_currency,
       CASE
         WHEN e.currency = o.base_currency THEN e.amount_minor
         WHEN e.base_amount_minor IS NOT NULL THEN e.base_amount_minor
         WHEN e.fx_rate_used IS NOT NULL
           THEN fx_half_even_div(e.amount_minor::numeric * e.fx_rate_used, 1)
       END::bigint AS base_amount_minor,
       e.fx_rate_used,
       e.fx_rate_date,
       e.fx_source,
       CASE
         WHEN e.currency = o.base_currency THEN 'base'
         WHEN e.base_amount_minor IS NOT NULL OR e.fx_rate_used IS NOT NULL THEN 'converted'
         ELSE 'unconverted'
       END AS fx_status,
       CASE
         WHEN e.currency = o.base_currency
           OR e.base_amount_minor IS NOT NULL
           OR e.fx_rate_used IS NOT NULL THEN 'costed'
         ELSE 'unconverted'
       END AS cost_status,
       e.billable,
       0::integer AS costed_minutes,
       0::integer AS uncosted_minutes
FROM ticket_expenses e
JOIN tickets t ON t.id = e.ticket_id
JOIN orgs o ON o.id = e.org_id
LEFT JOIN clients cl ON cl.id = t.client_id
LEFT JOIN users u ON u.id = e.incurred_by
LEFT JOIN invoice_lines il ON il.id = e.invoice_line_id
LEFT JOIN invoices inv ON inv.id = il.invoice_id

UNION ALL

SELECT c.org_id,
       c.id AS fact_id,
       'cost_line'::text AS fact_kind,
       (c.created_at AT TIME ZONE 'UTC')::date AS occurred_on,
       t.client_id,
       cl.name AS client_name,
       inv.contract_id,
       c.created_by AS user_id,
       u.display_name AS user_display_name,
       'cost_line'::text AS service_type,
       c.description,
       c.currency,
       fx_half_even_div(round(c.quantity * 1000000) * c.unit_cost_minor, 1000000)
         AS original_amount_minor,
       o.base_currency,
       CASE
         WHEN c.currency = o.base_currency
           THEN fx_half_even_div(round(c.quantity * 1000000) * c.unit_cost_minor, 1000000)
         WHEN c.base_amount_minor IS NOT NULL THEN c.base_amount_minor
         WHEN c.fx_rate_used IS NOT NULL
           THEN fx_half_even_div(
             fx_half_even_div(round(c.quantity * 1000000) * c.unit_cost_minor, 1000000)::numeric
               * c.fx_rate_used,
             1
           )
       END::bigint AS base_amount_minor,
       c.fx_rate_used,
       c.fx_rate_date,
       c.fx_source,
       CASE
         WHEN c.currency = o.base_currency THEN 'base'
         WHEN c.base_amount_minor IS NOT NULL OR c.fx_rate_used IS NOT NULL THEN 'converted'
         ELSE 'unconverted'
       END AS fx_status,
       CASE
         WHEN c.currency = o.base_currency
           OR c.base_amount_minor IS NOT NULL
           OR c.fx_rate_used IS NOT NULL THEN 'costed'
         ELSE 'unconverted'
       END AS cost_status,
       c.billable,
       0::integer AS costed_minutes,
       0::integer AS uncosted_minutes
FROM ticket_cost_lines c
JOIN tickets t ON t.id = c.ticket_id
JOIN orgs o ON o.id = c.org_id
LEFT JOIN clients cl ON cl.id = t.client_id
LEFT JOIN users u ON u.id = c.created_by
LEFT JOIN invoice_lines il ON il.id = c.invoice_line_id
LEFT JOIN invoices inv ON inv.id = il.invoice_id;

-- Daily profitability rollup: org x UTC day x client x contract x service
-- type. Revenue and cost sums include only converted/base rows. Margin is
-- NULL when any unconverted revenue or unknown cost sits in the group, so a
-- group is never given a confident margin over incomplete facts.
CREATE VIEW ops.v1_profitability_daily WITH (security_invoker = true) AS
WITH facts AS (
  SELECT org_id,
         occurred_on AS day,
         client_id,
         client_name,
         contract_id,
         service_type,
         CASE WHEN fx_status = 'unconverted' THEN 0::bigint ELSE COALESCE(base_amount_minor, 0) END AS revenue_base_minor,
         0::bigint AS cost_base_minor,
         (fx_status = 'unconverted') AS revenue_unconverted,
         false AS cost_unknown,
         0::integer AS costed_minutes,
         0::integer AS uncosted_minutes
  FROM ops.v1_profitability_revenue_facts
  UNION ALL
  SELECT org_id,
         occurred_on,
         client_id,
         client_name,
         contract_id,
         service_type,
         0::bigint,
         CASE WHEN cost_status = 'costed' THEN COALESCE(base_amount_minor, 0) ELSE 0 END AS cost_base_minor,
         false AS revenue_unconverted,
         (cost_status <> 'costed') AS cost_unknown,
         costed_minutes,
         uncosted_minutes
  FROM ops.v1_profitability_cost_facts
)
SELECT org_id,
       day,
       client_id,
       max(client_name) AS client_name,
       contract_id,
       service_type,
       COALESCE(SUM(revenue_base_minor) FILTER (WHERE NOT revenue_unconverted), 0)::bigint AS revenue_base_minor,
       COALESCE(SUM(cost_base_minor) FILTER (WHERE NOT cost_unknown), 0)::bigint AS cost_base_minor,
       CASE
         WHEN count(*) FILTER (WHERE cost_unknown OR revenue_unconverted) > 0 THEN NULL
         ELSE (COALESCE(SUM(revenue_base_minor) FILTER (WHERE NOT revenue_unconverted), 0)
               - COALESCE(SUM(cost_base_minor) FILTER (WHERE NOT cost_unknown), 0))::bigint
       END AS margin_base_minor,
       count(*) FILTER (WHERE revenue_unconverted)::bigint AS unconverted_revenue_count,
       count(*) FILTER (WHERE cost_unknown)::bigint AS unknown_cost_count,
       COALESCE(SUM(costed_minutes), 0)::integer AS costed_minutes,
       COALESCE(SUM(uncosted_minutes), 0)::integer AS uncosted_minutes
FROM facts
GROUP BY org_id, day, client_id, contract_id, service_type;

-- One row per money document fact for BI exports: issued/paid invoices,
-- issued credit notes and received payments, each with original and base
-- amounts, FX snapshot fields and status. Credits are signed negative so a
-- consumer can sum the signed base amount without re-deriving signs.
CREATE VIEW ops.v1_invoice_payment_facts WITH (security_invoker = true) AS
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
         WHEN inv.currency = cn.currency AND inv.fx_rate_used IS NOT NULL
           THEN -fx_half_even_div(cn.total_minor::numeric * inv.fx_rate_used, 1)
       END::bigint AS base_amount_minor,
       inv.fx_rate_used,
       inv.fx_rate_date,
       inv.fx_source,
       CASE
         WHEN cn.currency = o.base_currency THEN 'base'
         WHEN inv.currency = cn.currency AND inv.fx_rate_used IS NOT NULL THEN 'converted'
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

-- ---------------------------------------------------------------------------
-- Client lifecycle and cohort marts
-- ---------------------------------------------------------------------------

-- One row per org x client x calendar month, from the client's lifecycle
-- start month through the current UTC month (or the month of the latest
-- lifecycle event when that is later). `state_at_month_end` is the latest
-- lifecycle event effective by month end; `churned_in_month` /
-- `reactivated_in_month` carry the event dates; coverage start is joined for
-- revenue-cohort warnings. Event lookups read the indexed lifecycle table
-- directly instead of materialising every client's event history.
CREATE VIEW ops.v1_client_cohort_facts WITH (security_invoker = true) AS
WITH bounds AS (
  SELECT c.org_id,
         c.id AS client_id,
         c.name AS client_name,
         c.lifecycle_started_on AS started_on,
         c.lifecycle_ended_on AS ended_on,
         date_trunc('month', c.lifecycle_started_on)::date AS cohort_month,
         date_trunc('month', (now() AT TIME ZONE 'UTC')::date)::date AS current_month
  FROM clients c
),
months AS (
  SELECT b.*,
         m::date AS month
  FROM bounds b
  CROSS JOIN LATERAL generate_series(
    LEAST(b.cohort_month, b.current_month)::timestamp,
    GREATEST(
      b.current_month,
      COALESCE((
        SELECT date_trunc('month', max(e.effective_on))::date
        FROM client_lifecycle_events e
        WHERE e.org_id = b.org_id AND e.client_id = b.client_id
      ), b.cohort_month)
    )::timestamp,
    interval '1 month'
  ) AS m
),
state_at AS (
  SELECT m.org_id,
         m.client_id,
         m.client_name,
         m.started_on,
         m.ended_on,
         m.cohort_month,
         m.month,
         (m.month + interval '1 month' - interval '1 day')::date AS month_end,
         COALESCE(st.state_at_month_end, 'active') AS state_at_month_end,
         EXISTS (
           SELECT 1 FROM client_lifecycle_events e
           WHERE e.org_id = m.org_id
             AND e.client_id = m.client_id
             AND e.state = 'churned'
             AND e.effective_on >= m.month
             AND e.effective_on <= (m.month + interval '1 month' - interval '1 day')::date
         ) AS churned_in_month,
         EXISTS (
           SELECT 1 FROM client_lifecycle_events e
           WHERE e.org_id = m.org_id
             AND e.client_id = m.client_id
             AND e.state = 'active'
             AND e.effective_on >= m.month
             AND e.effective_on <= (m.month + interval '1 month' - interval '1 day')::date
             AND EXISTS (
               SELECT 1 FROM client_lifecycle_events prior
               WHERE prior.org_id = e.org_id
                 AND prior.client_id = e.client_id
                 AND (prior.effective_on, prior.created_at, prior.id)
                     < (e.effective_on, e.created_at, e.id)
             )
         ) AS reactivated_in_month
  FROM months m
  LEFT JOIN LATERAL (
    SELECT e.state AS state_at_month_end
    FROM client_lifecycle_events e
    WHERE e.org_id = m.org_id
      AND e.client_id = m.client_id
      AND e.effective_on <= (m.month + interval '1 month' - interval '1 day')::date
    ORDER BY e.effective_on DESC, e.created_at DESC, e.id DESC
    LIMIT 1
  ) st ON TRUE
)
SELECT s.org_id,
       s.client_id,
       s.client_name,
       s.month,
       s.month_end,
       s.cohort_month,
       s.started_on,
       s.ended_on,
       s.state_at_month_end,
       (s.cohort_month = s.month) AS is_new_in_month,
       s.churned_in_month,
       s.reactivated_in_month,
       (s.state_at_month_end = 'active') AS is_active_in_month,
       cov.coverage_starts_on AS revenue_coverage_starts_on
FROM state_at s
LEFT JOIN ops.v1_contract_revenue_coverage cov ON cov.org_id = s.org_id;

-- Stored report definitions may now target the new authorable marts.
-- Existing kinds stay listed unchanged; client_margin remains non-authorable.
-- This is an additive CHECK widening (no row is removed or rewritten) and is
-- recorded in scripts/check-migrations.sh's widening allowlist.
ALTER TABLE report_definitions DROP CONSTRAINT report_definitions_kind_check;
ALTER TABLE report_definitions ADD CONSTRAINT report_definitions_kind_check
  CHECK (kind IN (
    'tickets', 'time_entries', 'sla_outcomes', 'gap_days', 'first_response',
    'utilisation_capacity_daily',
    'utilisation_activity_daily',
    'team_membership',
    'profitability_revenue_facts',
    'profitability_cost_facts',
    'profitability_daily',
    'invoice_payment_facts',
    'client_cohort_facts',
    'client_lifecycle',
    'client_lifecycle_events',
    'contract_revenue_versions',
    'contract_revenue_movements',
    'contract_revenue_coverage'
  ));

GRANT SELECT ON
  ops.v1_utilisation_capacity_daily,
  ops.v1_utilisation_activity_daily,
  ops.v1_team_membership,
  ops.v1_profitability_revenue_facts,
  ops.v1_profitability_cost_facts,
  ops.v1_profitability_daily,
  ops.v1_invoice_payment_facts,
  ops.v1_client_cohort_facts
TO marula_app;
