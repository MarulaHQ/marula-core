-- Workflow engine expansion (issue #525).
--
-- Additive-first: every existing workflow document, run, step and simple
-- rule stays valid. The pieces:
--   1. automation_rules.subject_kind widens from ticket|board to the closed
--      eight-kind subject vocabulary, and trigger_filter stores the closed
--      board/client/event-field filter.
--   2. workflow_runs gains explicit subject/inputs/owner/schedule-origin
--      columns and allows the `schedule` trigger kind.
--   3. workflow_run_steps gains per-step AI evidence.
--   4. workflow_schedules + workflow_schedule_runs model typed cadence,
--      per-scope uniqueness and an idempotent per-slot ledger.
--   5. workflow_tasks holds first-class human work with RLS, concurrency-safe
--      completion state and inbox/due indexes.
--   6. notification kinds widen for workflow task assignment/overdue.
--   7. platform event_types rows register the new workflow events.

-- 1) subjects and trigger filter on automation rules -------------------------
ALTER TABLE automation_rules DROP CONSTRAINT automation_rules_subject_kind_check;
ALTER TABLE automation_rules ADD CONSTRAINT automation_rules_subject_kind_check
  CHECK (subject_kind IS NULL OR subject_kind IN
    ('ticket','board','client','asset','user','invoice','contract','organization'));

ALTER TABLE automation_rules
  ADD COLUMN trigger_filter jsonb NOT NULL DEFAULT '{}'::jsonb;

ALTER TABLE automation_rules
  ADD CONSTRAINT automation_rules_trigger_filter_shape
  CHECK (jsonb_typeof(trigger_filter) = 'object');

COMMENT ON COLUMN automation_rules.trigger_filter IS
  'Closed trigger filter: {board_id?, client_id?, event_fields?: {dotted.path: scalar}}. Validated by core-domain workflow_subjects.';

-- 2) workflow runs: subject, typed inputs, explicit owner and schedule origin --
ALTER TABLE workflow_runs
  ADD COLUMN owner_user_id uuid REFERENCES users(id) ON DELETE SET NULL,
  ADD COLUMN owner_recorded boolean NOT NULL DEFAULT false,
  ADD COLUMN subject_kind text,
  ADD COLUMN subject_id uuid,
  ADD COLUMN inputs jsonb NOT NULL DEFAULT '{}'::jsonb,
  ADD COLUMN schedule_id uuid,
  ADD COLUMN schedule_slot timestamptz;

ALTER TABLE workflow_runs
  ADD CONSTRAINT workflow_runs_subject_kind_check
  CHECK (subject_kind IS NULL OR subject_kind IN
    ('ticket','board','client','asset','user','invoice','contract','organization'));

ALTER TABLE workflow_runs
  ADD CONSTRAINT workflow_runs_inputs_shape
  CHECK (jsonb_typeof(inputs) = 'object');

ALTER TABLE workflow_runs DROP CONSTRAINT workflow_runs_trigger_kind_check;
ALTER TABLE workflow_runs ADD CONSTRAINT workflow_runs_trigger_kind_check
  CHECK (trigger_kind IN ('event','resume','operator_retry','manual','schedule'));

CREATE INDEX idx_workflow_runs_subject
  ON workflow_runs (org_id, subject_kind, subject_id, created_at DESC)
  WHERE subject_kind IS NOT NULL;

