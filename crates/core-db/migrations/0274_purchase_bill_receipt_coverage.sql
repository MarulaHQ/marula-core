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

-- Historical bills have no recorded coverage snapshot. Backfill only where
-- the last amount-setting operation is identifiable: the latest
-- `purchase.bill_recorded` audit event for the bill, or for an unposted draft
-- with no audit history its `updated_at`. A posted bill with no history (audit
-- retention purge or seed) covers no receipt lines, which preserves every
-- historical recharge exactly as the base rollup counted it. Posting never
-- creates coverage rows, so a receipt committed after the last amount-setting
-- operation stays uncovered.
INSERT INTO purchase_bill_receipt_lines (org_id, bill_id, receipt_line_id)
SELECT b.org_id, b.id, rl.id
FROM purchase_bills b
JOIN purchase_receipts r
  ON r.org_id = b.org_id AND r.purchase_order_id = b.purchase_order_id
JOIN purchase_receipt_lines rl
  ON rl.org_id = r.org_id AND rl.receipt_id = r.id
CROSS JOIN LATERAL (
  SELECT COALESCE(
    (SELECT max(a.occurred_at)
       FROM audit_events a
      WHERE a.org_id = b.org_id
        AND a.action = 'purchase.bill_recorded'
        AND a.entity_type = 'purchase_bill'
        AND a.entity_id = b.id::text),
    CASE WHEN b.posted_at IS NULL THEN b.updated_at ELSE NULL END
  ) AS cutoff
) last_amount
WHERE last_amount.cutoff IS NOT NULL
  AND rl.created_at <= last_amount.cutoff
ON CONFLICT (bill_id, receipt_line_id) DO NOTHING;
