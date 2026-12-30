-- Client lifecycle (issue #527): an explicit effective-dated active/churned
-- lifecycle for clients, an append-only event history, an honest active
-- backfill, and RLS-safe read models for the #423 marts.
--
-- Doctrine: a client is never churned by implication. Contract expiry, invoice
-- activity and ticket silence do not change this state; a person records the
-- churn with an effective date and a reason, and reactivation appends another
-- event. The current fields on `clients` are a denormalized read of the latest
-- event, updated in the same transaction by the trigger below.
--
-- Backfill: every existing client becomes `active`, with
-- `lifecycle_started_on = (created_at AT TIME ZONE 'UTC')::date`. No ended
-- date is invented. One opening `active` event per client records the start
-- with `actor_user_id = NULL` and `origin = 'backfill'`.
--
-- Lock cost: the ALTER TABLE column additions and the backfill UPDATE take an
-- ACCESS EXCLUSIVE lock on `clients`, a small directory table; the new event
-- table and its indexes start empty. The CHECK constraints are added NOT VALID
-- and validated in the same migration after the backfill.

ALTER TABLE clients
  ADD COLUMN lifecycle_state text NOT NULL DEFAULT 'active',
  ADD COLUMN lifecycle_started_on date,
  ADD COLUMN lifecycle_ended_on date,
  ADD COLUMN lifecycle_end_reason text;

UPDATE clients
SET lifecycle_started_on = (created_at AT TIME ZONE 'UTC')::date
WHERE lifecycle_started_on IS NULL;

ALTER TABLE clients
  ALTER COLUMN lifecycle_started_on SET DEFAULT ((now() AT TIME ZONE 'UTC')::date),
  ALTER COLUMN lifecycle_started_on SET NOT NULL,
  ADD CONSTRAINT clients_lifecycle_state_check
    CHECK (lifecycle_state IN ('active', 'churned')) NOT VALID,
  ADD CONSTRAINT clients_lifecycle_dates_check
    CHECK (lifecycle_ended_on IS NULL OR lifecycle_ended_on >= lifecycle_started_on) NOT VALID,
  ADD CONSTRAINT clients_lifecycle_state_shape
    CHECK (
      (lifecycle_state = 'active'
        AND lifecycle_ended_on IS NULL
        AND lifecycle_end_reason IS NULL)
      OR
      (lifecycle_state = 'churned'
        AND lifecycle_ended_on IS NOT NULL
        AND lifecycle_end_reason IS NOT NULL)
    ) NOT VALID,
  ADD CONSTRAINT clients_lifecycle_reason_check
    CHECK (
      lifecycle_end_reason IS NULL
      OR (btrim(lifecycle_end_reason) <> ''
          AND char_length(lifecycle_end_reason) <= 400)
    ) NOT VALID;

ALTER TABLE clients
  VALIDATE CONSTRAINT clients_lifecycle_state_check,
  VALIDATE CONSTRAINT clients_lifecycle_dates_check,
  VALIDATE CONSTRAINT clients_lifecycle_state_shape,
  VALIDATE CONSTRAINT clients_lifecycle_reason_check;

CREATE TABLE client_lifecycle_events (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  client_id uuid NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
  state text NOT NULL CHECK (state IN ('active', 'churned')),
  effective_on date NOT NULL,
  reason text CHECK (
    reason IS NULL
    OR (btrim(reason) <> '' AND char_length(reason) <= 400)
  ),
  -- NULL only for the migration's opening event: the old schema had no
  -- actor for a client that existed before lifecycle tracking. No FK: the
  -- actor id is retained as history even if the user is later removed, and
  -- an append-only row never needs an UPDATE from a cascade.
  actor_user_id uuid,
  origin text NOT NULL DEFAULT 'live' CHECK (origin IN ('live', 'backfill')),
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT client_lifecycle_events_churn_reason
    CHECK (state <> 'churned' OR reason IS NOT NULL)
);

CREATE INDEX idx_client_lifecycle_events_client
  ON client_lifecycle_events (org_id, client_id, effective_on, created_at, id);

ALTER TABLE client_lifecycle_events ENABLE ROW LEVEL SECURITY;
CREATE POLICY client_lifecycle_events_org ON client_lifecycle_events
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

-- Append-only: events are facts. Deletion is allowed only when the tenant
-- erasure or a client-row cascade has already removed the parent, matching the
-- repo's other append-only ledgers.
CREATE OR REPLACE FUNCTION client_lifecycle_events_append_only() RETURNS trigger AS $$
BEGIN
  IF TG_OP = 'DELETE'
     AND (
       NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id)
       OR NOT EXISTS (SELECT 1 FROM clients c WHERE c.id = OLD.client_id)
     ) THEN
    RETURN OLD;
  END IF;
  RAISE EXCEPTION 'client_lifecycle_events is append-only: % rejected', TG_OP;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER client_lifecycle_events_no_update
  BEFORE UPDATE ON client_lifecycle_events
  FOR EACH ROW EXECUTE FUNCTION client_lifecycle_events_append_only();
