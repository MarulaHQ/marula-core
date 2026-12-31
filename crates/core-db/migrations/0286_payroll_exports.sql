-- Payroll export foundation (issue #526).
--
-- Additive-first. Five org-scoped tables, each with `org_id` and an RLS
-- policy, plus the platform event-type registrations for the new domain
-- events. Nothing existing is rewritten.
--
-- Boundary: Marula exports APPROVED TIME only. It does not run payroll,
-- calculate withholding or taxes, make direct deposits, or file payroll
-- returns. These tables hold the mapping and export ledger for that handoff,
-- not a payroll calculation.
--
--   * payroll_provider_connections — one connection per provider per org:
--     non-secret settings, a sealed credential document (write-only across
--     the API), and the mapping version cursor. Changing a mapping bumps
--     `mapping_version`; every run snapshots the mapping set and this
--     version so past runs never change underneath a person.
--   * payroll_worker_mappings — Marula user → provider worker/employee/
--     contractor id, per connection.
--   * payroll_pay_code_mappings — Marula work type/time category (or one of
--     the standard keys unclassified/non_billable/leave) → provider pay
--     code/pay item, per connection.
--   * payroll_export_runs — the immutable ledger. A run records the period
--     (local dates + IANA timezone), the dataset snapshot, the mapping
--     snapshot, totals, status (draft/ready/submitted/succeeded/held/failed),
--     typed refusal, vendor detail verbatim, diff against a prior run and its
--     version within (connection, period). Re-exporting creates a NEW run;
--     nothing overwrites a sent run.
--   * payroll_export_artifacts — deterministic file bytes + SHA-256 for one
--     run. RLS-protected; download is authenticated through the same
--     permission as the export (no bare signed link).
--
-- `held` is distinct from `failed`: held means nothing was sent and a
-- person has a mapping or correction decision (the itemised `refusal` names
-- the exact workers/entries); failed means an attempt was made and failed
-- with a typed `error_code` and optional vendor words in `error_detail`.

CREATE TABLE payroll_provider_connections (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  provider_key text NOT NULL CHECK (provider_key ~ '^[a-z][a-z0-9_]{1,47}$'),
  label text NOT NULL CHECK (btrim(label) <> '' AND char_length(label) <= 120),
  base_url text CHECK (base_url IS NULL OR (btrim(base_url) <> '' AND char_length(base_url) <= 2048)),
  settings jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(settings) = 'object'),
  -- Sealed credential document (existing MRSE1 envelope, AAD-bound to this
  -- org + connection + provider). NULL means no credentials configured yet.
  sealed_secrets bytea,
  secret_version integer NOT NULL DEFAULT 0 CHECK (secret_version >= 0),
  -- Bumped on every worker/pay-code mapping change; snapshotted on each run.
  mapping_version integer NOT NULL DEFAULT 0 CHECK (mapping_version >= 0),
  status text NOT NULL DEFAULT 'unconfigured'
    CHECK (status IN ('unconfigured', 'connected', 'error')),
  status_detail text CHECK (status_detail IS NULL OR char_length(status_detail) <= 2000),
  last_tested_at timestamptz,
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_payroll_provider_connections_org_provider
    UNIQUE (org_id, provider_key)
);

CREATE TABLE payroll_worker_mappings (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  connection_id uuid NOT NULL REFERENCES payroll_provider_connections(id) ON DELETE CASCADE,
  user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  provider_worker_id text NOT NULL
    CHECK (btrim(provider_worker_id) <> '' AND char_length(provider_worker_id) <= 200),
  provider_display_name text CHECK (provider_display_name IS NULL OR char_length(provider_display_name) <= 200),
  provider_status text CHECK (provider_status IS NULL OR char_length(provider_status) <= 60),
  mapping_version integer NOT NULL CHECK (mapping_version >= 0),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_payroll_worker_mappings_connection_user
    UNIQUE (org_id, connection_id, user_id)
);

CREATE INDEX idx_payroll_worker_mappings_org_user
  ON payroll_worker_mappings (org_id, user_id);

CREATE TABLE payroll_pay_code_mappings (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  connection_id uuid NOT NULL REFERENCES payroll_provider_connections(id) ON DELETE CASCADE,
  source_key text NOT NULL
    CHECK (btrim(source_key) <> '' AND char_length(source_key) <= 80),
  provider_pay_code text NOT NULL
    CHECK (btrim(provider_pay_code) <> '' AND char_length(provider_pay_code) <= 120),
  provider_label text CHECK (provider_label IS NULL OR char_length(provider_label) <= 120),
  mapping_version integer NOT NULL CHECK (mapping_version >= 0),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_payroll_pay_code_mappings_connection_key
    UNIQUE (org_id, connection_id, source_key)
);

