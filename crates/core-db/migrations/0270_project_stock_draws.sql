-- Direct project stock draws (issue #190): a part can belong to a project
-- without a ticket, and the movement ledger carries that project anchor.
--
-- `ticket_cost_lines` gains a nullable `project_id` and `ticket_id` becomes
-- nullable, with a CHECK that exactly one parent is present. Existing rows
-- keep their ticket and pass the check. Direct project cost lines are
-- deleted with their project; ticket lines keep their ticket cascade and
-- continue to reach projects through `project_ticket_links`.
--
-- `stock_movements` gains a nullable `project_id` referencing projects with
-- `ON DELETE SET NULL`, matching its other traceability anchors. A direct
-- project draw sets it and leaves `ticket_id` null.
--
-- `stock_movements_append_only()` is replaced so its allow-list covers every
-- nullable reference on the ledger, including the two links migration 0263
-- added (`ticket_cost_line_id`, `reverses_movement_id`) and the new
-- `project_id`. Each may go from a value to NULL only when the referenced row
-- is already gone, which is the shape a foreign-key `SET NULL` action runs on
-- a normal delete. A direct edit or a re-pointed reference still raises.
--
-- No new user-data table is added. Lock cost: both tables are per-org
-- ledgers that grow with movement and line count, and every ALTER takes
-- ACCESS EXCLUSIVE until commit; the new indexes are plain because the
-- runner wraps each file in a transaction, where CONCURRENTLY is illegal,
-- and each covers a column no existing row fills.

-- --- ticket cost lines: one parent, ticket or project ------------------------

ALTER TABLE ticket_cost_lines
  ALTER COLUMN ticket_id DROP NOT NULL,
  ADD COLUMN project_id uuid REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ticket_cost_lines
  ADD CONSTRAINT ticket_cost_lines_single_parent
  CHECK ((ticket_id IS NOT NULL) <> (project_id IS NOT NULL)) NOT VALID;

ALTER TABLE ticket_cost_lines VALIDATE CONSTRAINT ticket_cost_lines_single_parent;

CREATE INDEX idx_ticket_cost_lines_project
  ON ticket_cost_lines (org_id, project_id)
  WHERE project_id IS NOT NULL;

-- --- stock movements: project anchor -----------------------------------------

ALTER TABLE stock_movements
  ADD COLUMN project_id uuid REFERENCES projects(id) ON DELETE SET NULL;

CREATE INDEX idx_stock_movements_project
  ON stock_movements (org_id, project_id)
  WHERE project_id IS NOT NULL;

-- --- append-only guard: every nullable reference may be nulled by its FK ----

CREATE OR REPLACE FUNCTION stock_movements_append_only() RETURNS trigger AS $$
BEGIN
  IF current_setting('app.dev_reset_bypass', true) = 'on' THEN
    RETURN COALESCE(NEW, OLD);
  END IF;

  IF TG_OP = 'DELETE' THEN
    IF NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id) THEN
      RETURN OLD;
    END IF;
  ELSIF TG_OP = 'UPDATE' THEN
    IF (NEW.from_location_id IS NOT DISTINCT FROM OLD.from_location_id
        OR (NEW.from_location_id IS NULL AND OLD.from_location_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM stock_locations l WHERE l.id = OLD.from_location_id)))
       AND (NEW.to_location_id IS NOT DISTINCT FROM OLD.to_location_id
        OR (NEW.to_location_id IS NULL AND OLD.to_location_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM stock_locations l WHERE l.id = OLD.to_location_id)))
       AND (NEW.serial_id IS NOT DISTINCT FROM OLD.serial_id
        OR (NEW.serial_id IS NULL AND OLD.serial_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM stock_serials s WHERE s.id = OLD.serial_id)))
       AND (NEW.client_id IS NOT DISTINCT FROM OLD.client_id
        OR (NEW.client_id IS NULL AND OLD.client_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM clients c WHERE c.id = OLD.client_id)))
       AND (NEW.ticket_id IS NOT DISTINCT FROM OLD.ticket_id
        OR (NEW.ticket_id IS NULL AND OLD.ticket_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM tickets t WHERE t.id = OLD.ticket_id)))
       AND (NEW.project_id IS NOT DISTINCT FROM OLD.project_id
        OR (NEW.project_id IS NULL AND OLD.project_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM projects p WHERE p.id = OLD.project_id)))
       AND (NEW.created_by IS NOT DISTINCT FROM OLD.created_by
        OR (NEW.created_by IS NULL AND OLD.created_by IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = OLD.created_by)))
       AND (NEW.ticket_cost_line_id IS NOT DISTINCT FROM OLD.ticket_cost_line_id
        OR (NEW.ticket_cost_line_id IS NULL AND OLD.ticket_cost_line_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM ticket_cost_lines c WHERE c.id = OLD.ticket_cost_line_id)))
       AND (NEW.reverses_movement_id IS NOT DISTINCT FROM OLD.reverses_movement_id
        OR (NEW.reverses_movement_id IS NULL AND OLD.reverses_movement_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM stock_movements m WHERE m.id = OLD.reverses_movement_id)))
       AND (to_jsonb(NEW)
              - 'from_location_id' - 'to_location_id' - 'serial_id'
              - 'client_id' - 'ticket_id' - 'project_id' - 'created_by'
              - 'ticket_cost_line_id' - 'reverses_movement_id')
         = (to_jsonb(OLD)
              - 'from_location_id' - 'to_location_id' - 'serial_id'
              - 'client_id' - 'ticket_id' - 'project_id' - 'created_by'
              - 'ticket_cost_line_id' - 'reverses_movement_id')
    THEN
      RETURN NEW;
    END IF;
  END IF;

  RAISE EXCEPTION 'stock_movements is append-only: % rejected', TG_OP;
END;
$$ LANGUAGE plpgsql;
