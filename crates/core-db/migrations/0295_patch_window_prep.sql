-- Default patch-window preparation workflow support (issue #416).
--
-- Additive only:
--   1. patch_windows stores one prep window per client and schedule slot (or
--      ad-hoc manual start), its conflict/risk snapshot, schedule confirmation
--      and conflict acknowledgement, notice state, linked work references and
--      recorded outcome, with org RLS.
--   2. patch_window_notifications stores one idempotent recipient delivery
--      row per window and email address, with org RLS.
--   3. The editable outbound email template `patch_window_notice` is seeded
--      for every existing org (new orgs seed it from the catalogue).
--   4. platform event_types rows for the patch-window lifecycle events.

CREATE TABLE patch_windows (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  workflow_id uuid REFERENCES automation_rules(id) ON DELETE SET NULL,
  run_id uuid REFERENCES workflow_runs(id) ON DELETE SET NULL,
  client_id uuid NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
  window_key text NOT NULL CHECK (btrim(window_key) <> '' AND char_length(window_key) <= 80),
  slot timestamptz,
  window_start timestamptz NOT NULL,
  window_end timestamptz NOT NULL,
  timezone text NOT NULL CHECK (btrim(timezone) <> '' AND char_length(timezone) <= 80),
  lead_time_hours integer NOT NULL DEFAULT 72 CHECK (lead_time_hours >= 0 AND lead_time_hours <= 8760),
  scope text CHECK (scope IS NULL OR char_length(scope) <= 2000),
  site_ids jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(site_ids) = 'array'),
  responsible_user_id uuid REFERENCES users(id) ON DELETE SET NULL,
  responsible_team text CHECK (responsible_team IS NULL OR char_length(responsible_team) <= 200),
  maintenance_note text CHECK (maintenance_note IS NULL OR char_length(maintenance_note) <= 4000),
  status text NOT NULL DEFAULT 'prep'
    CHECK (status IN ('prep','confirmed','in_progress','completed','cancelled')),
  conflicts jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(conflicts) = 'array'),
  risks jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(risks) = 'array'),
  has_conflicts boolean NOT NULL DEFAULT false,
  schedule_confirmed_at timestamptz,
  schedule_confirmed_by uuid REFERENCES users(id) ON DELETE SET NULL,
  conflict_acknowledged boolean NOT NULL DEFAULT false,
  conflict_acknowledged_at timestamptz,
  conflict_acknowledged_by uuid REFERENCES users(id) ON DELETE SET NULL,
  confirm_notes text CHECK (confirm_notes IS NULL OR char_length(confirm_notes) <= 8000),
  risks_reviewed_at timestamptz,
  risks_reviewed_by uuid REFERENCES users(id) ON DELETE SET NULL,
  risk_notes text CHECK (risk_notes IS NULL OR char_length(risk_notes) <= 8000),
  risk_links text CHECK (risk_links IS NULL OR char_length(risk_links) <= 8000),
  notice_state text NOT NULL DEFAULT 'not_sent'
    CHECK (notice_state IN ('not_sent','queued','held','failed')),
  notice_detail text CHECK (notice_detail IS NULL OR char_length(notice_detail) <= 2000),
  notice_sent_at timestamptz,
  work_project_id uuid REFERENCES projects(id) ON DELETE SET NULL,
  work_task_ids jsonb NOT NULL DEFAULT '[]'::jsonb CHECK (jsonb_typeof(work_task_ids) = 'array'),
  work_lined_up_at timestamptz,
  work_lined_up_by uuid REFERENCES users(id) ON DELETE SET NULL,
  outcome text CHECK (outcome IS NULL OR outcome IN ('went_ahead','blocked','cancelled')),
  outcome_notes text CHECK (outcome_notes IS NULL OR char_length(outcome_notes) <= 8000),
  outcome_evidence text CHECK (outcome_evidence IS NULL OR char_length(outcome_evidence) <= 4000),
  follow_up_needed boolean NOT NULL DEFAULT false,
  follow_up_task_id uuid REFERENCES project_tasks(id) ON DELETE SET NULL,
  outcome_recorded_by uuid REFERENCES users(id) ON DELETE SET NULL,
  outcome_recorded_at timestamptz,
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT patch_windows_time_shape CHECK (window_end > window_start),
  CONSTRAINT patch_windows_outcome_shape CHECK (
    (outcome IS NULL AND outcome_recorded_at IS NULL)
    OR (outcome IS NOT NULL AND outcome_recorded_at IS NOT NULL)
  ),
  CONSTRAINT patch_windows_conflict_ack_shape CHECK (
    conflict_acknowledged_at IS NULL OR conflict_acknowledged = true
  )
);

