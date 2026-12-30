-- Recurring-revenue versions and movements (issue #527): an append-only,
-- effective-dated fact per recurring-revenue contract version, an honest
-- opening backfill, coverage tracking, and RLS-safe read models for #423.
--
-- Recurring revenue is the contract model's `recurring`, `retainer` and
-- `per_unit` types. `time_and_materials`, `fixed_fee` and `per_incident` are
-- not MRR; their money reaches actual invoiced revenue through invoice lines.
-- Contract status maps to MRR as: `active` included; `draft`, `ended` and
-- `cancelled` excluded. The fact keeps the original currency, per-period
-- amount, monthly-normalised amount (half-even integer division over a 52-week
-- year), contract term window, and the org base-currency snapshot (locked at
-- write time or explicitly unconverted).
--
-- Backfill: one opening version per existing `recurring` / `retainer` /
-- `per_unit` contract at the UTC cutover date (the date this migration runs),
-- with `version_no = 1`, `origin = 'backfill'`, `movement = 'other'`. It does
-- not fabricate pre-upgrade months, and it does not invent historical FX
-- conversions: a non-base-currency opening version is stored as unconverted
-- (`base_monthly_amount_minor IS NULL`) until a live version locks a snapshot.
-- Per-unit opening quantities use the same active-device / org-user counts the
-- billing engine uses. One coverage row per existing org records the cutover
-- date; the `ops.v1_contract_revenue_coverage` view exposes it to reports.
--
-- Append-only: UPDATE and DELETE are refused by trigger except for tenant
-- erasure / parent deletion cascades. New table and indexes start empty.
-- `contract_revenue_versions_version_key` is the only new unique constraint and
-- is mapped in `map_unique_constraint` on the API error path.

CREATE TABLE contract_revenue_versions (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  contract_id uuid NOT NULL REFERENCES contracts(id) ON DELETE CASCADE,
  client_id uuid NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
  version_no integer NOT NULL CHECK (version_no > 0),
  origin text NOT NULL DEFAULT 'live' CHECK (origin IN ('live', 'backfill')),
  movement text NOT NULL CHECK (movement IN
    ('new', 'expansion', 'contraction', 'paused', 'resumed', 'churned', 'other')),
  contract_type text NOT NULL CHECK (contract_type IN
    ('recurring', 'time_and_materials', 'retainer', 'fixed_fee', 'per_unit', 'per_incident')),
  contract_status text NOT NULL CHECK (contract_status IN
    ('draft', 'active', 'ended', 'cancelled')),
  included boolean NOT NULL,
  currency text NOT NULL CHECK (currency ~ '^[A-Z]{3}$'),
  billing_frequency text CHECK (
    billing_frequency IS NULL
    OR billing_frequency IN ('weekly', 'monthly', 'quarterly', 'semiannual', 'annual')
  ),
  period_amount_minor bigint NOT NULL CHECK (period_amount_minor >= 0),
  monthly_amount_minor bigint NOT NULL CHECK (monthly_amount_minor >= 0),
  unit_price_minor bigint CHECK (unit_price_minor IS NULL OR unit_price_minor >= 0),
  unit_quantity bigint CHECK (unit_quantity IS NULL OR unit_quantity >= 0),
  contract_effective_from date NOT NULL,
  contract_effective_until date,
  version_effective_on date NOT NULL,
  base_currency text NOT NULL CHECK (base_currency ~ '^[A-Z]{3}$'),
  base_monthly_amount_minor bigint
    CHECK (base_monthly_amount_minor IS NULL OR base_monthly_amount_minor >= 0),
  fx_rate_used numeric(24,12) CHECK (fx_rate_used IS NULL OR fx_rate_used > 0),
  fx_rate_date date,
  fx_source text,
  recorded_at timestamptz NOT NULL DEFAULT now(),
  -- No FK: the recorder id stays as history if the user is later removed,
  -- and an append-only row never takes a cascade UPDATE.
  recorded_by uuid,
  CONSTRAINT contract_revenue_versions_effective_window
    CHECK (contract_effective_until IS NULL
           OR contract_effective_until >= contract_effective_from),
  CONSTRAINT contract_revenue_versions_fx_snapshot CHECK (
    (currency = base_currency
      AND fx_rate_used IS NULL
      AND fx_rate_date IS NULL
      AND fx_source IS NULL
      AND base_monthly_amount_minor IS NOT NULL
      AND base_monthly_amount_minor = monthly_amount_minor)
    OR
    (currency <> base_currency
      AND fx_rate_used IS NOT NULL
      AND fx_rate_date IS NOT NULL
      AND fx_source IS NOT NULL
      AND base_monthly_amount_minor IS NOT NULL)
    OR
    (currency <> base_currency
      AND fx_rate_used IS NULL
      AND fx_rate_date IS NULL
      AND fx_source IS NULL
      AND base_monthly_amount_minor IS NULL)
  ),
  CONSTRAINT contract_revenue_versions_version_key UNIQUE (contract_id, version_no)
);

CREATE INDEX idx_contract_revenue_versions_contract
  ON contract_revenue_versions (org_id, contract_id, version_effective_on, version_no DESC);
CREATE INDEX idx_contract_revenue_versions_client
  ON contract_revenue_versions (org_id, client_id, version_effective_on);

ALTER TABLE contract_revenue_versions ENABLE ROW LEVEL SECURITY;
CREATE POLICY contract_revenue_versions_org ON contract_revenue_versions
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

CREATE OR REPLACE FUNCTION contract_revenue_versions_append_only() RETURNS trigger AS $$
BEGIN
  IF TG_OP = 'DELETE'
     AND (
       NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id)
       OR NOT EXISTS (SELECT 1 FROM contracts c WHERE c.id = OLD.contract_id)
       OR NOT EXISTS (SELECT 1 FROM clients cl WHERE cl.id = OLD.client_id)
     ) THEN
    RETURN OLD;
  END IF;
  RAISE EXCEPTION 'contract_revenue_versions is append-only: % rejected', TG_OP;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER contract_revenue_versions_no_update
  BEFORE UPDATE ON contract_revenue_versions
  FOR EACH ROW EXECUTE FUNCTION contract_revenue_versions_append_only();
