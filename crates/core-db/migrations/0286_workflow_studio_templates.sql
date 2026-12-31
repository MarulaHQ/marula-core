-- Workflow studio, template catalogue and lifecycle (issue #539).
--
-- Additive: existing workflow documents and simple rules stay valid. The
-- catalogue itself is code-owned (`core_domain::workflow_templates`); this
-- migration stores the per-org install/lineage/update state and the
-- lifecycle fields the studio edits on `automation_rules`.

ALTER TABLE automation_rules
  ADD COLUMN template_key text,
  ADD COLUMN template_version integer CHECK (template_version IS NULL OR template_version > 0),
  ADD COLUMN forked_from uuid REFERENCES automation_rules(id) ON DELETE SET NULL,
  ADD COLUMN archived_at timestamptz,
  ADD COLUMN paused_at timestamptz;

-- Lock note: these non-concurrent CREATE INDEX statements take a brief
-- SHARE/ACCESS EXCLUSIVE lock on automation_rules during the migration
-- transaction. That table is per-tenant workflow metadata, so the write pause
-- is short; a concurrent index cannot run inside the transaction that adds the
-- columns it indexes.
CREATE INDEX idx_automation_rules_template_key
  ON automation_rules (org_id, template_key)
  WHERE template_key IS NOT NULL;
CREATE INDEX idx_automation_rules_forked_from
  ON automation_rules (forked_from)
  WHERE forked_from IS NOT NULL;
CREATE INDEX idx_automation_rules_archived
  ON automation_rules (org_id, archived_at)
  WHERE archived_at IS NOT NULL;

-- One install row per workflow that carries template lineage. `base_definition`
-- is the exact shipped document the org received, so an update preview can
-- distinguish an untouched copy from local customisation without relying on
-- historical template versions still being compiled into the binary.
CREATE TABLE workflow_template_installs (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  workflow_id uuid NOT NULL REFERENCES automation_rules(id) ON DELETE CASCADE,
  template_key text NOT NULL CHECK (btrim(template_key) <> '' AND char_length(template_key) <= 200),
  template_version integer NOT NULL CHECK (template_version > 0),
  base_definition jsonb NOT NULL CHECK (jsonb_typeof(base_definition) = 'object'),
  dismissed_version integer CHECK (dismissed_version IS NULL OR dismissed_version > 0),
  setup_confirmed_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_workflow_template_installs_workflow UNIQUE (org_id, workflow_id)
);

CREATE INDEX idx_workflow_template_installs_key
  ON workflow_template_installs (org_id, template_key);

ALTER TABLE workflow_template_installs ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_template_installs_org ON workflow_template_installs
  FOR ALL
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

-- Org-level catalogue sync state. Storing the digest makes the upgrade sync
-- cheap when the shipped catalogue has not changed and tells an operator
-- which catalogue version an org has seen.
CREATE TABLE workflow_template_org_state (
  org_id uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
  catalogue_digest text NOT NULL,
  synced_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE workflow_template_org_state ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_template_org_state_org ON workflow_template_org_state
  FOR ALL
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

INSERT INTO event_types (event_type, source, label, description) VALUES
  ('workflow.template_installed', 'platform', 'Workflow template installed', 'A shipped workflow template was installed into an organisation'),
  ('workflow.template_used', 'platform', 'Workflow template used', 'A workflow was created from a template'),
  ('workflow.template_forked', 'platform', 'Workflow forked', 'A workflow was duplicated or forked into an independent copy'),
  ('workflow.template_update_applied', 'platform', 'Workflow template update applied', 'An organisation applied the latest shipped template version'),
  ('workflow.template_reset', 'platform', 'Workflow reset to template', 'An organisation reset a workflow to its shipped template'),
  ('workflow.template_update_dismissed', 'platform', 'Workflow template update dismissed', 'An organisation dismissed a template update for a workflow'),
  ('workflow.archived', 'platform', 'Workflow archived', 'A workflow was archived and can be restored'),
  ('workflow.restored', 'platform', 'Workflow restored', 'An archived workflow was restored'),
  ('workflow.setup_confirmed', 'platform', 'Workflow setup confirmed', 'An admin confirmed a workflow template setup requirement')
ON CONFLICT (event_type) DO NOTHING;
