-- Unit-aware mass (issue #159): canonical integer nanograms and exact mass
-- units, plus the wider exact allocation basis.
--
-- Breaking migration. Every value that fits the canonical nanogram range is
-- converted losslessly: a pre-existing whole gram becomes
-- `grams * 1_000_000_000` nanograms exactly, and a pre-existing allocation
-- basis under the weight method is multiplied by `1_000_000_000` while the
-- allocated money columns stay untouched. A pre-existing weight whose gram
-- value is too large to fit the signed 64-bit nanogram range fails this
-- migration with an out-of-range error rather than being truncated or wrapped.
--
-- What moves:
--
--   * `stock_items`, `purchase_order_lines` and `purchase_receipt_lines` gain
--     `weight_ng bigint CHECK (weight_ng IS NULL OR weight_ng > 0)`. Existing
--     whole-gram values are backfilled exactly and the old `weight_g` columns
--     are dropped from all three.
--   * `purchase_orders.weight_unit` is a nullable unit override (NULL follows
--     the org setting), constrained to the closed unit vocabulary.
--   * `purchase_receipt_lines.weight_unit` is a NOT NULL snapshot of the
--     effective order unit at receipt time, defaulting to `g`. Receipt lines
--     with no weight snapshot are backfilled from the purchase-order line
--     weight, then the stock item weight, in the same statement that adds the
--     snapshot unit. Code stops reading the live item weight for allocation.
--     `purchase_receipt_lines.stock_unit` snapshots the stock item's count
--     unit at receipt time (NULL when the line names no stock item), so later
--     item unit edits cannot relabel historical quantities.
--   * E-waste intake lines and dispositions move from whole grams to
--     `weight_ng` exactly, and the guard functions that compare weights are
--     replaced to read the nanogram columns. Their triggers stay installed.
--   * `acquisition_cost_allocations.basis_value` becomes `numeric(38,0)` so
--     the weight basis (`qty_milli * weight_ng`) never overflows a bigint, and
--     `basis_unit` names the basis vocabulary (`order_currency_minor`,
--     `quantity_milli` or `weight_ng`). Existing weight-method rows, including
--     reversal copies, are scaled by `1_000_000_000`; the append-only update
--     guard is disabled only inside this transaction and re-enabled before
--     commit. Allocated money is unchanged.
--
-- Stored idempotency replay payloads written before this migration are kept
-- verbatim and are not rewritten into the new response shapes. The committed
-- write is untouched; a same-key retry from a pre-upgrade client may not
-- decode into the new view. Read the committed resource rather than
-- resubmitting the mutation with a fresh key, which could apply it twice.
--
-- No new user-data table is added. Indexes are unchanged.
--

-- --- stock items -------------------------------------------------------------

ALTER TABLE stock_items
  ADD COLUMN weight_ng bigint CHECK (weight_ng IS NULL OR weight_ng > 0);

UPDATE stock_items
   SET weight_ng = (weight_g::numeric * 1000000000)::bigint
 WHERE weight_g IS NOT NULL;

ALTER TABLE stock_items DROP COLUMN weight_g;

-- --- purchase orders ---------------------------------------------------------

ALTER TABLE purchase_orders
  ADD COLUMN weight_unit text
    CHECK (weight_unit IS NULL OR weight_unit IN ('g', 'kg', 'lb'));

-- --- purchase order lines ----------------------------------------------------

ALTER TABLE purchase_order_lines
  ADD COLUMN weight_ng bigint CHECK (weight_ng IS NULL OR weight_ng > 0);

UPDATE purchase_order_lines
   SET weight_ng = (weight_g::numeric * 1000000000)::bigint
 WHERE weight_g IS NOT NULL;

ALTER TABLE purchase_order_lines DROP COLUMN weight_g;

-- --- purchase receipt lines --------------------------------------------------

ALTER TABLE purchase_receipt_lines
  ADD COLUMN weight_ng bigint CHECK (weight_ng IS NULL OR weight_ng > 0),
  ADD COLUMN weight_unit text NOT NULL DEFAULT 'g'
    CHECK (weight_unit IN ('g', 'kg', 'lb')),
  ADD COLUMN stock_unit text;

UPDATE purchase_receipt_lines
   SET weight_ng = (weight_g::numeric * 1000000000)::bigint
 WHERE weight_g IS NOT NULL;

-- Existing receipt lines with no snapshot inherit the order line's weight,
-- then the stock item's, at upgrade time. The snapshot unit is the historical
-- whole-gram unit, so the value stays the same mass in both readings.
UPDATE purchase_receipt_lines rl
   SET weight_ng = COALESCE(pol.weight_ng, si.weight_ng)
  FROM purchase_order_lines pol
  LEFT JOIN stock_items si
    ON si.org_id = pol.org_id AND si.id = pol.stock_item_id
 WHERE pol.org_id = rl.org_id
   AND pol.id = rl.po_line_id
   AND rl.weight_ng IS NULL;

-- The count unit a receipt line was received in is snapshotted beside the
-- weight so a later stock-item unit edit cannot make historical quantities
-- look like a different count unit to quantity allocation.
UPDATE purchase_receipt_lines rl
   SET stock_unit = si.unit
  FROM purchase_order_lines pol
  JOIN stock_items si
    ON si.org_id = pol.org_id AND si.id = pol.stock_item_id
 WHERE pol.org_id = rl.org_id
   AND pol.id = rl.po_line_id
   AND rl.stock_unit IS NULL;

ALTER TABLE purchase_receipt_lines DROP COLUMN weight_g;

-- --- e-waste weights ---------------------------------------------------------

-- A bigint gram value above 9,223,372,036 cannot fit the nanogram bigint.
-- Refuse the upgrade before touching rows so nothing is truncated.
DO $$
BEGIN
  IF EXISTS (
    SELECT 1 FROM ewaste_intake_lines WHERE weight_g > 9223372036
  ) OR EXISTS (
    SELECT 1 FROM ewaste_dispositions WHERE weight_g > 9223372036
  ) THEN
    RAISE EXCEPTION
      'e-waste weight exceeds the canonical nanogram range; reconcile these rows before upgrading';
  END IF;
END
$$;

ALTER TABLE ewaste_intake_lines
  ADD COLUMN weight_ng bigint;

ALTER TABLE ewaste_dispositions
  ADD COLUMN weight_ng bigint;

-- Both tables carry guards that refuse ordinary updates (the line guard
-- freezes weight once disposed or closed; the disposition table is
-- append-only). The exact backfill is the one write this migration must make,
-- so its row triggers are disabled for the backfill and re-enabled below.
ALTER TABLE ewaste_intake_lines DISABLE TRIGGER ewaste_intake_lines_guard;
ALTER TABLE ewaste_dispositions DISABLE TRIGGER ewaste_dispositions_append_only_guard;

UPDATE ewaste_intake_lines
   SET weight_ng = (weight_g::numeric * 1000000000)::bigint;

UPDATE ewaste_dispositions
   SET weight_ng = (weight_g::numeric * 1000000000)::bigint;

ALTER TABLE ewaste_intake_lines
  ALTER COLUMN weight_ng SET NOT NULL,
  ADD CONSTRAINT ewaste_intake_lines_weight_ng_check CHECK (weight_ng > 0);

ALTER TABLE ewaste_dispositions
  ALTER COLUMN weight_ng SET NOT NULL,
  ADD CONSTRAINT ewaste_dispositions_weight_ng_check CHECK (weight_ng > 0);

ALTER TABLE ewaste_intake_lines DROP COLUMN weight_g;
ALTER TABLE ewaste_dispositions DROP COLUMN weight_g;

-- --- acquisition cost allocations -------------------------------------------

ALTER TABLE acquisition_cost_allocations
  DROP CONSTRAINT acquisition_cost_allocations_basis_value_check;

ALTER TABLE acquisition_cost_allocations
  ALTER COLUMN basis_value TYPE numeric(38,0) USING basis_value::numeric(38,0),
  ADD COLUMN basis_unit text;

ALTER TABLE acquisition_cost_allocations
  ADD CONSTRAINT acquisition_cost_allocations_basis_value_check
  CHECK (basis_value >= 0);

-- The rows are facts and the append-only guard refuses UPDATE; this migration
-- is the one authorised conversion. Weight-method rows (including reversal
-- copies, which keep the layer's method) are scaled by 1e9; allocated money
-- columns are untouched.
ALTER TABLE acquisition_cost_allocations
  DISABLE TRIGGER acquisition_cost_allocations_append_only_guard;

UPDATE acquisition_cost_allocations a
   SET basis_value = CASE
         WHEN c.allocation_method = 'weight'
           THEN a.basis_value * 1000000000
         ELSE a.basis_value
       END,
       basis_unit = CASE c.allocation_method
         WHEN 'weight' THEN 'weight_ng'
         WHEN 'quantity' THEN 'quantity_milli'
         ELSE 'order_currency_minor'
       END
  FROM acquisition_costs c
 WHERE c.id = a.acquisition_cost_id
   AND c.org_id = a.org_id;

ALTER TABLE acquisition_cost_allocations
  ENABLE TRIGGER acquisition_cost_allocations_append_only_guard;

ALTER TABLE acquisition_cost_allocations
  ALTER COLUMN basis_unit SET NOT NULL,
  ADD CONSTRAINT acquisition_cost_allocations_basis_unit_check
  CHECK (basis_unit IN ('order_currency_minor', 'quantity_milli', 'weight_ng'));

-- --- e-waste guard functions -------------------------------------------------

CREATE OR REPLACE FUNCTION ewaste_intake_guard() RETURNS trigger AS $$
BEGIN
  IF TG_OP = 'DELETE' THEN
    IF NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id) THEN
      RETURN OLD;
    END IF;
    RAISE EXCEPTION 'ewaste: an intake is a receipt of custody and cannot be deleted';
  END IF;

  IF TG_OP = 'UPDATE'
     AND NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = NEW.org_id) THEN
    RETURN NEW;
  END IF;

  IF TG_OP = 'INSERT' THEN
    -- A receipt starts open. The balance and destruction checks run on the
    -- open-to-closed transition, so an insert that arrives closed would skip
    -- them entirely.
    IF NEW.status <> 'open' THEN
      RAISE EXCEPTION
        'ewaste: an intake is recorded open and closed by the close operation';
    END IF;
    IF NEW.signature_document_id IS NOT NULL AND NOT EXISTS (
      SELECT 1 FROM documents d
       WHERE d.id = NEW.signature_document_id AND d.org_id = NEW.org_id
    ) THEN
      RAISE EXCEPTION
        'ewaste: signature document % is not in org % evidence',
        NEW.signature_document_id, NEW.org_id;
    END IF;
    RETURN NEW;
  END IF;

  -- A document that was deleted leaves its id behind (it is not a foreign key);
  -- only a newly named signature is validated.
  IF NEW.signature_document_id IS NOT NULL
     AND NEW.signature_document_id IS DISTINCT FROM OLD.signature_document_id
     AND NOT EXISTS (
       SELECT 1 FROM documents d
        WHERE d.id = NEW.signature_document_id AND d.org_id = NEW.org_id
     )
  THEN
    RAISE EXCEPTION
      'ewaste: signature document % is not in org % evidence',
      NEW.signature_document_id, NEW.org_id;
  END IF;

  IF OLD.client_id <> NEW.client_id
     OR OLD.received_at <> NEW.received_at
     OR OLD.received_by_name <> NEW.received_by_name
     OR OLD.data_destruction_required <> NEW.data_destruction_required
  THEN
    RAISE EXCEPTION
      'ewaste: client, receipt time, receiver and the destruction instruction are facts';
  END IF;

  IF OLD.status = 'closed' AND NEW.status = 'open' THEN
    RAISE EXCEPTION 'ewaste: a closed intake cannot be reopened; record a new intake';
  END IF;

  IF NEW.status = 'closed' AND OLD.status = 'open' THEN
    IF NOT EXISTS (
      SELECT 1 FROM ewaste_intake_lines
       WHERE intake_id = NEW.id AND org_id = NEW.org_id
    ) THEN
      RAISE EXCEPTION 'ewaste: an intake with no lines cannot close';
    END IF;
    IF EXISTS (
      SELECT 1
        FROM ewaste_intake_lines l
        LEFT JOIN ewaste_dispositions d
          ON d.line_id = l.id AND d.org_id = l.org_id
       WHERE l.intake_id = NEW.id AND l.org_id = NEW.org_id
       GROUP BY l.id, l.weight_ng
      HAVING coalesce(sum(d.weight_ng), 0) <> l.weight_ng
    ) THEN
      RAISE EXCEPTION
        'ewaste: intake % still holds weight; every weight needs a pathway',
        NEW.id;
    END IF;
    IF EXISTS (
      SELECT 1 FROM ewaste_intake_lines
       WHERE intake_id = NEW.id AND org_id = NEW.org_id
         AND destruction_status = 'pending'
    ) THEN
      RAISE EXCEPTION
        'ewaste: intake % has data destruction pending', NEW.id;
    END IF;
    IF NEW.data_destruction_required AND EXISTS (
      SELECT 1 FROM ewaste_intake_lines
       WHERE intake_id = NEW.id AND org_id = NEW.org_id
         AND data_bearing
         AND destruction_status <> 'completed'
    ) THEN
      RAISE EXCEPTION
        'ewaste: intake % requires destruction of every data-bearing unit first',
        NEW.id;
    END IF;
    NEW.closed_at := coalesce(NEW.closed_at, now());
  END IF;

  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION ewaste_disposition_guard() RETURNS trigger AS $$