CREATE TABLE payroll_export_runs (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  -- RESTRICT: a connection with export history cannot be deleted and thereby
  -- erase what was sent. Mappings cascade only when a connection with no runs
  -- is removed.
  connection_id uuid NOT NULL REFERENCES payroll_provider_connections(id) ON DELETE RESTRICT,
  -- The provider key the run talked to, snapshotted at creation.
  provider_key text NOT NULL,
  period_from date NOT NULL,
  period_to date NOT NULL,
  timezone text NOT NULL CHECK (char_length(timezone) BETWEEN 1 AND 64),
  status text NOT NULL
    CHECK (status IN ('draft', 'ready', 'submitted', 'succeeded', 'held', 'failed')),
  -- Version within (connection, period). A re-export is a new version; a
  -- sent run is never rewritten.
  run_version integer NOT NULL DEFAULT 1 CHECK (run_version >= 1),
  retry_of_run_id uuid REFERENCES payroll_export_runs(id) ON DELETE SET NULL,
  previous_run_id uuid REFERENCES payroll_export_runs(id) ON DELETE SET NULL,
  -- Immutable snapshots: the dataset (included approved entries, excluded
  -- counts, totals, period bounds) and the mapping set + version used.
  dataset_snapshot jsonb NOT NULL,
  mapping_snapshot jsonb NOT NULL,
  mapping_version integer NOT NULL,
  total_minutes bigint NOT NULL CHECK (total_minutes >= 0),
  total_entries integer NOT NULL CHECK (total_entries >= 0),
  total_workers integer NOT NULL DEFAULT 0 CHECK (total_workers >= 0),
  content_hash text CHECK (content_hash IS NULL OR content_hash ~ '^[0-9a-f]{64}$'),
  artifact_filename text,
  provider_reference text,
  -- Typed refusal for held runs: {unmapped_workers: [...], unmapped_pay_codes: [...]}.
  refusal jsonb,
  -- Dataset diff against previous_run_id, computed at creation.
  diff jsonb,
  -- Typed error code (`auth_failed`, `rate_limited`, ...) plus vendor words verbatim.
  error_code text,
  error_detail text,
  -- True after an attempt with unknown acceptance; blocks a later rejection
  -- from making the run retryable under a new provider key until resolved.
  submission_uncertain boolean NOT NULL DEFAULT false,
  submitted_by uuid REFERENCES users(id) ON DELETE SET NULL,
  submitted_at timestamptz,
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT payroll_export_runs_period_order CHECK (period_from <= period_to),
  CONSTRAINT uq_payroll_export_runs_period_version
    UNIQUE (org_id, connection_id, period_from, period_to, timezone, run_version)
);

CREATE INDEX idx_payroll_export_runs_org_recent
  ON payroll_export_runs (org_id, created_at DESC, id DESC);
CREATE INDEX idx_payroll_export_runs_attention
  ON payroll_export_runs (org_id, status)
  WHERE status IN ('held', 'failed');

-- One row per explicit submit attempt. Tracks reservations by request key so a
-- versioned resend after an uncertain outcome can resume, and keeps pending or
-- acceptance-unknown attempts visible so a later rejection cannot make the run
-- retryable under a new provider key.
CREATE TABLE payroll_export_submission_attempts (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  run_id uuid NOT NULL REFERENCES payroll_export_runs(id) ON DELETE CASCADE,
  request_key text,
  request_hash text NOT NULL,
  reserved_seq bigint,
  state text NOT NULL
    CHECK (state IN ('pending', 'uncertain', 'failed', 'succeeded')),
  -- Lease held while one request is calling the provider, so a concurrent
  -- request with the same key is refused instead of sharing the attempt.
  lease_expires_at timestamptz,
  error_code text,
  error_detail text,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_payroll_export_submission_attempts_request_key
    UNIQUE (org_id, request_key)
);
CREATE INDEX idx_payroll_export_submission_attempts_run
  ON payroll_export_submission_attempts (org_id, run_id);

CREATE TABLE payroll_export_artifacts (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  run_id uuid NOT NULL REFERENCES payroll_export_runs(id) ON DELETE CASCADE,
  filename text NOT NULL CHECK (btrim(filename) <> '' AND char_length(filename) <= 255),
  content_type text NOT NULL CHECK (char_length(content_type) <= 160),
  bytes bytea NOT NULL,
  sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_payroll_export_artifacts_run UNIQUE (run_id)
);


