-- Unit-aware mass (issue #159): canonical integer nanograms and exact mass
-- units, plus the wider exact allocation basis.
--
-- Compatibility-phase migration. The old whole-gram columns and the old
-- allocation basis column remain in place, and compatibility triggers keep
-- them in step with the new columns so a previous binary can still read and
-- write the schema during a rolling downgrade. The destructive half (dropping
-- the gram columns and the legacy basis column) belongs in a later major
-- release, after the deprecation window. No existing column is dropped or
-- retyped here.
--
-- What is added:
--
--   * `stock_items`, `purchase_order_lines` and `purchase_receipt_lines` gain
--     `weight_ng bigint CHECK (weight_ng IS NULL OR weight_ng > 0)`. Existing
--     whole-gram values are backfilled exactly; the legacy `weight_g` columns
--     stay and are synchronized by trigger for the compatibility phase.
--   * `purchase_orders.weight_unit` is a nullable unit override (NULL follows
--     the org setting), constrained to the closed unit vocabulary.
--   * `purchase_receipt_lines.weight_unit` is a NOT NULL snapshot of the
--     effective order unit at receipt time, defaulting to `g`. Receipt lines
--     with no weight snapshot are backfilled from the purchase-order line
--     weight, then the stock item weight. `purchase_receipt_lines.stock_unit`
--     snapshots the stock item's count unit at receipt time, so later item
--     unit edits cannot relabel historical quantities.
--   * E-waste intake lines and dispositions gain `weight_ng numeric(38,0)` so
--     every pre-existing bigint-gram value converts without an out-of-range
--     refusal. The legacy `weight_g` columns stay, synchronized by trigger.
--     The guard functions that compare weights are replaced to read the
--     nanogram columns; their triggers stay installed.
--   * `acquisition_cost_allocations` gains `basis_value_exact numeric(38,0)`
--     and `basis_unit` (`order_currency_minor`, `quantity_milli` or
--     `weight_ng_milli`). The legacy `basis_value bigint` column stays at the
--     old scale (`qty_milli * weight_g`) for rollback reads and rollback
--     inserts; a compatibility trigger keeps the two scales in step. The new
--     APIs read and write the exact column. Existing weight-method rows and
--     reversal copies are scaled by `1_000_000_000` in the exact column;
--     allocated money columns are untouched. The append-only update guard is
--     disabled only inside this transaction and re-enabled before commit.
--
-- Lock cost. The only table rewrite in this file is the backfill of
-- `acquisition_cost_allocations.basis_value_exact` (one row per allocated
-- receipt line; at MSP ledger sizes this is thousands to low millions of
-- rows). The migration holds ACCESS EXCLUSIVE on that table while the
-- `ALTER TABLE` statements and backfill run, so operators should schedule the
-- upgrade in a maintenance window sized to the allocation row count. The
-- three small ALTERs on stock_items, purchase_order_lines and
-- purchase_receipt_lines take the same lock briefly; the e-waste column adds
-- and trigger replacements take it on intake-sized tables. New indexes are
-- none in this file.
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

-- --- e-waste weights ---------------------------------------------------------

ALTER TABLE ewaste_intake_lines
  ADD COLUMN weight_ng numeric(38,0);

ALTER TABLE ewaste_dispositions
  ADD COLUMN weight_ng numeric(38,0);

-- Both tables carry guards that refuse ordinary updates (the line guard
-- freezes weight once disposed or closed; the disposition table is
-- append-only). The exact backfill is the one write this migration must make,
-- so its row triggers are disabled for the backfill and re-enabled below.
ALTER TABLE ewaste_intake_lines DISABLE TRIGGER ewaste_intake_lines_guard;
ALTER TABLE ewaste_dispositions DISABLE TRIGGER ewaste_dispositions_append_only_guard;

UPDATE ewaste_intake_lines
   SET weight_ng = weight_g::numeric * 1000000000;

UPDATE ewaste_dispositions
   SET weight_ng = weight_g::numeric * 1000000000;

ALTER TABLE ewaste_intake_lines
  ALTER COLUMN weight_ng SET NOT NULL,
  ADD CONSTRAINT ewaste_intake_lines_weight_ng_check CHECK (weight_ng > 0);

ALTER TABLE ewaste_dispositions
  ALTER COLUMN weight_ng SET NOT NULL,
  ADD CONSTRAINT ewaste_dispositions_weight_ng_check CHECK (weight_ng > 0);

-- --- acquisition cost allocations -------------------------------------------

ALTER TABLE acquisition_cost_allocations
  ADD COLUMN basis_value_exact numeric(38,0),
  ADD COLUMN basis_unit text;

-- The rows are facts and the append-only guard refuses UPDATE; this migration
-- is the one authorised conversion. Weight-method rows (including reversal
-- copies, which keep the layer's method) are scaled by 1e9 in the exact
-- column; the legacy basis_value column keeps its old scale for a rollback
-- binary, and allocated money columns are untouched.
ALTER TABLE acquisition_cost_allocations
  DISABLE TRIGGER acquisition_cost_allocations_append_only_guard;

UPDATE acquisition_cost_allocations a
   SET basis_value_exact = CASE
         WHEN c.allocation_method = 'weight'
           THEN a.basis_value::numeric * 1000000000
         ELSE a.basis_value::numeric
       END,
       basis_unit = CASE c.allocation_method
         WHEN 'weight' THEN 'weight_ng_milli'
         WHEN 'quantity' THEN 'quantity_milli'
         ELSE 'order_currency_minor'
       END
  FROM acquisition_costs c
 WHERE c.id = a.acquisition_cost_id
   AND c.org_id = a.org_id;

ALTER TABLE acquisition_cost_allocations
  ENABLE TRIGGER acquisition_cost_allocations_append_only_guard;

ALTER TABLE acquisition_cost_allocations
  ALTER COLUMN basis_value_exact SET NOT NULL,
  ALTER COLUMN basis_unit SET NOT NULL,
  ADD CONSTRAINT acquisition_cost_allocations_basis_unit_check
  CHECK (basis_unit IN ('order_currency_minor', 'quantity_milli', 'weight_ng_milli'));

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


-- --- compatibility triggers -------------------------------------------------

-- Legacy `weight_g` mirrors are nullable on stock items, order lines and
-- receipt lines. A canonical nanogram value above the legacy integer-gram
-- range still writes; the mirror becomes NULL rather than failing the cast.
CREATE FUNCTION weight_columns_compat() RETURNS trigger AS $$
BEGIN
  IF TG_OP = 'INSERT' THEN
    IF NEW.weight_ng IS NULL AND NEW.weight_g IS NOT NULL THEN
      NEW.weight_ng := NEW.weight_g::bigint * 1000000000;
    ELSIF NEW.weight_ng IS NOT NULL AND NEW.weight_g IS NULL THEN
      NEW.weight_g := CASE
        WHEN NEW.weight_ng / 1000000000 BETWEEN 1 AND 2147483647
          THEN (NEW.weight_ng / 1000000000)::integer
        ELSE NULL
      END;
    END IF;
  ELSE
    IF NEW.weight_ng IS DISTINCT FROM OLD.weight_ng
       AND NEW.weight_g IS NOT DISTINCT FROM OLD.weight_g THEN
      NEW.weight_g := CASE
        WHEN NEW.weight_ng IS NOT NULL
         AND NEW.weight_ng / 1000000000 BETWEEN 1 AND 2147483647
          THEN (NEW.weight_ng / 1000000000)::integer
        ELSE NULL
      END;
    ELSIF NEW.weight_g IS DISTINCT FROM OLD.weight_g
          AND NEW.weight_ng IS NOT DISTINCT FROM OLD.weight_ng THEN
      NEW.weight_ng := NEW.weight_g::bigint * 1000000000;
    END IF;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER a_stock_items_weight_compat
  BEFORE INSERT OR UPDATE ON stock_items
  FOR EACH ROW EXECUTE FUNCTION weight_columns_compat();

CREATE TRIGGER a_purchase_order_lines_weight_compat
  BEFORE INSERT OR UPDATE ON purchase_order_lines
  FOR EACH ROW EXECUTE FUNCTION weight_columns_compat();

CREATE TRIGGER a_purchase_receipt_lines_weight_compat
  BEFORE INSERT OR UPDATE ON purchase_receipt_lines
  FOR EACH ROW EXECUTE FUNCTION weight_columns_compat();

-- A rolled-back receipt writer inserts no canonical weight, weight unit or
-- stock unit. Restore the receipt snapshot from the order line and stock item
-- at insert time so returning to head still has an exact weight basis and the
-- count unit quantity allocation needs.
CREATE FUNCTION purchase_receipt_lines_snapshot_compat() RETURNS trigger AS $$
DECLARE
  v_po_weight bigint;
  v_item_weight bigint;
  v_item_unit text;
  v_order_unit text;
  v_org_unit text;
BEGIN
  IF TG_OP <> 'INSERT' THEN
    RETURN NEW;
  END IF;
  SELECT pol.weight_ng, si.weight_ng, si.unit, po.weight_unit
    INTO v_po_weight, v_item_weight, v_item_unit, v_order_unit
    FROM purchase_order_lines pol
    JOIN purchase_orders po
      ON po.org_id = pol.org_id AND po.id = pol.purchase_order_id
    LEFT JOIN stock_items si
      ON si.org_id = pol.org_id AND si.id = pol.stock_item_id
   WHERE pol.org_id = NEW.org_id AND pol.id = NEW.po_line_id;
  IF COALESCE(v_po_weight, v_item_weight) IS NOT NULL THEN
    NEW.weight_ng := COALESCE(v_po_weight, v_item_weight);
  END IF;
  IF NEW.stock_unit IS NULL THEN
    NEW.stock_unit := v_item_unit;
  END IF;
  IF NEW.weight_unit = 'g' THEN
    IF v_order_unit IS NOT NULL THEN
      NEW.weight_unit := v_order_unit;
    ELSE
      SELECT value #>> '{}'
        INTO v_org_unit
        FROM settings
       WHERE org_id = NEW.org_id AND scope = 'org'
         AND key = 'inventory.weight_unit';
      IF v_org_unit IN ('g', 'kg', 'lb') THEN
        NEW.weight_unit := v_org_unit;
      END IF;
    END IF;
  END IF;
  IF NEW.weight_g IS NULL AND NEW.weight_ng IS NOT NULL THEN
    NEW.weight_g := CASE
      WHEN NEW.weight_ng / 1000000000 BETWEEN 1 AND 2147483647
        THEN (NEW.weight_ng / 1000000000)::integer
      ELSE NULL
    END;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER b_purchase_receipt_lines_snapshot_compat
  BEFORE INSERT ON purchase_receipt_lines
  FOR EACH ROW EXECUTE FUNCTION purchase_receipt_lines_snapshot_compat();

-- E-waste mirrors are NOT NULL bigint grams. The line mirror is the legible
-- whole-gram ceiling the previous binary displays; the disposition trigger
-- keeps `line.weight_g = sum(disposition.weight_g) + ceil(remaining_ng / 1e9)`
-- so a rollback UI sees a positive whole-gram balance until the exact
-- canonical balance reaches zero. Legacy whole-gram disposition writes equal
-- to the displayed balance clear the exact nanogram remainder, while a
-- partial whole-gram write converts at 1e9 ng/g. The exact weight_ng guards
-- stay the authority for both.
CREATE FUNCTION ewaste_intake_line_weight_compat() RETURNS trigger AS $$
BEGIN
  -- An internal balance-mirror update from the disposition trigger must not
  -- be mistaken for a legacy weight write.
  IF current_setting('marula.ewaste_balance', true) = 'on' THEN
    RETURN NEW;
  END IF;
  IF TG_OP = 'INSERT' THEN
    IF NEW.weight_ng IS NULL AND NEW.weight_g IS NOT NULL THEN
      NEW.weight_ng := NEW.weight_g::numeric * 1000000000;
    ELSIF NEW.weight_ng IS NOT NULL AND NEW.weight_g IS NULL THEN
      NEW.weight_g := GREATEST(1, CEIL(NEW.weight_ng / 1000000000))::bigint;
    END IF;
  ELSE
    IF NEW.weight_ng IS DISTINCT FROM OLD.weight_ng
       AND NEW.weight_g IS NOT DISTINCT FROM OLD.weight_g THEN
      NEW.weight_g := GREATEST(1, CEIL(NEW.weight_ng / 1000000000))::bigint;
    ELSIF NEW.weight_g IS DISTINCT FROM OLD.weight_g
          AND NEW.weight_ng IS NOT DISTINCT FROM OLD.weight_ng THEN
      NEW.weight_ng := NEW.weight_g::numeric * 1000000000;
    END IF;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE FUNCTION ewaste_disposition_weight_compat() RETURNS trigger AS $$
DECLARE
  v_is_legacy boolean := false;
  v_line_weight numeric;
  v_line_legacy bigint;
  v_disposed numeric;
  v_disposed_legacy bigint;
  v_remaining numeric;
  v_remaining_after numeric;
  v_display_before bigint;
  v_display_after bigint;
  v_new_mirror bigint;
  v_line_mirror numeric;
BEGIN
  IF TG_OP = 'UPDATE' THEN
    IF NEW.weight_ng IS DISTINCT FROM OLD.weight_ng
       AND NEW.weight_g IS NOT DISTINCT FROM OLD.weight_g THEN
      NEW.weight_g := GREATEST(1, CEIL(NEW.weight_ng / 1000000000))::bigint;
    ELSIF NEW.weight_g IS DISTINCT FROM OLD.weight_g
          AND NEW.weight_ng IS NOT DISTINCT FROM OLD.weight_ng THEN
      NEW.weight_ng := NEW.weight_g::numeric * 1000000000;
    END IF;
    RETURN NEW;
  END IF;

  v_is_legacy := NEW.weight_ng IS NULL AND NEW.weight_g IS NOT NULL;

  SELECT l.weight_ng, l.weight_g,
         COALESCE((SELECT sum(d.weight_ng) FROM ewaste_dispositions d
                    WHERE d.line_id = l.id AND d.org_id = l.org_id), 0),
         COALESCE((SELECT sum(d.weight_g) FROM ewaste_dispositions d
                    WHERE d.line_id = l.id AND d.org_id = l.org_id), 0)
    INTO v_line_weight, v_line_legacy, v_disposed, v_disposed_legacy
    FROM ewaste_intake_lines l
   WHERE l.id = NEW.line_id AND l.org_id = NEW.org_id
   FOR UPDATE;
  IF NOT FOUND THEN
    -- The guard raises the typed line-not-found refusal.
    NEW.weight_ng := COALESCE(NEW.weight_ng, NEW.weight_g::numeric * 1000000000);
    RETURN NEW;
  END IF;

  v_remaining := v_line_weight - v_disposed;
  v_display_before := v_line_legacy - v_disposed_legacy;

  IF v_is_legacy THEN
    -- A rolled-back writer sends only the displayed whole-gram remainder.
    -- Submitting exactly that balance clears the exact fractional remainder;
    -- a smaller whole-gram draw converts at the legacy 1e9 ng/g factor.
    IF v_remaining > 0 AND v_display_before > 0 AND NEW.weight_g = v_display_before THEN
      NEW.weight_ng := v_remaining;
    ELSE
      NEW.weight_ng := NEW.weight_g::numeric * 1000000000;
    END IF;
  ELSE
    v_display_after := CEIL(GREATEST(v_remaining - NEW.weight_ng, 0) / 1000000000);
    v_new_mirror := GREATEST(1, CEIL(v_remaining / 1000000000) - v_display_after);
    NEW.weight_g := v_new_mirror;
  END IF;

  IF NEW.weight_ng <= v_remaining THEN
    v_remaining_after := v_remaining - NEW.weight_ng;
    v_display_after := CEIL(v_remaining_after / 1000000000);
    IF NOT v_is_legacy THEN
      v_new_mirror := GREATEST(1, CEIL(v_remaining / 1000000000) - v_display_after);
      NEW.weight_g := v_new_mirror;
    END IF;
    -- Mirror arithmetic can exceed the legacy bigint ceiling when a
    -- fractional partial write sits at that ceiling. Cap the mirror there;
    -- the exact nanogram balance stays authoritative and a legacy full-clear
    -- still equals the displayed balance below the cap.
    v_line_mirror := LEAST(
      v_disposed_legacy::numeric + NEW.weight_g::numeric + v_display_after::numeric,
      9223372036854775807::numeric
    );
    IF v_line_mirror <> v_line_legacy THEN
      PERFORM set_config('marula.ewaste_balance', 'on', true);
      UPDATE ewaste_intake_lines
         SET weight_g = v_line_mirror::bigint
       WHERE id = NEW.line_id AND org_id = NEW.org_id;
      PERFORM set_config('marula.ewaste_balance', '', true);
    END IF;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER a_ewaste_intake_lines_weight_compat
  BEFORE INSERT OR UPDATE ON ewaste_intake_lines
  FOR EACH ROW EXECUTE FUNCTION ewaste_intake_line_weight_compat();

CREATE TRIGGER a_ewaste_dispositions_weight_compat
  BEFORE INSERT OR UPDATE ON ewaste_dispositions
  FOR EACH ROW EXECUTE FUNCTION ewaste_disposition_weight_compat();

CREATE FUNCTION acquisition_cost_allocations_compat() RETURNS trigger AS $$
DECLARE
  v_method text;
BEGIN
  IF NEW.basis_unit IS NULL THEN
    SELECT allocation_method INTO v_method
      FROM acquisition_costs
     WHERE org_id = NEW.org_id AND id = NEW.acquisition_cost_id;
    NEW.basis_unit := CASE v_method
      WHEN 'weight' THEN 'weight_ng_milli'
      WHEN 'quantity' THEN 'quantity_milli'
      ELSE 'order_currency_minor'
    END;
  END IF;
  IF NEW.basis_value_exact IS NULL THEN
    NEW.basis_value_exact := CASE WHEN NEW.basis_unit = 'weight_ng_milli'
      THEN NEW.basis_value::numeric * 1000000000
      ELSE NEW.basis_value::numeric END;
  END IF;
  IF NEW.basis_value IS NULL THEN
    NEW.basis_value := CASE WHEN NEW.basis_unit = 'weight_ng_milli'
      THEN LEAST(TRUNC(NEW.basis_value_exact / 1000000000), 9223372036854775807)::bigint
      ELSE LEAST(NEW.basis_value_exact, 9223372036854775807)::bigint END;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER a_acquisition_cost_allocations_compat
  BEFORE INSERT ON acquisition_cost_allocations
  FOR EACH ROW EXECUTE FUNCTION acquisition_cost_allocations_compat();