DECLARE
  v_line record;
  v_intake record;
  already_ng numeric;
BEGIN
  SELECT id, intake_id, line_kind, weight_ng, data_bearing, destruction_status,
         serial_id, device_asset_id
    INTO v_line
    FROM ewaste_intake_lines
   WHERE id = NEW.line_id AND org_id = NEW.org_id
   FOR UPDATE;

  IF NOT FOUND THEN
    RAISE EXCEPTION 'ewaste: line % not found in org %', NEW.line_id, NEW.org_id;
  END IF;
  IF v_line.intake_id <> NEW.intake_id THEN
    RAISE EXCEPTION 'ewaste: line % belongs to another intake', NEW.line_id;
  END IF;

  SELECT status, data_destruction_required INTO v_intake
    FROM ewaste_intakes
   WHERE id = NEW.intake_id AND org_id = NEW.org_id
   FOR SHARE;
  IF NOT FOUND THEN
    RAISE EXCEPTION 'ewaste: intake % not found in org %', NEW.intake_id, NEW.org_id;
  END IF;
  IF v_intake.status <> 'open' THEN
    RAISE EXCEPTION 'ewaste: intake % is closed and accepts no disposition',
      NEW.intake_id;
  END IF;

  IF v_line.destruction_status = 'pending' THEN
    RAISE EXCEPTION
      'ewaste: data destruction is pending for line %; dispose after it completes',
      NEW.line_id;
  END IF;
  IF v_line.data_bearing
     AND v_intake.data_destruction_required
     AND v_line.destruction_status <> 'completed'
  THEN
    RAISE EXCEPTION
      'ewaste: line % requires completed data destruction before disposition',
      NEW.line_id;
  END IF;

  IF NEW.document_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM documents d
     WHERE d.id = NEW.document_id AND d.org_id = NEW.org_id
  ) THEN
    RAISE EXCEPTION
      'ewaste: document % is not in org % evidence', NEW.document_id, NEW.org_id;
  END IF;

  SELECT coalesce(sum(weight_ng), 0) INTO already_ng
    FROM ewaste_dispositions
   WHERE line_id = NEW.line_id AND org_id = NEW.org_id;

  -- A line that names a physical unit (a serial, or an asset without one)
  -- leaves in one disposition at its full weight. A lot without a unit can be
  -- split across pathways.
  IF v_line.serial_id IS NOT NULL OR v_line.device_asset_id IS NOT NULL
     OR v_line.line_kind = 'serial'
  THEN
    IF already_ng > 0 THEN
      RAISE EXCEPTION
        'ewaste: the unit on line % is disposed once', NEW.line_id;
    END IF;
    IF NEW.weight_ng <> v_line.weight_ng THEN
      RAISE EXCEPTION
        'ewaste: a unit leaves at its full weight (% ng, got % ng)',
        v_line.weight_ng, NEW.weight_ng;
    END IF;
  ELSE
    -- Compare against what is left rather than adding the two weights, which
    -- can overflow before the guard can refuse an overdraw.
    IF NEW.weight_ng > v_line.weight_ng - already_ng THEN
      RAISE EXCEPTION
        'ewaste: disposition of % ng overdraws line % (% ng of % ng already disposed)',
        NEW.weight_ng, NEW.line_id, already_ng, v_line.weight_ng;
    END IF;
  END IF;

  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION ewaste_disposition_apply() RETURNS trigger AS $$
