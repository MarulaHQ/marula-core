-- Recorded stock-use reversal explanations (issue #507).
--
-- The operator's reason lives here, separate from the append-only
-- `stock_movements.note` column. The movement note keeps only the generated
-- reference (`reversal of movement <id>`), which older API instances can
-- return without exposing a reason across a ticket or project visibility
-- boundary. Current readers join this table only after checking the parent
-- visibility, and the route's audit row keeps the same reason copy.
--
-- Tenant-erasure cascades reach the table through its `org_id` foreign key
-- and RLS policy. No existing table is rewritten.

CREATE TABLE stock_reversal_reasons (
  movement_id uuid PRIMARY KEY REFERENCES stock_movements(id) ON DELETE CASCADE,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  reason text NOT NULL
    CHECK (btrim(reason) <> '' AND char_length(reason) <= 400),
  created_by uuid,
  created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX idx_stock_reversal_reasons_org
  ON stock_reversal_reasons (org_id, created_at DESC);

ALTER TABLE stock_reversal_reasons ENABLE ROW LEVEL SECURITY;
CREATE POLICY stock_reversal_reasons_org ON stock_reversal_reasons
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);