-- 4) schedules and the slot ledger -------------------------------------------
CREATE TABLE workflow_schedules (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  workflow_id uuid NOT NULL REFERENCES automation_rules(id) ON DELETE CASCADE,
  name text NOT NULL CHECK (btrim(name) <> '' AND char_length(name) <= 200),
  cadence text NOT NULL CHECK (cadence IN ('daily','weekly','monthly')),
  time_of_day time NOT NULL,
  day_of_week smallint CHECK (day_of_week IS NULL OR day_of_week BETWEEN 0 AND 6),
  -- 0 means the last calendar day of the month (month-end close); 1..=28
  -- exists in every month by construction.
  day_of_month smallint CHECK (day_of_month IS NULL OR day_of_month BETWEEN 0 AND 28),
  timezone text NOT NULL,
  scope_kind text NOT NULL CHECK (scope_kind IN ('organization','subject')),
  scope_key text NOT NULL,
  subject_kind text CHECK (subject_kind IS NULL OR subject_kind IN
    ('ticket','board','client','asset','user','invoice','contract','organization')),
  subject_id uuid,
  enabled boolean NOT NULL DEFAULT true,
  next_run_at timestamptz NOT NULL,
  last_run_at timestamptz,
  last_error text CHECK (last_error IS NULL OR char_length(last_error) <= 2000),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT workflow_schedules_cadence_shape CHECK (
    (cadence = 'daily' AND day_of_week IS NULL AND day_of_month IS NULL)
    OR (cadence = 'weekly' AND day_of_week IS NOT NULL AND day_of_month IS NULL)
    OR (cadence = 'monthly' AND day_of_week IS NULL AND day_of_month IS NOT NULL)
  ),
  CONSTRAINT workflow_schedules_scope_shape CHECK (
    (scope_kind = 'organization' AND subject_kind IS NULL AND subject_id IS NULL
       AND scope_key = 'org')
    OR (scope_kind = 'subject' AND subject_kind IS NOT NULL AND subject_id IS NOT NULL
       AND scope_key = ('subject:' || subject_kind || ':' || subject_id::text))
  ),
  CONSTRAINT uq_workflow_schedules_workflow_scope UNIQUE (workflow_id, scope_key)
);

CREATE INDEX idx_workflow_schedules_due
  ON workflow_schedules (next_run_at, id) WHERE enabled;
CREATE INDEX idx_workflow_schedules_org
  ON workflow_schedules (org_id, workflow_id);

ALTER TABLE workflow_schedules ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_schedules_org ON workflow_schedules
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE workflow_runs
  ADD CONSTRAINT workflow_runs_schedule_fk
  FOREIGN KEY (schedule_id) REFERENCES workflow_schedules(id) ON DELETE SET NULL;

CREATE TABLE workflow_schedule_runs (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  schedule_id uuid NOT NULL REFERENCES workflow_schedules(id) ON DELETE CASCADE,
  workflow_id uuid REFERENCES automation_rules(id) ON DELETE SET NULL,
  slot timestamptz NOT NULL,
  status text NOT NULL CHECK (status IN ('started','missed','failed')),
  run_id uuid REFERENCES workflow_runs(id) ON DELETE SET NULL,
  job_id uuid REFERENCES jobs(id) ON DELETE SET NULL,
  error text CHECK (error IS NULL OR char_length(error) <= 2000),
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_workflow_schedule_runs_slot UNIQUE (schedule_id, slot)
);

CREATE INDEX idx_workflow_schedule_runs_schedule
  ON workflow_schedule_runs (org_id, schedule_id, slot DESC);

ALTER TABLE workflow_schedule_runs ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_schedule_runs_org ON workflow_schedule_runs
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

