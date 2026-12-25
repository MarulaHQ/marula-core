-- Physical credit-line dispositions (issue #508). A physical credit line now
-- has a recorded consequence: sale-stock restock, rental-pool commission,
-- refurbishment hold, used-for-parts state, or an e-waste custody intake.
-- The credit line, its consequence, the stock or class movement, the e-waste
-- intake and the invoice correction cite each other, and the unique source
-- index makes a second physical credit for the same charge impossible.
--
-- Additive and compatibility-phase: existing credit-note lines stay valid,
-- the disposition vocabulary only widens with `parts`, stock movements gain a
-- nullable `credit_line_id`, and e-waste intakes gain a nullable
-- `credit_note_line_id`. Tenant-erasure cascades reach the new org-scoped
-- table through its `org_id` foreign key and RLS policy.
--
-- Lock cost: each DDL statement takes a brief ACCESS EXCLUSIVE metadata lock
-- on its table. No statement scans a large existing table: the widened CHECKs
-- are added NOT VALID and validated by migration 0276, and the new table's
-- only indexes are on rows written after this migration.

-- --- vocabulary --------------------------------------------------------------

ALTER TABLE credit_note_lines DROP CONSTRAINT credit_note_lines_disposition;
ALTER TABLE credit_note_lines
  ADD CONSTRAINT credit_note_lines_disposition
  CHECK (disposition IS NULL
         OR disposition IN ('sale_stock', 'pool', 'refurbishment', 'parts', 'ewaste'))
  NOT VALID;

ALTER TABLE stock_movements DROP CONSTRAINT stock_movements_kind_check;
ALTER TABLE stock_movements
  ADD CONSTRAINT stock_movements_kind_check
  CHECK (kind = ANY (ARRAY['receive', 'consume', 'adjust', 'transfer', 'ship_out',
                           'checkout', 'checkin', 'loan', 'loan_return',
                           'consume_reverse', 'credit_restock']))
  NOT VALID;

-- --- citations ---------------------------------------------------------------

ALTER TABLE stock_movements ADD COLUMN credit_line_id uuid;
ALTER TABLE ewaste_intakes ADD COLUMN credit_note_line_id uuid;

-- --- credit-line disposition consequence ------------------------------------

CREATE TABLE credit_line_dispositions (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  credit_note_id uuid NOT NULL REFERENCES credit_notes(id) ON DELETE CASCADE,
  credit_note_line_id uuid NOT NULL REFERENCES credit_note_lines(id) ON DELETE CASCADE,
  source_kind text NOT NULL,
  source_id uuid NOT NULL,
  -- The stock consumption whose cost line this disposition corrected,
  -- carried as its own identity so reversal protection survives a deleted
  -- cost line clearing stock_movements.ticket_cost_line_id.
  consumed_movement_id uuid NOT NULL,
  disposition text NOT NULL
    CHECK (disposition IN ('sale_stock', 'pool', 'refurbishment', 'parts', 'ewaste')),
  location_id uuid,
  condition_grade text
    CHECK (condition_grade IS NULL OR condition_grade IN ('good', 'fair', 'damaged')),
  data_wipe_ref text
    CHECK (data_wipe_ref IS NULL OR (btrim(data_wipe_ref) <> '' AND char_length(data_wipe_ref) <= 200)),
  unit_state text
    CHECK (unit_state IS NULL OR unit_state IN (
      'restocked', 'in_pool', 'in_repair', 'used_for_parts', 'ewaste_custody', 'lot')),
  stock_item_id uuid,
  serial_id uuid,
  device_asset_id uuid,
  stock_movement_id uuid,
  class_movement_id uuid,
  ewaste_intake_id uuid,
  ewaste_line_id uuid,
  weight_ng numeric(38,0),
  created_by uuid,
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT credit_line_dispositions_unit_state
    CHECK (unit_state IS NOT NULL),
  CONSTRAINT credit_line_dispositions_shape CHECK (
    (disposition = 'sale_stock'
      AND location_id IS NOT NULL
      AND stock_movement_id IS NOT NULL
      AND unit_state = 'restocked')
    OR (disposition = 'pool'
      AND serial_id IS NOT NULL
      AND class_movement_id IS NOT NULL
      AND unit_state = 'in_pool')
    OR (disposition = 'refurbishment'
      AND serial_id IS NOT NULL
      AND class_movement_id IS NOT NULL
      AND unit_state = 'in_repair')
    OR (disposition = 'parts'
      AND serial_id IS NOT NULL
      AND class_movement_id IS NOT NULL
      AND unit_state = 'used_for_parts')
    OR (disposition = 'ewaste'
      AND ewaste_intake_id IS NOT NULL
      AND ewaste_line_id IS NOT NULL
      AND unit_state IN ('ewaste_custody', 'lot'))
  )
);

-- One physical consequence per corrected charge. Two credit notes cannot
-- dispose of the same use twice; the route also checks this before writing,
-- and this index is the race backstop.
CREATE UNIQUE INDEX uq_credit_line_dispositions_source
  ON credit_line_dispositions (org_id, source_kind, source_id);
CREATE UNIQUE INDEX uq_credit_line_dispositions_note_line
  ON credit_line_dispositions (credit_note_line_id);
CREATE INDEX idx_credit_line_dispositions_credit_note
  ON credit_line_dispositions (org_id, credit_note_id);
CREATE INDEX idx_credit_line_dispositions_consumed_movement
  ON credit_line_dispositions (org_id, consumed_movement_id);

ALTER TABLE credit_line_dispositions ENABLE ROW LEVEL SECURITY;
CREATE POLICY credit_line_dispositions_org ON credit_line_dispositions
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

CREATE FUNCTION credit_line_dispositions_append_only() RETURNS trigger AS $$
BEGIN
  IF TG_OP = 'DELETE'
     AND NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id) THEN
    RETURN OLD;
  END IF;
  RAISE EXCEPTION 'credit line dispositions are append-only: % rejected', TG_OP;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER credit_line_dispositions_no_update
  BEFORE UPDATE ON credit_line_dispositions
  FOR EACH ROW EXECUTE FUNCTION credit_line_dispositions_append_only();