CREATE TRIGGER contract_revenue_versions_no_delete
  BEFORE DELETE ON contract_revenue_versions
  FOR EACH ROW EXECUTE FUNCTION contract_revenue_versions_append_only();

CREATE TABLE contract_revenue_coverage (
  org_id uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
  coverage_starts_on date NOT NULL,
  origin text NOT NULL CHECK (origin IN ('backfill', 'live')),
  recorded_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE contract_revenue_coverage ENABLE ROW LEVEL SECURITY;
CREATE POLICY contract_revenue_coverage_org ON contract_revenue_coverage
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

CREATE OR REPLACE FUNCTION contract_revenue_coverage_immutable() RETURNS trigger AS $$
BEGIN
  IF TG_OP = 'DELETE' AND NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id) THEN
    RETURN OLD;
  END IF;
  RAISE EXCEPTION 'contract_revenue_coverage is write-once: % rejected', TG_OP;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER contract_revenue_coverage_no_update
  BEFORE UPDATE ON contract_revenue_coverage
  FOR EACH ROW EXECUTE FUNCTION contract_revenue_coverage_immutable();
CREATE TRIGGER contract_revenue_coverage_no_delete
  BEFORE DELETE ON contract_revenue_coverage
  FOR EACH ROW EXECUTE FUNCTION contract_revenue_coverage_immutable();

-- --- opening backfill at the UTC cutover date --------------------------------