-- 5) human tasks -------------------------------------------------------------
CREATE TABLE workflow_tasks (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  run_id uuid NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
  rule_id uuid REFERENCES automation_rules(id) ON DELETE SET NULL,
  node_id text NOT NULL,
  iteration integer NOT NULL DEFAULT 0 CHECK (iteration >= 0),
  title text NOT NULL CHECK (btrim(title) <> '' AND char_length(title) <= 300),
  instructions text CHECK (instructions IS NULL OR char_length(instructions) <= 20000),
  assignee_kind text NOT NULL
    CHECK (assignee_kind IN ('user','role','subject_owner','starter','any')),
  assignee_user_id uuid REFERENCES users(id) ON DELETE SET NULL,
  assignee_role text,
  subject_kind text CHECK (subject_kind IS NULL OR subject_kind IN
    ('ticket','board','client','asset','user','invoice','contract','organization')),
  subject_id uuid,
  client_id uuid REFERENCES clients(id) ON DELETE SET NULL,
  status text NOT NULL DEFAULT 'open'
    CHECK (status IN ('open','completed','waived','expired','cancelled')),
  due_at timestamptz,
  expires_at timestamptz NOT NULL,
  form jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(form) = 'array'),
  checklist jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(checklist) = 'array'),
  evidence jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(evidence) = 'object'),
  completed_at timestamptz,
  completed_by uuid REFERENCES users(id) ON DELETE SET NULL,
  completion_note text CHECK (completion_note IS NULL OR char_length(completion_note) <= 4000),
  completion_fields jsonb NOT NULL DEFAULT '{}'::jsonb
    CHECK (jsonb_typeof(completion_fields) = 'object'),
  completion_files jsonb NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(completion_files) = 'array'),
  waiver_reason text CHECK (waiver_reason IS NULL OR char_length(waiver_reason) <= 2000),
  expired_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT workflow_tasks_assignee_shape CHECK (
    (assignee_kind = 'user' AND assignee_user_id IS NOT NULL)
    OR (assignee_kind = 'role' AND assignee_role IS NOT NULL)
    OR assignee_kind IN ('subject_owner','starter','any')
  ),
  CONSTRAINT workflow_tasks_status_shape CHECK (
    (status = 'open' AND completed_at IS NULL AND completed_by IS NULL
       AND waiver_reason IS NULL AND expired_at IS NULL)
    OR (status = 'completed' AND completed_at IS NOT NULL
       AND completed_by IS NOT NULL AND waiver_reason IS NULL)
    OR (status = 'waived' AND completed_at IS NOT NULL
       AND completed_by IS NOT NULL AND waiver_reason IS NOT NULL)
    OR (status = 'expired' AND expired_at IS NOT NULL)
    OR status = 'cancelled'
  ),
  CONSTRAINT uq_workflow_tasks_run_node_iter UNIQUE (run_id, node_id, iteration)
);

CREATE INDEX idx_workflow_tasks_user_inbox
  ON workflow_tasks (org_id, assignee_user_id, status, due_at)
  WHERE assignee_user_id IS NOT NULL;
CREATE INDEX idx_workflow_tasks_role_inbox
  ON workflow_tasks (org_id, assignee_role, status, due_at)
  WHERE assignee_role IS NOT NULL;
CREATE INDEX idx_workflow_tasks_run ON workflow_tasks (org_id, run_id);
CREATE INDEX idx_workflow_tasks_subject
  ON workflow_tasks (org_id, subject_kind, subject_id)
  WHERE subject_kind IS NOT NULL;
CREATE INDEX idx_workflow_tasks_expiry
  ON workflow_tasks (expires_at) WHERE status = 'open';
CREATE INDEX idx_workflow_tasks_overdue
  ON workflow_tasks (org_id, due_at) WHERE status = 'open' AND due_at IS NOT NULL;

ALTER TABLE workflow_tasks ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_tasks_org ON workflow_tasks
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

-- 3) per-step AI evidence ----------------------------------------------------
ALTER TABLE workflow_run_steps
  ADD COLUMN ai jsonb;

ALTER TABLE workflow_run_steps
  ADD CONSTRAINT workflow_run_steps_ai_shape
  CHECK (ai IS NULL OR jsonb_typeof(ai) = 'object');

-- Update the run ledger guard to protect the new identity/provenance
-- columns and permit referential releases of the new owner/schedule refs.
CREATE OR REPLACE FUNCTION workflow_runs_ledger_guard() RETURNS trigger AS $$
DECLARE
  from_referential_action boolean := pg_trigger_depth() >= 2;
  pointers_changed boolean;
  release_only boolean;