CREATE TRIGGER credit_line_dispositions_no_delete
  BEFORE DELETE ON credit_line_dispositions
  FOR EACH ROW EXECUTE FUNCTION credit_line_dispositions_append_only();

-- These database guards hold even when an older API writer is still serving
-- the upgraded database: a credited use cannot be voided, made billable again
-- or reversed by a path that predates the disposition checks.

CREATE FUNCTION credit_notes_physical_void_guard() RETURNS trigger AS $$
BEGIN
  IF NEW.status = 'void'
     AND EXISTS (
       SELECT 1 FROM credit_line_dispositions d
        WHERE d.org_id = NEW.org_id AND d.credit_note_id = NEW.id
     )
  THEN
    RAISE EXCEPTION
      'credit note % committed a physical disposition and cannot be voided',
      NEW.id;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER credit_notes_physical_void_guard
  BEFORE UPDATE OF status ON credit_notes
  FOR EACH ROW EXECUTE FUNCTION credit_notes_physical_void_guard();

CREATE FUNCTION ticket_cost_lines_credit_billable_guard() RETURNS trigger AS $$
BEGIN
  IF NEW.billable
     AND EXISTS (
       SELECT 1 FROM credit_line_dispositions d
        WHERE d.org_id = NEW.org_id
          AND d.source_kind = 'ticket_cost_line'
          AND d.source_id = NEW.id
     )
  THEN
    RAISE EXCEPTION
      'ticket cost line % has a physical credit disposition and cannot be billable',
      NEW.id;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER ticket_cost_lines_credit_billable_guard
  BEFORE UPDATE OF billable ON ticket_cost_lines
  FOR EACH ROW EXECUTE FUNCTION ticket_cost_lines_credit_billable_guard();

CREATE FUNCTION stock_movements_credit_reversal_guard() RETURNS trigger AS $$
BEGIN
  IF NEW.kind = 'consume_reverse'
     AND NEW.reverses_movement_id IS NOT NULL
     AND EXISTS (
       SELECT 1 FROM credit_line_dispositions d
        WHERE d.org_id = NEW.org_id
          AND d.consumed_movement_id = NEW.reverses_movement_id
     )
  THEN
    RAISE EXCEPTION
      'stock movement % has a physical credit disposition and cannot be reversed',
      NEW.reverses_movement_id;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER stock_movements_credit_reversal_guard
  BEFORE INSERT ON stock_movements
  FOR EACH ROW EXECUTE FUNCTION stock_movements_credit_reversal_guard();

-- --- e-waste intake may carry an owned unit back through a credit -----------

-- An ordinary e-waste intake still takes client goods only. A credit-note
-- disposition is the one authored path that returns an organisation-owned
-- unit (a credited sale) into e-waste custody, so that intake names the
-- credit line and the retirement guard admits the owned class only then.
-- The intake is bound to the one unit the credited stock use returned: every
-- line is checked against that unit, and a credit-backed intake carries only
-- its credited line, so adding another eligible owned serial to the intake
-- stays refused. The class movement cites the credit line instead of the
-- intake, keeping the credit line, custody record and movement in one chain.
CREATE OR REPLACE FUNCTION ewaste_intake_line_retire_unit() RETURNS trigger AS $$
DECLARE
  intake_client uuid;
  intake_ref text;
  credit_line uuid;
  credited_movement uuid;
  credited_serial uuid;
  current_class text;
  unit_serial uuid;
  unit_asset uuid;
  unit_asset_client uuid;
  asset_serial uuid;
  source_kind_out text;
  source_id_out uuid;
  reason_out text;
