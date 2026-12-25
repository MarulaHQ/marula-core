-- no-transaction
-- Validation of the single-parent rule added NOT VALID in migration 0270.
-- Runs as its own statement so it does not extend the ACCESS EXCLUSIVE lock
-- taken by the column changes; VALIDATE CONSTRAINT takes SHARE UPDATE
-- EXCLUSIVE and does not block ordinary reads or writes.
ALTER TABLE ticket_cost_lines
  VALIDATE CONSTRAINT ticket_cost_lines_single_parent;