BEGIN
  IF pg_column_size(NEW.rule_definition) > 262144
     OR (NEW.resume_cursor IS NOT NULL
         AND pg_column_size(NEW.resume_cursor) > 262144)
     OR (NEW.inputs IS NOT NULL AND pg_column_size(NEW.inputs) > 65536)
     OR (NEW.error IS NOT NULL AND length(NEW.error) > 4000)
  THEN
    RAISE EXCEPTION
      'workflow_runs: document, cursor, inputs or error exceeds the ledger cap (row %)', NEW.id;
  END IF;
  IF TG_OP = 'UPDATE' THEN
    IF NEW.org_id <> OLD.org_id
       OR NEW.rule_name <> OLD.rule_name
       OR NEW.rule_version <> OLD.rule_version
       OR NEW.rule_definition <> OLD.rule_definition
       OR NEW.catalogue_version <> OLD.catalogue_version
       OR NEW.trigger_kind <> OLD.trigger_kind
       OR NEW.subject_kind IS DISTINCT FROM OLD.subject_kind
       OR NEW.subject_id IS DISTINCT FROM OLD.subject_id
       OR NEW.inputs IS DISTINCT FROM OLD.inputs
       OR NEW.schedule_slot IS DISTINCT FROM OLD.schedule_slot
       OR NEW.started_at <> OLD.started_at
       OR NEW.created_at <> OLD.created_at
    THEN
      RAISE EXCEPTION
        'workflow_runs is an audit ledger: identity and provenance columns are immutable (row %)',
        OLD.id;
    END IF;

    pointers_changed :=
         NEW.rule_id IS DISTINCT FROM OLD.rule_id
      OR NEW.trigger_event_id IS DISTINCT FROM OLD.trigger_event_id
      OR NEW.trigger_job_id IS DISTINCT FROM OLD.trigger_job_id
      OR NEW.trigger_user_id IS DISTINCT FROM OLD.trigger_user_id
      OR NEW.owner_user_id IS DISTINCT FROM OLD.owner_user_id
      OR NEW.schedule_id IS DISTINCT FROM OLD.schedule_id
      OR NEW.resumed_from IS DISTINCT FROM OLD.resumed_from
      OR NEW.retry_of IS DISTINCT FROM OLD.retry_of;
    release_only :=
         (NEW.rule_id IS NOT DISTINCT FROM OLD.rule_id
            OR (OLD.rule_id IS NOT NULL AND NEW.rule_id IS NULL))
     AND (NEW.trigger_event_id IS NOT DISTINCT FROM OLD.trigger_event_id
            OR (OLD.trigger_event_id IS NOT NULL AND NEW.trigger_event_id IS NULL))
     AND (NEW.trigger_job_id IS NOT DISTINCT FROM OLD.trigger_job_id
            OR (OLD.trigger_job_id IS NOT NULL AND NEW.trigger_job_id IS NULL))
     AND (NEW.trigger_user_id IS NOT DISTINCT FROM OLD.trigger_user_id
            OR (OLD.trigger_user_id IS NOT NULL AND NEW.trigger_user_id IS NULL))
     AND (NEW.owner_user_id IS NOT DISTINCT FROM OLD.owner_user_id
            OR (OLD.owner_user_id IS NOT NULL AND NEW.owner_user_id IS NULL))
     AND (NEW.schedule_id IS NOT DISTINCT FROM OLD.schedule_id
            OR (OLD.schedule_id IS NOT NULL AND NEW.schedule_id IS NULL))
     AND (NEW.resumed_from IS NOT DISTINCT FROM OLD.resumed_from
            OR (OLD.resumed_from IS NOT NULL AND NEW.resumed_from IS NULL))
     AND (NEW.retry_of IS NOT DISTINCT FROM OLD.retry_of
            OR (OLD.retry_of IS NOT NULL AND NEW.retry_of IS NULL));

    IF pointers_changed AND NOT (from_referential_action AND release_only) THEN
      RAISE EXCEPTION
        'workflow_runs is an audit ledger: identity and provenance columns are immutable (row %)',
        OLD.id;
    END IF;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION workflow_run_steps_ledger_guard() RETURNS trigger AS $$
BEGIN
  IF (NEW.input IS NOT NULL AND pg_column_size(NEW.input) > 65536)
     OR (NEW.output IS NOT NULL AND pg_column_size(NEW.output) > 262144)
     OR (NEW.ai IS NOT NULL AND pg_column_size(NEW.ai) > 65536)
     OR (NEW.error IS NOT NULL AND length(NEW.error) > 4000)
  THEN
    RAISE EXCEPTION
      'workflow_run_steps: input, output, ai or error exceeds the ledger cap (step %)', NEW.id;
  END IF;
  IF TG_OP = 'UPDATE' THEN
    IF NEW.org_id <> OLD.org_id
       OR NEW.run_id <> OLD.run_id
       OR NEW.step_index <> OLD.step_index
       OR NEW.node_id <> OLD.node_id
       OR NEW.node_label <> OLD.node_label
       OR NEW.attempt <> OLD.attempt
       OR NEW.iteration IS DISTINCT FROM OLD.iteration
       OR NEW.input <> OLD.input
       OR NEW.started_at <> OLD.started_at
    THEN
      RAISE EXCEPTION
        'workflow_run_steps is an audit ledger: identity and input columns are immutable (step %)',
        OLD.id;
    END IF;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- 6) notification kinds for workflow tasks -----------------------------------