DECLARE
  v_line record;
  disposed_ng numeric;
  terminal text;
  current_class text;
  v_reason text;
BEGIN
  INSERT INTO ewaste_events (
    id, org_id, intake_id, line_id, event_kind, occurred_at, storage_class,
    partner_name, disposition_id, actor_user_id, notes
  ) VALUES (
    gen_random_uuid(), NEW.org_id, NEW.intake_id, NEW.line_id, 'disposition',
    now(), NULL, NEW.partner_name, NEW.id,
    NEW.created_by,
    'disposition: ' || NEW.pathway
  );

  SELECT id, line_kind, weight_ng, serial_id, device_asset_id
    INTO v_line
    FROM ewaste_intake_lines
   WHERE id = NEW.line_id AND org_id = NEW.org_id;

  SELECT coalesce(sum(weight_ng), 0) INTO disposed_ng
    FROM ewaste_dispositions
   WHERE line_id = NEW.line_id AND org_id = NEW.org_id;

  -- A unit leaves the live class only when its whole weight has a pathway.
  IF disposed_ng <> v_line.weight_ng THEN
    RETURN NEW;
  END IF;

  -- The model has no partner-custody class, and a unit handed to a partner is
  -- gone from the bench: it leaves live custody through the terminal `returned`
  -- disposition, whose reason names the partner and the certificate. `resold`
  -- is the sale disposition, `returned_to_client` is the client's return, and
  -- the other two map to their own terminal class.
  terminal := CASE NEW.pathway
    WHEN 'recycled' THEN 'recycled'
    WHEN 'destroyed' THEN 'destroyed'
    WHEN 'resold' THEN 'sold'
    WHEN 'returned_to_client' THEN 'returned'
    WHEN 'transferred_to_partner' THEN 'returned'
    ELSE NULL
  END;
  v_reason := CASE NEW.pathway
    WHEN 'transferred_to_partner' THEN
      left('e-waste transferred to partner '
           || coalesce(NEW.partner_name, 'unnamed')
           || coalesce(' (certificate ' || NEW.certificate_reference || ')', ''), 500)
    ELSE 'e-waste disposition ' || NEW.pathway
  END;
  IF terminal IS NULL THEN
    RETURN NEW;
  END IF;

  IF v_line.serial_id IS NOT NULL THEN
    SELECT custody_class INTO current_class
      FROM stock_serials
     WHERE id = v_line.serial_id AND org_id = NEW.org_id;
    IF current_class = 'ewaste_custody' THEN
      INSERT INTO inventory_class_movements (
        id, org_id, unit_kind, serial_id, from_class, to_class, reason,
        source_kind, source_id, created_by
      ) VALUES (
        gen_random_uuid(), NEW.org_id, 'serial', v_line.serial_id,
        current_class, terminal, v_reason,
        'ewaste_disposition', NEW.id, NEW.created_by
      );
    END IF;
  ELSIF v_line.device_asset_id IS NOT NULL THEN
    SELECT custody_class INTO current_class
      FROM device_assets
     WHERE id = v_line.device_asset_id AND org_id = NEW.org_id;
    IF current_class = 'ewaste_custody' THEN
      INSERT INTO inventory_class_movements (
        id, org_id, unit_kind, device_asset_id, from_class, to_class, reason,
        source_kind, source_id, created_by
      ) VALUES (
        gen_random_uuid(), NEW.org_id, 'asset', v_line.device_asset_id,
        current_class, terminal, v_reason,
        'ewaste_disposition', NEW.id, NEW.created_by
      );
    END IF;
  END IF;

  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION ewaste_intake_line_guard() RETURNS trigger AS $$