CREATE UNIQUE INDEX uq_patch_windows_run
  ON patch_windows (run_id)
  WHERE run_id IS NOT NULL;
CREATE UNIQUE INDEX uq_patch_windows_key
  ON patch_windows (org_id, workflow_id, client_id, window_key)
  WHERE workflow_id IS NOT NULL;
CREATE INDEX idx_patch_windows_client
  ON patch_windows (org_id, client_id, window_start DESC);
CREATE INDEX idx_patch_windows_upcoming
  ON patch_windows (org_id, client_id, window_end)
  WHERE outcome IS NULL;

ALTER TABLE patch_windows ENABLE ROW LEVEL SECURITY;
CREATE POLICY patch_windows_org ON patch_windows
  FOR ALL
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

CREATE TABLE patch_window_notifications (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  window_id uuid NOT NULL REFERENCES patch_windows(id) ON DELETE CASCADE,
  contact_id uuid REFERENCES contacts(id) ON DELETE SET NULL,
  email text NOT NULL CHECK (btrim(email) <> '' AND char_length(email) <= 320),
  status text NOT NULL CHECK (status IN ('queued','held','failed')),
  email_message_id uuid REFERENCES email_messages(id) ON DELETE SET NULL,
  detail text CHECK (detail IS NULL OR char_length(detail) <= 2000),
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_patch_window_notifications_email UNIQUE (org_id, window_id, email)
);

CREATE INDEX idx_patch_window_notifications_window
  ON patch_window_notifications (org_id, window_id, created_at);

ALTER TABLE patch_window_notifications ENABLE ROW LEVEL SECURITY;
CREATE POLICY patch_window_notifications_org ON patch_window_notifications
  FOR ALL
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

-- Backfill the editable patch-window notice template for existing orgs.
DO $$
DECLARE
  org record;
BEGIN
  FOR org IN SELECT id FROM orgs LOOP
    IF NOT EXISTS (
      SELECT 1 FROM templates tpl
       WHERE tpl.org_id = org.id AND tpl.kind = 'email' AND tpl.slug = 'patch_window_notice'
    ) THEN
      INSERT INTO templates (id, org_id, kind, slug, name, description, subject, body, html, variables, builtin, is_system)
      VALUES (
        gen_random_uuid(),
        org.id,
        'email',
        'patch_window_notice',
        'Patch window notice',
        'The notice sent to client contacts before a scheduled patch window.',
        'Upcoming patch window for {{client.name}}: {{patch.window_start}}',
        E'Hello {{contact.name}},\n\nWe have scheduled a patch window for {{client.name}} from {{patch.window_start}} to {{patch.window_end}} ({{patch.timezone}}).\n\nScope: {{patch.scope}}\n{{patch.note}}\n\nReply to this message if this time does not work for you.\n\n{{org.name}}',
        NULL,
        '[]'::jsonb,
        NULL,
        false
      );
    END IF;
  END LOOP;
END $$;

INSERT INTO event_types (event_type, source, label, description) VALUES
  ('workflow.patch_window_opened', 'platform', 'Patch window opened', 'A patch-window preparation window was opened for a client'),
  ('workflow.patch_window_confirmed', 'platform', 'Patch window confirmed', 'A person confirmed a patch window and acknowledged any conflicts'),
  ('workflow.patch_window_notified', 'platform', 'Patch window contacts notified', 'Client contacts were notified or the held/failed state was recorded for a patch window'),
  ('workflow.patch_window_work_lined_up', 'platform', 'Patch window work lined up', 'Pre-window technician work was created and linked to a patch window'),
  ('workflow.patch_window_outcome_recorded', 'platform', 'Patch window outcome recorded', 'The went ahead, blocked or cancelled outcome was recorded for a patch window')
ON CONFLICT (event_type) DO NOTHING;