WITH cutover AS (
  SELECT (now() AT TIME ZONE 'UTC')::date AS day
),
seeded AS (
  SELECT c.*,
         o.base_currency,
         CASE c.contract_type
           WHEN 'per_unit' THEN
             COALESCE(c.unit_price_minor, 0) * CASE COALESCE(c.unit_basis, 'devices')
               WHEN 'users' THEN
                 (SELECT count(*) FROM users u WHERE u.org_id = c.org_id)
               ELSE
                 (SELECT count(*) FROM device_assets da
                  WHERE da.org_id = c.org_id
                    AND da.client_id = c.client_id
                    AND da.status = 'active')
             END
           ELSE COALESCE(c.amount_minor, 0)
         END AS period_amount_minor,
         CASE COALESCE(c.unit_basis, 'devices')
           WHEN 'users' THEN
             (SELECT count(*) FROM users u WHERE u.org_id = c.org_id)
           ELSE
             (SELECT count(*) FROM device_assets da
              WHERE da.org_id = c.org_id
                AND da.client_id = c.client_id
                AND da.status = 'active')
         END AS per_unit_quantity
  FROM contracts c
  JOIN orgs o ON o.id = c.org_id
  WHERE c.contract_type IN ('recurring', 'retainer', 'per_unit')
    AND NOT EXISTS (
      SELECT 1 FROM contract_revenue_versions v
      WHERE v.org_id = c.org_id AND v.contract_id = c.id
    )
),
normalised AS (
  SELECT s.*,
         CASE s.billing_frequency
           WHEN 'weekly' THEN 52
           WHEN 'monthly' THEN 12
           WHEN 'quarterly' THEN 4
           WHEN 'semiannual' THEN 2
           WHEN 'annual' THEN 1
           ELSE 12
         END AS periods_per_year
  FROM seeded s
)
INSERT INTO contract_revenue_versions (
  id, org_id, contract_id, client_id, version_no, origin, movement,
  contract_type, contract_status, included, currency, billing_frequency,
  period_amount_minor, monthly_amount_minor, unit_price_minor, unit_quantity,
  contract_effective_from, contract_effective_until, version_effective_on,
  base_currency, base_monthly_amount_minor,
  fx_rate_used, fx_rate_date, fx_source, recorded_at, recorded_by
)
SELECT gen_random_uuid(), n.org_id, n.id, n.client_id, 1, 'backfill', 'other',
       n.contract_type, n.status, (n.status = 'active'), n.currency, n.billing_frequency,
       n.period_amount_minor,
       fx_half_even_div(n.period_amount_minor::numeric * n.periods_per_year, 12),
       CASE WHEN n.contract_type = 'per_unit' THEN n.unit_price_minor ELSE NULL END,
       CASE WHEN n.contract_type = 'per_unit' THEN n.per_unit_quantity ELSE NULL END,
       n.effective_from, n.effective_until, (SELECT day FROM cutover),
       n.base_currency,
       CASE
         WHEN n.currency = n.base_currency THEN
           fx_half_even_div(n.period_amount_minor::numeric * n.periods_per_year, 12)
         ELSE NULL
       END,
       NULL, NULL, NULL, now(), NULL
FROM normalised n;

INSERT INTO contract_revenue_coverage (org_id, coverage_starts_on, origin)
SELECT o.id, (now() AT TIME ZONE 'UTC')::date, 'backfill'
FROM orgs o
ON CONFLICT (org_id) DO NOTHING;

-- --- read models for #423 ----------------------------------------------------

-- Raw append-only fact rows. `mrr_amount_minor` is the included monthly value
-- in the original currency (zero when excluded); `base_mrr_amount_minor` is its
-- base-currency value via the stored snapshot (zero when excluded; NULL when
-- included but unconverted). `fx_status` is base|converted|unconverted.
CREATE VIEW ops.v1_contract_revenue_versions WITH (security_invoker = true) AS
SELECT v.id,
       v.org_id,
       v.contract_id,
       v.client_id,
       v.version_no,
       v.origin,
       (v.origin = 'backfill') AS is_opening,
       v.movement,
       v.contract_type,
       v.contract_status,
       v.included,
       v.currency,
       v.billing_frequency,
       v.period_amount_minor,
       v.monthly_amount_minor,
       v.unit_price_minor,
       v.unit_quantity,
       v.contract_effective_from,
       v.contract_effective_until,
       v.version_effective_on,
       v.base_currency,
       v.base_monthly_amount_minor,
       v.fx_rate_used,
       v.fx_rate_date,
       v.fx_source,
       v.recorded_at,
       v.recorded_by,
       CASE WHEN v.included THEN v.monthly_amount_minor ELSE 0 END AS mrr_amount_minor,
       CASE
         WHEN NOT v.included THEN 0
         ELSE v.base_monthly_amount_minor
       END AS base_mrr_amount_minor,
       CASE
         WHEN v.currency = v.base_currency THEN 'base'
         WHEN v.base_monthly_amount_minor IS NULL THEN 'unconverted'
         ELSE 'converted'
       END AS fx_status
FROM contract_revenue_versions v;