DECLARE
  intake_status text;
  intake_client uuid;
  destruction_required boolean;
  check_unit boolean := false;
  unit_serial uuid;
  unit_asset uuid;
  pair_asset uuid;
  pair_asset_after uuid;
  pair_serial_after uuid;
BEGIN
  IF TG_OP = 'UPDATE' THEN
    IF NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = NEW.org_id) THEN
      RETURN NEW;
    END IF;
    IF NEW.created_by IS NULL
       AND (to_jsonb(NEW) - 'created_by') = (to_jsonb(OLD) - 'created_by') THEN
      RETURN NEW;
    END IF;
    IF NEW.destruction_completed_by IS NULL
       AND (to_jsonb(NEW) - 'destruction_completed_by')
         = (to_jsonb(OLD) - 'destruction_completed_by') THEN
      RETURN NEW;
    END IF;
    IF NEW.created_by IS NULL
       AND NEW.destruction_completed_by IS NULL
       AND (to_jsonb(NEW) - 'created_by' - 'destruction_completed_by')
         = (to_jsonb(OLD) - 'created_by' - 'destruction_completed_by') THEN
      RETURN NEW;
    END IF;
  END IF;

  SELECT status, client_id, data_destruction_required
    INTO intake_status, intake_client, destruction_required
    FROM ewaste_intakes
   WHERE id = NEW.intake_id AND org_id = NEW.org_id
   FOR SHARE;

  IF intake_status IS NULL THEN
    RAISE EXCEPTION 'ewaste: intake % not found in org %',
      NEW.intake_id, NEW.org_id;
  END IF;

  IF TG_OP = 'INSERT' THEN
    IF intake_status <> 'open' THEN
      RAISE EXCEPTION 'ewaste: intake % is closed and accepts no new line',
        NEW.intake_id;
    END IF;
    -- A data-bearing unit on an intake that requires destruction starts
    -- pending; the custodian completes it, and only then may the unit leave.
    IF NEW.data_bearing
       AND destruction_required
       AND NEW.destruction_status = 'not_required'
    THEN
      NEW.destruction_status := 'pending';
    END IF;
    IF NEW.destruction_document_id IS NOT NULL AND NOT EXISTS (
      SELECT 1 FROM documents d
       WHERE d.id = NEW.destruction_document_id AND d.org_id = NEW.org_id
    ) THEN
      RAISE EXCEPTION
        'ewaste: destruction document % is not in org % evidence',
        NEW.destruction_document_id, NEW.org_id;
    END IF;
    IF NEW.device_asset_id IS NOT NULL AND NOT EXISTS (
      SELECT 1 FROM device_assets a
       WHERE a.id = NEW.device_asset_id
         AND a.org_id = NEW.org_id
         AND a.scope = 'client'
         AND a.client_id = intake_client
    ) THEN
      RAISE EXCEPTION
        'ewaste: asset % is not a client asset of this intake''s client',
        NEW.device_asset_id;
    END IF;
    check_unit := true;
  ELSE
    -- The intake's destruction instruction is a fact of the receipt. A
    -- data-bearing line on an intake that requires destruction starts pending
    -- and may move between pending and completed, but it can never be marked
    -- not_required: that would erase the instruction the close check enforces.
    IF NEW.data_bearing
       AND destruction_required
       AND NEW.destruction_status = 'not_required'
    THEN
      RAISE EXCEPTION
        'ewaste: this intake requires data destruction; a data-bearing line cannot be marked not_required';
    END IF;
    -- Losing the flag would be the same instruction bypass by another route,
    -- so the physical fact cannot be withdrawn once the intake requires
    -- destruction.
    IF OLD.data_bearing AND NOT NEW.data_bearing AND destruction_required THEN
      RAISE EXCEPTION
        'ewaste: a data-bearing line on an intake that requires destruction cannot lose its data-bearing flag';
    END IF;
    -- A line's unit is a fact, chosen when the line is received. The
    -- retirement trigger runs on insert only, so a unit attached later would
    -- never leave the client's fleet, and its disposal would skip the
    -- terminal class movement.
    IF NEW.serial_id IS DISTINCT FROM OLD.serial_id
       OR NEW.device_asset_id IS DISTINCT FROM OLD.device_asset_id THEN
      RAISE EXCEPTION
        'ewaste: a line''s unit is a fact; serial_id and device_asset_id cannot change after insert';
    END IF;
    IF OLD.intake_id <> NEW.intake_id OR OLD.org_id <> NEW.org_id THEN
      RAISE EXCEPTION 'ewaste: a line cannot move between intakes or orgs';
    END IF;
    IF intake_status <> 'open' THEN
      RAISE EXCEPTION 'ewaste: intake % is closed and its lines are facts',
        NEW.intake_id;
    END IF;
    IF (OLD.line_kind IS DISTINCT FROM NEW.line_kind
        OR OLD.category IS DISTINCT FROM NEW.category
        OR OLD.weight_ng IS DISTINCT FROM NEW.weight_ng
        OR OLD.quantity IS DISTINCT FROM NEW.quantity
        OR OLD.data_bearing IS DISTINCT FROM NEW.data_bearing
        OR OLD.destruction_status IS DISTINCT FROM NEW.destruction_status
        OR OLD.destruction_completed_at IS DISTINCT FROM NEW.destruction_completed_at
        OR OLD.destruction_completed_by IS DISTINCT FROM NEW.destruction_completed_by
        OR OLD.destruction_document_id IS DISTINCT FROM NEW.destruction_document_id)
       AND EXISTS (
         SELECT 1 FROM ewaste_dispositions d
          WHERE d.line_id = NEW.id AND d.org_id = NEW.org_id
       )
    THEN
      RAISE EXCEPTION
        'ewaste: line % already has a disposition; its identity, weight and destruction evidence are facts',
        NEW.id;
    END IF;
    -- A document that was deleted leaves its id behind (it is not a foreign
    -- key); only a newly named document is validated.
    IF NEW.destruction_document_id IS NOT NULL
       AND NEW.destruction_document_id IS DISTINCT FROM OLD.destruction_document_id
       AND NOT EXISTS (
         SELECT 1 FROM documents d
          WHERE d.id = NEW.destruction_document_id AND d.org_id = NEW.org_id
       )
    THEN
      RAISE EXCEPTION
        'ewaste: destruction document % is not in org % evidence',
        NEW.destruction_document_id, NEW.org_id;
    END IF;
    -- An asset that was deleted leaves its id behind; only a newly named asset
    -- is validated against the intake's client.
    IF NEW.device_asset_id IS NOT NULL
       AND NEW.device_asset_id IS DISTINCT FROM OLD.device_asset_id
       AND NOT EXISTS (
         SELECT 1 FROM device_assets a
          WHERE a.id = NEW.device_asset_id
            AND a.org_id = NEW.org_id
            AND a.scope = 'client'
            AND a.client_id = intake_client
       )
    THEN
      RAISE EXCEPTION
        'ewaste: asset % is not a client asset of this intake''s client',
        NEW.device_asset_id;
    END IF;
  END IF;

  -- One physical unit, one unresolved custody line. The canonical identity is
  -- the pair the migration knows: a serial names its asset, an asset names its
  -- serial, so an asset-only line cannot slip past a serial reservation or the
  -- reverse. The unit rows are locked in the order migration 0232's movement
  -- trigger uses (asset, then serial), so two intakes receiving the same unit
  -- serialize instead of both reading "no reservation". A line whose weight is
  -- fully disposed (or whose intake is therefore closed) no longer reserves
  -- the unit. Whether it can come back is the class guard's call, and a
  -- terminal class refuses. Anonymous lots carry no unit ids and stay
  -- independent.
  IF check_unit THEN
    unit_serial := NEW.serial_id;
    unit_asset := NEW.device_asset_id;
    IF unit_serial IS NOT NULL THEN
      SELECT s.device_asset_id INTO pair_asset
        FROM stock_serials s
       WHERE s.id = unit_serial AND s.org_id = NEW.org_id;
      unit_asset := coalesce(unit_asset, pair_asset);
    ELSIF unit_asset IS NOT NULL THEN
      SELECT a.serial_id INTO unit_serial
        FROM device_assets a
       WHERE a.id = unit_asset AND a.org_id = NEW.org_id;
    END IF;

    IF unit_asset IS NOT NULL THEN
      PERFORM 1 FROM device_assets
       WHERE id = unit_asset AND org_id = NEW.org_id
       FOR UPDATE;
    END IF;
    IF unit_serial IS NOT NULL THEN
      PERFORM 1 FROM stock_serials
       WHERE id = unit_serial AND org_id = NEW.org_id
       FOR UPDATE;
    END IF;

    -- The pair was read before the locks. A concurrent pairing can attach the
    -- counterpart in that window, and the reservation below would then test
    -- the wrong identity. Re-read the pair under the locks and refuse a change
    -- so the writer retries against the pair that is current.
    IF unit_serial IS NOT NULL THEN
      SELECT s.device_asset_id INTO pair_asset_after
        FROM stock_serials s
       WHERE s.id = unit_serial AND s.org_id = NEW.org_id;
      IF pair_asset_after IS DISTINCT FROM unit_asset THEN
        RAISE EXCEPTION
          'ewaste: unit % paired or unpaired while the line was recorded; retry',
          unit_serial;
      END IF;
    END IF;
    IF unit_asset IS NOT NULL THEN
      SELECT a.serial_id INTO pair_serial_after
        FROM device_assets a
       WHERE a.id = unit_asset AND a.org_id = NEW.org_id;
      IF pair_serial_after IS DISTINCT FROM unit_serial THEN
        RAISE EXCEPTION
          'ewaste: unit % paired or unpaired while the line was recorded; retry',
          unit_asset;
      END IF;
    END IF;

    IF EXISTS (
      SELECT 1
        FROM ewaste_intake_lines l
       WHERE l.org_id = NEW.org_id
         AND l.id <> NEW.id
         AND ((unit_serial IS NOT NULL AND l.serial_id = unit_serial)
              OR (unit_asset IS NOT NULL AND l.device_asset_id = unit_asset))
         AND coalesce((
               SELECT sum(d.weight_ng)
                 FROM ewaste_dispositions d
                WHERE d.line_id = l.id AND d.org_id = l.org_id), 0) < l.weight_ng
    ) THEN
      RAISE EXCEPTION
        'ewaste: unit (serial %, asset %) already has an unresolved custody line',
        unit_serial, unit_asset;
    END IF;
  END IF;

  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- Re-enable the e-waste row triggers now that the new columns exist and the
-- functions below read them.
ALTER TABLE ewaste_intake_lines ENABLE TRIGGER ewaste_intake_lines_guard;
ALTER TABLE ewaste_dispositions ENABLE TRIGGER ewaste_dispositions_append_only_guard;
