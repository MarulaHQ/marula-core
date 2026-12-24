-- Capture the receipt-coverage cut-off a purchase bill amount was set at, so
-- the project rollup excludes only receipt-backed recharges whose receipt was
-- already covered by the posted bill. A receipt recorded after the bill's last
-- record/update is not covered and its recharge still contributes.
ALTER TABLE purchase_bills
  ADD COLUMN receipt_coverage_cutoff timestamptz;

UPDATE purchase_bills
   SET receipt_coverage_cutoff = COALESCE(updated_at, created_at);

ALTER TABLE purchase_bills
  ALTER COLUMN receipt_coverage_cutoff SET DEFAULT now(),
  ALTER COLUMN receipt_coverage_cutoff SET NOT NULL;