ALTER TABLE notifications DROP CONSTRAINT notifications_kind_check;
ALTER TABLE notifications ADD CONSTRAINT notifications_kind_check
  CHECK (kind IN ('mention','assignment','sla_risk','sla_breach','escalation',
                  'missing_time','ticket_update','report_delivery','ai_cap_warn',
                  'secret_rotation','dedupe_report','stock_low','scan_detection',
                  'workflow_task','workflow_task_overdue'));

ALTER TABLE notification_preferences DROP CONSTRAINT notification_preferences_kind_check;
ALTER TABLE notification_preferences ADD CONSTRAINT notification_preferences_kind_check
  CHECK (kind IN ('mention','assignment','sla_risk','sla_breach','escalation',
                  'missing_time','ticket_update','report_delivery','ai_cap_warn',
                  'secret_rotation','dedupe_report','stock_low','scan_detection',
                  'workflow_task','workflow_task_overdue'));

ALTER TABLE notification_org_defaults DROP CONSTRAINT notification_org_defaults_kind_check;
ALTER TABLE notification_org_defaults ADD CONSTRAINT notification_org_defaults_kind_check
  CHECK (kind IN ('mention','assignment','sla_risk','sla_breach','escalation',
                  'missing_time','ticket_update','report_delivery','ai_cap_warn',
                  'secret_rotation','dedupe_report','stock_low','scan_detection',
                  'workflow_task','workflow_task_overdue'));

-- 7) platform event types for the new workflow events ------------------------
INSERT INTO event_types (event_type, source, label, description) VALUES
  ('workflow.started', 'platform', 'Workflow started', 'A workflow run started (manual, schedule or event)'),
  ('workflow.simulated', 'platform', 'Workflow simulated', 'A workflow simulation previewed steps without side effects'),
  ('workflow.task_assigned', 'platform', 'Workflow task assigned', 'A human task was assigned to a member or role'),
  ('workflow.task_completed', 'platform', 'Workflow task completed', 'A human task was completed with evidence'),
  ('workflow.task_waived', 'platform', 'Workflow task waived', 'A human task was waived with a reason'),
  ('workflow.task_expired', 'platform', 'Workflow task expired', 'A human task passed its expiry'),
  ('workflow.schedule_fired', 'platform', 'Workflow schedule fired', 'A workflow schedule started a run for a slot'),
  ('workflow.schedule_missed', 'platform', 'Workflow schedule missed', 'A workflow schedule skipped a missed slot without replaying a backlog')
ON CONFLICT (event_type) DO NOTHING;

-- 8) durable AI invocation results -------------------------------------------
-- One paid workflow AI call's result, keyed by the worker's stable invocation
-- identity (job + node + iteration/step). A replayed queue job recovers the
-- completed response before dispatching the provider again; the row commits
-- in the same transaction as the usage ledger entry. RLS matches every other
-- org-owned workflow table.
CREATE TABLE workflow_ai_results (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  -- The run that owns this invocation. Purging an expired terminal run
  -- cascades its cached AI responses, so replay-only storage stays bounded
  -- by the run-retention window instead of growing forever.
  run_id uuid NOT NULL REFERENCES workflow_runs(id) ON DELETE CASCADE,
  request_id text NOT NULL CHECK (btrim(request_id) <> '' AND char_length(request_id) <= 300),
  node_type text NOT NULL CHECK (node_type IN ('decision.ask','ai.completion','ai.transcription')),
  response jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_workflow_ai_results_request UNIQUE (org_id, request_id)
);
CREATE INDEX workflow_ai_results_run_idx ON workflow_ai_results (run_id);

ALTER TABLE workflow_ai_results ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_ai_results_org ON workflow_ai_results
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);
