-- Validate the widened disposition vocabulary and movement-kind CHECKs added
-- NOT VALID in migration 0275. Each validation takes SHARE UPDATE EXCLUSIVE,
-- which does not block ordinary reads or writes; running in its own file keeps
-- the scan out of the DDL transaction that took ACCESS EXCLUSIVE locks.
ALTER TABLE credit_note_lines
  VALIDATE CONSTRAINT credit_note_lines_disposition;

ALTER TABLE stock_movements
  VALIDATE CONSTRAINT stock_movements_kind_check;