-- Each version with its previous version on the same contract (ordered by
-- version_no, which handles several edits on one day) and the delta against
-- it. Opening backfill versions carry NULL deltas: they are the baseline, not
-- a fabricated movement. A first live version is measured against zero, so
-- its delta is its current included MRR. A delta in the original currency is
-- provided only when both versions share a currency; the base delta is NULL
-- when either included side is unconverted.
CREATE VIEW ops.v1_contract_revenue_movements WITH (security_invoker = true) AS
WITH ordered AS (
  SELECT v.*,
         LAG(v.id) OVER w AS previous_version_id,
         LAG(v.included) OVER w AS previous_included,
         LAG(v.currency) OVER w AS previous_currency,
         LAG(v.base_currency) OVER w AS previous_base_currency,
         LAG(CASE WHEN v.included THEN v.monthly_amount_minor ELSE 0 END) OVER w
           AS previous_mrr_amount_minor,
         LAG(CASE
               WHEN NOT v.included THEN 0
               ELSE v.base_monthly_amount_minor
             END) OVER w AS previous_base_mrr_amount_minor
  FROM contract_revenue_versions v
  WINDOW w AS (PARTITION BY v.contract_id ORDER BY v.version_no)
)
SELECT o.id AS version_id,
       o.org_id,
       o.contract_id,
       o.client_id,
       o.version_no,
       o.origin,
       (o.origin = 'backfill') AS is_opening,
       o.movement,
       o.version_effective_on,
       o.contract_type,
       o.contract_status,
       o.included,
       o.currency,
       o.billing_frequency,
       o.period_amount_minor,
       o.monthly_amount_minor,
       o.unit_price_minor,
       o.unit_quantity,
       CASE WHEN o.included THEN o.monthly_amount_minor ELSE 0 END AS mrr_amount_minor,
       o.base_currency,
       o.base_monthly_amount_minor,
       CASE
         WHEN NOT o.included THEN 0
         ELSE o.base_monthly_amount_minor
       END AS base_mrr_amount_minor,
       CASE
         WHEN o.currency = o.base_currency THEN 'base'
         WHEN o.base_monthly_amount_minor IS NULL THEN 'unconverted'
         ELSE 'converted'
       END AS fx_status,
       o.previous_version_id,
       o.previous_included,
       o.previous_currency,
       o.previous_base_currency,
       o.previous_mrr_amount_minor,
       o.previous_base_mrr_amount_minor,
       CASE
         WHEN o.origin = 'backfill' THEN NULL
         WHEN o.previous_version_id IS NULL THEN
           CASE WHEN o.included THEN o.monthly_amount_minor ELSE 0 END
         WHEN o.previous_currency <> o.currency THEN NULL
         ELSE CASE WHEN o.included THEN o.monthly_amount_minor ELSE 0 END
              - COALESCE(o.previous_mrr_amount_minor, 0)
       END AS delta_mrr_amount_minor,
       CASE
         WHEN o.origin = 'backfill' THEN NULL
         WHEN o.previous_version_id IS NULL THEN
           CASE
             WHEN NOT o.included THEN 0
             ELSE o.base_monthly_amount_minor
           END
         WHEN o.previous_base_currency <> o.base_currency THEN NULL
         WHEN (CASE WHEN o.included THEN o.base_monthly_amount_minor ELSE 0 END) IS NULL
           OR o.previous_base_mrr_amount_minor IS NULL THEN NULL
         ELSE (CASE WHEN o.included THEN o.base_monthly_amount_minor ELSE 0 END)
              - o.previous_base_mrr_amount_minor
       END AS delta_base_mrr_amount_minor
FROM ordered o;

CREATE VIEW ops.v1_contract_revenue_coverage WITH (security_invoker = true) AS
SELECT c.org_id,
       c.coverage_starts_on,
       c.origin,
       c.recorded_at
FROM contract_revenue_coverage c;

GRANT SELECT ON ops.v1_contract_revenue_versions,
               ops.v1_contract_revenue_movements,
               ops.v1_contract_revenue_coverage TO marula_app;

INSERT INTO event_types (event_type, source, label, description) VALUES
  ('contract.revenue_changed', 'platform', 'Contract revenue changed',
   'A recurring-revenue contract version was appended with its movement classification')
ON CONFLICT (event_type) DO NOTHING;
