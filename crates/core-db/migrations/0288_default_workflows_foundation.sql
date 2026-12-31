-- Default workflows wave 1 foundation (issues #409, #411, #413, #414).
--
-- Additive only:
--   1. workflow_schedules gains typed inputs so a per-client schedule can
--      carry the workflow's optional configuration (for example the backup
--      verification responsible team and restore cadence).
--   2. workflow_verification_results stores typed verification/restore
--      results per client and period, with RLS.
--   3. workflow_followups stores at most one follow-up per
--      client + period + failure kind, with RLS, so retries and replays can
--      never open duplicate tickets and a later pass can resolve the row.
--   4. platform event_types rows for the verification lifecycle events.

ALTER TABLE workflow_schedules
  ADD COLUMN inputs jsonb NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE workflow_schedules
  ADD CONSTRAINT workflow_schedules_inputs_shape
  CHECK (jsonb_typeof(inputs) = 'object');

CREATE TABLE workflow_verification_results (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  workflow_id uuid REFERENCES automation_rules(id) ON DELETE SET NULL,
  run_id uuid REFERENCES workflow_runs(id) ON DELETE SET NULL,
  client_id uuid NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
  period_key text NOT NULL CHECK (btrim(period_key) <> '' AND char_length(period_key) <= 64),
  slot timestamptz,
  due_at timestamptz NOT NULL,
  restore_due boolean NOT NULL DEFAULT false,
  verification_result text
    CHECK (verification_result IS NULL OR verification_result IN ('pass','fail','not_verified')),
  verification_notes text CHECK (verification_notes IS NULL OR char_length(verification_notes) <= 8000),
  verification_evidence text CHECK (verification_evidence IS NULL OR char_length(verification_evidence) <= 4000),
  verified_by uuid REFERENCES users(id) ON DELETE SET NULL,
  verified_at timestamptz,
  restore_result text
    CHECK (restore_result IS NULL OR restore_result IN ('pass','fail','not_verified')),
  restore_notes text CHECK (restore_notes IS NULL OR char_length(restore_notes) <= 8000),
  restore_evidence text CHECK (restore_evidence IS NULL OR char_length(restore_evidence) <= 4000),
  restore_verified_by uuid REFERENCES users(id) ON DELETE SET NULL,
  restore_verified_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_workflow_verification_results_period
    UNIQUE (org_id, workflow_id, client_id, period_key),
  CONSTRAINT workflow_verification_result_shape CHECK (
    (verification_result IS NULL AND verified_at IS NULL)
    OR (verification_result IS NOT NULL AND verified_at IS NOT NULL)
  ),
  CONSTRAINT workflow_verification_restore_shape CHECK (
    (restore_result IS NULL AND restore_verified_at IS NULL)
    OR (restore_result IS NOT NULL AND restore_verified_at IS NOT NULL)
  )
);

CREATE INDEX idx_workflow_verification_results_client
  ON workflow_verification_results (org_id, client_id, created_at DESC);
CREATE INDEX idx_workflow_verification_results_due
  ON workflow_verification_results (org_id, due_at)
  WHERE verification_result IS NULL;
CREATE INDEX idx_workflow_verification_results_restore_due
  ON workflow_verification_results (org_id, due_at)
  WHERE restore_due AND restore_result IS NULL;

ALTER TABLE workflow_verification_results ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_verification_results_org ON workflow_verification_results
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

CREATE TABLE workflow_followups (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  client_id uuid NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
  workflow_id uuid REFERENCES automation_rules(id) ON DELETE SET NULL,
  result_id uuid REFERENCES workflow_verification_results(id) ON DELETE CASCADE,
  period_key text NOT NULL CHECK (btrim(period_key) <> '' AND char_length(period_key) <= 64),
  failure_kind text NOT NULL CHECK (failure_kind IN
    ('verification_failed','restore_failed','missed','restore_missed')),
  status text NOT NULL DEFAULT 'open' CHECK (status IN ('open','resolved')),
  ticket_id uuid REFERENCES tickets(id) ON DELETE SET NULL,
  summary text NOT NULL CHECK (btrim(summary) <> '' AND char_length(summary) <= 4000),
  resolved_at timestamptz,
  resolved_by_run_id uuid REFERENCES workflow_runs(id) ON DELETE SET NULL,
  resolution_note text CHECK (resolution_note IS NULL OR char_length(resolution_note) <= 2000),
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_workflow_followups_period_kind
    UNIQUE (org_id, client_id, period_key, failure_kind),
  CONSTRAINT workflow_followups_status_shape CHECK (
    (status = 'open' AND resolved_at IS NULL)
    OR (status = 'resolved' AND resolved_at IS NOT NULL)
  )
);

CREATE INDEX idx_workflow_followups_client
  ON workflow_followups (org_id, client_id, status, created_at DESC);
CREATE INDEX idx_workflow_followups_ticket
  ON workflow_followups (org_id, ticket_id)
  WHERE ticket_id IS NOT NULL;

ALTER TABLE workflow_followups ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_followups_org ON workflow_followups
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

INSERT INTO event_types (event_type, source, label, description) VALUES
  ('workflow.verification_opened', 'platform', 'Verification period opened', 'A workflow verification period opened for a client'),
  ('workflow.verification_recorded', 'platform', 'Verification result recorded', 'A typed verification or restore result was recorded'),
  ('workflow.verification_followup_created', 'platform', 'Verification follow-up created', 'A verification failure or miss opened a follow-up'),
  ('workflow.verification_followup_resolved', 'platform', 'Verification follow-up resolved', 'A later verification pass resolved a follow-up'),
  ('api_key.revoked', 'platform', 'API key revoked', 'An API key was revoked')
ON CONFLICT (event_type) DO NOTHING;
