-- Tax foundation catalogue defaults, permissions and event registrations
-- (issue #426). Additive-only.

ALTER TABLE catalog_items
  ADD COLUMN default_sale_tax_code_id uuid,
  ADD COLUMN pricing_behavior text CHECK (pricing_behavior IS NULL OR pricing_behavior IN ('exclusive', 'inclusive')),
  ADD CONSTRAINT fk_catalog_items_default_sale_tax_code
    FOREIGN KEY (org_id, default_sale_tax_code_id)
    REFERENCES tax_codes (org_id, id) ON DELETE RESTRICT;

CREATE INDEX idx_catalog_items_default_sale_tax_code
  ON catalog_items (org_id, default_sale_tax_code_id)
  WHERE default_sale_tax_code_id IS NOT NULL;

-- Seed the two default org tax codes and map the legacy boolean explicitly.
-- This never infers a jurisdiction rate; it only records the org's own
-- editable standard/zero vocabulary.
DO $catalog_defaults$
DECLARE
  org record;
  standard_id uuid;
  zero_id uuid;
BEGIN
  FOR org IN SELECT id FROM orgs LOOP
    SELECT id INTO standard_id FROM tax_codes
     WHERE org_id = org.id AND code = 'standard';
    IF standard_id IS NULL THEN
      standard_id := gen_random_uuid();
      INSERT INTO tax_codes (id, org_id, code, label, category, default_treatment, default_pricing_behavior)
      VALUES (standard_id, org.id, 'standard', 'Standard-rated', 'services', 'standard', 'exclusive');
    END IF;
    SELECT id INTO zero_id FROM tax_codes
     WHERE org_id = org.id AND code = 'zero';
    IF zero_id IS NULL THEN
      zero_id := gen_random_uuid();
      INSERT INTO tax_codes (id, org_id, code, label, category, default_treatment, default_pricing_behavior)
      VALUES (zero_id, org.id, 'zero', 'Zero-rated / exempt', 'goods', 'zero', 'exclusive');
    END IF;

    UPDATE catalog_items
       SET default_sale_tax_code_id = CASE WHEN taxable THEN standard_id ELSE zero_id END,
           updated_at = updated_at
     WHERE org_id = org.id
       AND default_sale_tax_code_id IS NULL;
  END LOOP;
END
$catalog_defaults$;

-- Backfill the new permission keys onto the shipped preset rows. Owner/Admin
-- hold both; Bookkeeper and Auditor hold read only; no other preset widens.
DO $presets$
DECLARE
  org record;
  grant_json jsonb;
BEGIN
  FOR org IN SELECT id FROM orgs LOOP
    FOREACH grant_json IN ARRAY ARRAY['"tax:read"'::jsonb, '"tax:manage"'::jsonb]
    LOOP
      UPDATE roles r
         SET permissions = r.permissions || grant_json
       WHERE r.org_id = org.id
         AND r.builtin IN ('owner', 'admin')
         AND NOT (r.permissions @> grant_json);
    END LOOP;
    FOREACH grant_json IN ARRAY ARRAY['"tax:read"'::jsonb]
    LOOP
      UPDATE roles r
         SET permissions = r.permissions || grant_json
       WHERE r.org_id = org.id
         AND r.builtin IN ('bookkeeper', 'auditor')
         AND NOT (r.permissions @> grant_json);
    END LOOP;
  END LOOP;
END
$presets$;

INSERT INTO event_types (event_type, source, label, description) VALUES
  ('tax.profile_updated', 'platform', 'Tax profile updated', 'An org, client or vendor tax profile, registration or nexus record changed'),
  ('tax.exemption_changed', 'platform', 'Tax exemption changed', 'A client tax exemption certificate was recorded, verified, revoked or voided'),
  ('tax.code_changed', 'platform', 'Tax code changed', 'A tax code or mapping in the org vocabulary changed'),
  ('tax.release_changed', 'platform', 'Tax release changed', 'A versioned tax release was published, activated or retired')
ON CONFLICT (event_type) DO NOTHING;
