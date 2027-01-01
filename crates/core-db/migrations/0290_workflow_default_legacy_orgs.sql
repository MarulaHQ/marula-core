-- Workflow defaults migration (issue #559).
--
-- Marks the organisations that existed before the ticket-lifecycle default
-- workflows shipped. `sync_org_templates` reads this marker once when it
-- installs a legacy-owned default (ticket received confirmation, CSAT on
-- close) so existing orgs keep their current behaviour while fresh orgs get
-- the safe paused defaults. The marker is additive and keyed by org_id with
-- the standard RLS policy.

CREATE TABLE workflow_legacy_orgs (
  org_id uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
  marked_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE workflow_legacy_orgs ENABLE ROW LEVEL SECURITY;
CREATE POLICY workflow_legacy_orgs_org ON workflow_legacy_orgs
  FOR ALL
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

-- Every org already in the database at migration time had the legacy
-- behaviours (always-send inbound confirmation; opt-in CSAT settings) before
-- the default workflows existed. Orgs registered later are absent.
INSERT INTO workflow_legacy_orgs (org_id)
SELECT id FROM orgs
ON CONFLICT (org_id) DO NOTHING;
