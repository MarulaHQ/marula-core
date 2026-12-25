-- Explicit receipt coverage for a purchase bill. The project rollup excludes
-- a receipt-backed recharge only when the posted bill recorded that exact
-- receipt line as covered. The coverage rule is: every receipt line committed
-- on the purchase order when the bill amount is recorded or updated (under
-- the purchase-order lock) is covered; a receipt that arrives after posting is
-- never in the posted bill and its recharge still contributes.
CREATE TABLE purchase_bill_receipt_lines (
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  bill_id uuid NOT NULL REFERENCES purchase_bills(id) ON DELETE CASCADE,
  receipt_line_id uuid NOT NULL REFERENCES purchase_receipt_lines(id) ON DELETE CASCADE,
  created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
  PRIMARY KEY (bill_id, receipt_line_id)
);
CREATE INDEX idx_purchase_bill_receipt_lines_line
  ON purchase_bill_receipt_lines (org_id, receipt_line_id);

ALTER TABLE purchase_bill_receipt_lines ENABLE ROW LEVEL SECURITY;
CREATE POLICY purchase_bill_receipt_lines_org ON purchase_bill_receipt_lines
  USING (org_id = current_setting('app.org_id', true)::uuid);

-- Historical bills recorded before this migration have no exact coverage
-- snapshot. The chosen default is that they cover no receipt lines: receipt
-- transaction start timestamps cannot prove membership (a receipt can start
-- before the amount was set and commit after it), so every historical
-- recharge stays in project spend exactly as the base rollup counted it.
-- New bills and draft updates snapshot their receipt lines explicitly through
-- this trigger, which also keeps bills written by a rolled-back binary in
-- step with their receipt set at the moment the amount is written. Posting
-- changes none of these columns and never refreshes the snapshot, so a
-- receipt arriving after the amount is set stays uncovered.
CREATE FUNCTION purchase_bill_coverage_compat() RETURNS trigger AS $$
BEGIN
  IF TG_OP = 'INSERT' OR OLD.posted_at IS NULL THEN
    DELETE FROM purchase_bill_receipt_lines
     WHERE org_id = NEW.org_id AND bill_id = NEW.id;
    INSERT INTO purchase_bill_receipt_lines (org_id, bill_id, receipt_line_id)
    SELECT NEW.org_id, NEW.id, rl.id
      FROM purchase_receipt_lines rl
      JOIN purchase_receipts r
        ON r.org_id = rl.org_id AND r.id = rl.receipt_id
     WHERE rl.org_id = NEW.org_id
       AND r.purchase_order_id = NEW.purchase_order_id
    ON CONFLICT (bill_id, receipt_line_id) DO NOTHING;
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER a_purchase_bills_coverage_compat
  AFTER INSERT OR UPDATE OF bill_number, amount_minor, currency ON purchase_bills
  FOR EACH ROW EXECUTE FUNCTION purchase_bill_coverage_compat();