CREATE TRIGGER client_lifecycle_events_no_delete
  BEFORE DELETE ON client_lifecycle_events
  FOR EACH ROW EXECUTE FUNCTION client_lifecycle_events_append_only();

-- Keep the current-state fields on clients derived from the latest event in
-- the same transaction. A live event also bumps updated_at; a backfilled one
-- leaves the client's original update timestamp untouched.
CREATE OR REPLACE FUNCTION client_lifecycle_events_apply() RETURNS trigger AS $$
BEGIN
  UPDATE clients
     SET lifecycle_state = NEW.state,
         lifecycle_ended_on = CASE WHEN NEW.state = 'churned' THEN NEW.effective_on ELSE NULL END,
         lifecycle_end_reason = CASE WHEN NEW.state = 'churned' THEN NEW.reason ELSE NULL END,
         updated_at = CASE WHEN NEW.origin = 'live' THEN now() ELSE updated_at END
   WHERE org_id = NEW.org_id AND id = NEW.client_id;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER client_lifecycle_events_apply
  AFTER INSERT ON client_lifecycle_events
  FOR EACH ROW EXECUTE FUNCTION client_lifecycle_events_apply();

-- Opening history for every pre-existing client. No ended date exists to
-- invent, so all are active from their UTC creation date.
INSERT INTO client_lifecycle_events
  (id, org_id, client_id, state, effective_on, reason, actor_user_id, origin)
SELECT gen_random_uuid(), c.org_id, c.id, 'active', c.lifecycle_started_on,
       NULL, NULL, 'backfill'
FROM clients c
WHERE NOT EXISTS (
  SELECT 1 FROM client_lifecycle_events e
  WHERE e.org_id = c.org_id AND e.client_id = c.id
);

-- Read models for #423: current lifecycle rows and the append-only event log.
-- Both inherit RLS through security_invoker over the org-scoped tables.
CREATE VIEW ops.v1_client_lifecycle WITH (security_invoker = true) AS
SELECT c.id AS client_id,
       c.org_id,
       c.name AS client_name,
       c.lifecycle_state AS state,
       c.lifecycle_started_on AS started_on,
       c.lifecycle_ended_on AS ended_on,
       c.lifecycle_end_reason AS end_reason,
       c.created_at,
       c.updated_at
FROM clients c;

CREATE VIEW ops.v1_client_lifecycle_events WITH (security_invoker = true) AS
SELECT e.id,
       e.org_id,
       e.client_id,
       e.state,
       e.effective_on,
       e.reason,
       e.actor_user_id,
       e.origin,
       e.created_at
FROM client_lifecycle_events e;

GRANT SELECT ON ops.v1_client_lifecycle, ops.v1_client_lifecycle_events TO marula_app;

-- Platform event types: a webhook subscription naming these needs no org grant.
INSERT INTO event_types (event_type, source, label, description) VALUES
  ('client.churned', 'platform', 'Client churned',
   'A client lifecycle was explicitly marked churned with an effective date'),
  ('client.reactivated', 'platform', 'Client reactivated',
   'A churned client was explicitly reactivated with an effective date')
ON CONFLICT (event_type) DO NOTHING;