-- Row-level security on every new table.
ALTER TABLE payroll_provider_connections ENABLE ROW LEVEL SECURITY;
CREATE POLICY payroll_provider_connections_org ON payroll_provider_connections
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE payroll_worker_mappings ENABLE ROW LEVEL SECURITY;
CREATE POLICY payroll_worker_mappings_org ON payroll_worker_mappings
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE payroll_pay_code_mappings ENABLE ROW LEVEL SECURITY;
CREATE POLICY payroll_pay_code_mappings_org ON payroll_pay_code_mappings
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE payroll_export_runs ENABLE ROW LEVEL SECURITY;
CREATE POLICY payroll_export_runs_org ON payroll_export_runs
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE payroll_export_artifacts ENABLE ROW LEVEL SECURITY;
CREATE POLICY payroll_export_artifacts_org ON payroll_export_artifacts
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE payroll_export_submission_attempts ENABLE ROW LEVEL SECURITY;
CREATE POLICY payroll_export_submission_attempts_org ON payroll_export_submission_attempts
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

COMMENT ON TABLE payroll_provider_connections IS
  'One payroll provider connection per org: non-secret settings, sealed write-only credentials (AAD-bound to org/connection/provider), and the mapping version cursor.';
COMMENT ON TABLE payroll_worker_mappings IS
  'Per connection: Marula user to provider worker/employee/contractor id. Snapshotted on every export run; editing never rewrites past runs.';
COMMENT ON TABLE payroll_pay_code_mappings IS
  'Per connection: Marula work type/time category or standard key to provider pay code/pay item. No default substitution: an unmapped key holds the run.';
COMMENT ON TABLE payroll_export_runs IS
  'Immutable approved-time export ledger: period (local dates + IANA timezone), dataset and mapping snapshots, status, itemised refusal, vendor detail verbatim, content hash/provider reference, retry/re-export links.';
COMMENT ON TABLE payroll_export_artifacts IS
  'Deterministic file bytes + SHA-256 for one export run; downloadable only through the authenticated payroll permission and audited.';
COMMENT ON TABLE payroll_export_submission_attempts IS
  'Per submit attempt: idempotency key reservation, reserved version seq, and pending/uncertain/failed/succeeded outcome; guards recovery against duplicate exports.';

-- Backfill the new payroll permission pair onto the shipped Owner and Admin
-- preset rows so existing orgs' admins can reach the surface without a
-- restore. Mirrors `BuiltinRole::permissions()`: appended after `stock:move`
-- in the same order. No other preset is widened, and custom roles are not
-- touched (an org grants `payroll:read`/`payroll:manage` explicitly).
DO $presets$
DECLARE
  org record;
  grant_json jsonb;
BEGIN
  FOR org IN SELECT id FROM orgs LOOP
    FOREACH grant_json IN ARRAY ARRAY[
      '"payroll:read"'::jsonb,
      '"payroll:manage"'::jsonb
    ]
    LOOP
      UPDATE roles r
        SET permissions = r.permissions || grant_json
        WHERE r.org_id = org.id
          AND r.builtin IN ('owner', 'admin')
          AND NOT (r.permissions @> grant_json);
    END LOOP;
  END LOOP;
END
$presets$;

-- Platform event types for the new payroll domain events.
INSERT INTO event_types (event_type, source, label, description) VALUES
  ('payroll.connection_created', 'platform', 'Payroll connection created', 'A payroll provider connection was created for the org'),
  ('payroll.connection_updated', 'platform', 'Payroll connection updated', 'A payroll provider connection settings or credentials changed'),
  ('payroll.connection_deleted', 'platform', 'Payroll connection deleted', 'A payroll provider connection was removed'),
  ('payroll.mapping_changed', 'platform', 'Payroll mapping changed', 'A worker or pay-code mapping was created or updated'),
  ('payroll.mapping_removed', 'platform', 'Payroll mapping removed', 'A worker or pay-code mapping was removed'),
  ('payroll.export_created', 'platform', 'Payroll export created', 'A payroll export run was generated from approved time (ready or held)'),
  ('payroll.export_state_changed', 'platform', 'Payroll export state changed', 'A payroll export run moved state (submitted, succeeded, failed)'),
  ('payroll.export_downloaded', 'platform', 'Payroll export downloaded', 'An authenticated operator downloaded a payroll export artifact')
ON CONFLICT (event_type) DO NOTHING;