BEGIN
  SELECT client_id, coalesce(reference, id::text), credit_note_line_id
    INTO intake_client, intake_ref, credit_line
    FROM ewaste_intakes
   WHERE id = NEW.intake_id AND org_id = NEW.org_id;

  IF credit_line IS NOT NULL THEN
    SELECT sm.id, sm.serial_id
      INTO credited_movement, credited_serial
      FROM credit_note_lines cnl
      JOIN ticket_cost_lines c
        ON c.org_id = cnl.org_id
       AND cnl.source_kind = 'ticket_cost_line'
       AND c.id = cnl.source_id
      JOIN stock_movements sm
        ON sm.org_id = c.org_id
       AND ((c.source_kind = 'stock_movement' AND sm.id = c.source_id)
         OR sm.ticket_cost_line_id = c.id)
     WHERE cnl.org_id = NEW.org_id AND cnl.id = credit_line
     ORDER BY sm.created_at, sm.id
     LIMIT 1;
    IF NOT FOUND THEN
      RAISE EXCEPTION
        'ewaste: credit line % has no credited stock use', credit_line;
    END IF;
    IF credited_serial IS NOT NULL THEN
      IF NEW.serial_id IS DISTINCT FROM credited_serial THEN
        RAISE EXCEPTION
          'ewaste: credit line % can only place credited unit % into custody, not line %',
          credit_line, credited_serial, NEW.id;
      END IF;
    ELSIF NEW.serial_id IS NOT NULL OR NEW.device_asset_id IS NOT NULL THEN
      RAISE EXCEPTION
        'ewaste: credit line % returned a consumable lot; line % cannot name another unit',
        credit_line, NEW.id;
    END IF;
    IF EXISTS (
      SELECT 1 FROM ewaste_intake_lines l
       WHERE l.org_id = NEW.org_id
         AND l.intake_id = NEW.intake_id
         AND l.id <> NEW.id
    ) THEN
      RAISE EXCEPTION
        'ewaste: credit line % intake already records its credited unit (line %)',
        credit_line, NEW.id;
    END IF;
  END IF;

  IF NEW.serial_id IS NOT NULL AND NEW.device_asset_id IS NOT NULL THEN
    SELECT serial_id INTO asset_serial
      FROM device_assets
     WHERE id = NEW.device_asset_id AND org_id = NEW.org_id;
    IF asset_serial IS DISTINCT FROM NEW.serial_id THEN
      RAISE EXCEPTION
        'ewaste: line % names serial % and asset % that are not one unit',
        NEW.id, NEW.serial_id, NEW.device_asset_id;
    END IF;
  END IF;

  IF NEW.serial_id IS NOT NULL THEN
    SELECT custody_class, device_asset_id, client_id
      INTO current_class, unit_asset, unit_asset_client
      FROM stock_serials
     WHERE id = NEW.serial_id AND org_id = NEW.org_id;
    unit_serial := NEW.serial_id;
    IF unit_asset_client IS NOT NULL AND unit_asset_client <> intake_client THEN
      RAISE EXCEPTION
        'ewaste: serial % belongs to another client', NEW.serial_id;
    END IF;
  ELSIF NEW.device_asset_id IS NOT NULL THEN
    SELECT custody_class, serial_id INTO current_class, unit_serial
      FROM device_assets
     WHERE id = NEW.device_asset_id AND org_id = NEW.org_id;
    IF NOT FOUND THEN
      RAISE EXCEPTION 'ewaste: asset % not found in org %',
        NEW.device_asset_id, NEW.org_id;
    END IF;
    unit_asset := NEW.device_asset_id;
  ELSE
    RETURN NEW;
  END IF;

  IF current_class IS NULL THEN
    RAISE EXCEPTION 'ewaste: unit on line % not found in org %', NEW.id, NEW.org_id;
  END IF;
  IF current_class IN ('sale_stock', 'internal_fleet', 'rental_in', 'rental_out', 'tools')
     AND credit_line IS NULL
  THEN
    RAISE EXCEPTION
      'ewaste: unit on line % is % (organisation goods); e-waste custody takes client goods only',
      NEW.id, current_class;
  END IF;
  IF current_class IN ('sold', 'recycled', 'destroyed', 'returned') THEN
    RAISE EXCEPTION 'ewaste: unit on line % is already disposed (%)',
      NEW.id, current_class;
  END IF;

  IF current_class = 'ewaste_custody' THEN
    RETURN NEW;
  END IF;

  IF credit_line IS NOT NULL THEN
    source_kind_out := 'credit_line';
    source_id_out := credit_line;
    reason_out := left('credit note ' || intake_ref || ' → e-waste custody', 500);
  ELSE
    source_kind_out := 'ewaste_intake';
    source_id_out := NEW.intake_id;
    reason_out := 'e-waste intake ' || intake_ref || ' entered custody';
  END IF;

  INSERT INTO inventory_class_movements (
    id, org_id, unit_kind, serial_id, device_asset_id, from_class, to_class,
    reason, source_kind, source_id, created_by
  ) VALUES (
    gen_random_uuid(), NEW.org_id,
    CASE WHEN unit_serial IS NOT NULL THEN 'serial' ELSE 'asset' END,
    unit_serial, CASE WHEN unit_serial IS NULL THEN unit_asset ELSE NULL END,
    current_class, 'ewaste_custody', reason_out,
    source_kind_out, source_id_out, NEW.created_by
  );

  RETURN NEW;
END;
$$ LANGUAGE plpgsql;
