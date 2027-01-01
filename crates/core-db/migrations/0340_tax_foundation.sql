-- Tax foundation (issue #426): org legal profile, registrations/nexus,
-- client/vendor tax profiles, exemption certificates, tax-code vocabulary,
-- versioned effective-dated releases/rates/rules and the org selection row.
--
-- Additive-first. Every new table is org-scoped with RLS. Published release
-- rows are append-only; exemption certificates are append/void only. No
-- document tables are altered here (#530 owns quote/invoice/credit tax).

ALTER TABLE orgs
  ADD COLUMN legal_name text CHECK (legal_name IS NULL OR char_length(legal_name) <= 200),
  ADD COLUMN legal_address_line1 text CHECK (legal_address_line1 IS NULL OR char_length(legal_address_line1) <= 200),
  ADD COLUMN legal_address_line2 text CHECK (legal_address_line2 IS NULL OR char_length(legal_address_line2) <= 200),
  ADD COLUMN legal_city text CHECK (legal_city IS NULL OR char_length(legal_city) <= 120),
  ADD COLUMN legal_region text CHECK (legal_region IS NULL OR char_length(legal_region) <= 120),
  ADD COLUMN legal_postal_code text CHECK (legal_postal_code IS NULL OR char_length(legal_postal_code) <= 32),
  ADD COLUMN legal_country text CHECK (legal_country IS NULL OR legal_country ~ '^[A-Z]{2}$'),
  ADD COLUMN tax_contact_email text CHECK (tax_contact_email IS NULL OR char_length(tax_contact_email) <= 254);

ALTER TYPE attachment_kind ADD VALUE IF NOT EXISTS 'tax_exemption';

-- --- tax code vocabulary -----------------------------------------------------
CREATE TABLE tax_codes (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  code text NOT NULL CHECK (btrim(code) <> '' AND char_length(code) <= 80),
  label text NOT NULL CHECK (btrim(label) <> '' AND char_length(label) <= 200),
  category text NOT NULL CHECK (category IN ('goods', 'services', 'digital', 'saas', 'other')),
  default_treatment text NOT NULL CHECK (default_treatment IN ('standard', 'reduced', 'zero', 'exempt', 'reverse_charge', 'outside_scope')),
  default_pricing_behavior text NOT NULL DEFAULT 'exclusive' CHECK (default_pricing_behavior IN ('exclusive', 'inclusive')),
  active boolean NOT NULL DEFAULT true,
  retired_at timestamptz,
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_tax_codes_org_code UNIQUE (org_id, code),
  CONSTRAINT uq_tax_codes_org_id UNIQUE (org_id, id)
);
CREATE UNIQUE INDEX uq_tax_codes_org_code_ci ON tax_codes (org_id, lower(code));
CREATE INDEX idx_tax_codes_org_active ON tax_codes (org_id, active);

CREATE TABLE tax_code_mappings (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  tax_code_id uuid NOT NULL,
  target_kind text NOT NULL CHECK (target_kind IN ('provider', 'accounting')),
  target_key text NOT NULL CHECK (btrim(target_key) <> '' AND char_length(target_key) <= 120),
  external_code text NOT NULL CHECK (btrim(external_code) <> '' AND char_length(external_code) <= 120),
  external_label text CHECK (external_label IS NULL OR char_length(external_label) <= 200),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_tax_code_mappings_target UNIQUE (org_id, tax_code_id, target_kind, target_key),
  CONSTRAINT fk_tax_code_mappings_code FOREIGN KEY (org_id, tax_code_id) REFERENCES tax_codes (org_id, id) ON DELETE CASCADE
);
CREATE INDEX idx_tax_code_mappings_code ON tax_code_mappings (org_id, tax_code_id);

-- --- versioned releases, rules and rates ------------------------------------
CREATE TABLE tax_table_releases (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  label text NOT NULL CHECK (btrim(label) <> '' AND char_length(label) <= 200),
  status text NOT NULL DEFAULT 'draft' CHECK (status IN ('draft', 'published', 'retired')),
  published_at timestamptz,
  content_hash text CHECK (content_hash IS NULL OR content_hash ~ '^[0-9a-f]{64}$'),
  source_notes text CHECK (source_notes IS NULL OR char_length(source_notes) <= 4000),
  starter_key text,
  copied_from_release_id uuid REFERENCES tax_table_releases(id) ON DELETE SET NULL,
  operator_verify_required boolean NOT NULL DEFAULT true,
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_tax_releases_org_label UNIQUE (org_id, label),
  CONSTRAINT uq_tax_releases_org_id UNIQUE (org_id, id)
);
CREATE INDEX idx_tax_releases_org_status ON tax_table_releases (org_id, status, created_at DESC);

CREATE TABLE tax_rules (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  release_id uuid NOT NULL,
  country text NOT NULL CHECK (country ~ '^[A-Z]{2}$'),
  region text,
  county text,
  city text,
  district text,
  customer_type text NOT NULL DEFAULT 'any' CHECK (customer_type IN ('b2b', 'b2c', 'any')),
  requested_treatment text CHECK (requested_treatment IS NULL OR requested_treatment IN ('standard', 'reduced', 'zero', 'exempt', 'reverse_charge', 'outside_scope')),
  treatment text NOT NULL CHECK (treatment IN ('standard', 'reduced', 'zero', 'exempt', 'reverse_charge', 'outside_scope')),
  priority integer NOT NULL DEFAULT 0,
  effective_from date,
  effective_to date,
  requires_cross_border boolean NOT NULL DEFAULT false,
  code_category text,
  legal_mention text,
  place_of_supply jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(place_of_supply) = 'object'),
  source_notes text,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT fk_tax_rules_release FOREIGN KEY (org_id, release_id) REFERENCES tax_table_releases (org_id, id) ON DELETE CASCADE,
  CONSTRAINT uq_tax_rules_org_id UNIQUE (org_id, id),
  CONSTRAINT tax_rules_effective_order CHECK (effective_to IS NULL OR effective_from IS NULL OR effective_from <= effective_to)
);
CREATE INDEX idx_tax_rules_release ON tax_rules (org_id, release_id);
CREATE INDEX idx_tax_rules_match ON tax_rules (org_id, release_id, country, priority DESC);

CREATE TABLE tax_rates (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  release_id uuid NOT NULL,
  rule_id uuid NOT NULL,
  authority text NOT NULL CHECK (btrim(authority) <> '' AND char_length(authority) <= 200),
  level text NOT NULL CHECK (level IN ('country', 'region', 'county', 'city', 'district')),
  component_order integer NOT NULL DEFAULT 1,
  base_kind text NOT NULL DEFAULT 'net' CHECK (base_kind IN ('net', 'net_plus_prior')),
  rate_e8 bigint NOT NULL CHECK (rate_e8 >= 0 AND rate_e8 <= 100000000),
  effective_from date,
  effective_to date,
  rounding_policy text NOT NULL DEFAULT 'per_line' CHECK (rounding_policy IN ('per_line', 'per_group')),
  source text,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT fk_tax_rates_rule FOREIGN KEY (org_id, rule_id) REFERENCES tax_rules (org_id, id) ON DELETE CASCADE,
  CONSTRAINT fk_tax_rates_release FOREIGN KEY (org_id, release_id) REFERENCES tax_table_releases (org_id, id) ON DELETE CASCADE,
  CONSTRAINT tax_rates_effective_order CHECK (effective_to IS NULL OR effective_from IS NULL OR effective_from <= effective_to)
);
CREATE INDEX idx_tax_rates_rule ON tax_rates (org_id, rule_id, component_order);
CREATE INDEX idx_tax_rates_release ON tax_rates (org_id, release_id);

CREATE TABLE tax_org_settings (
  org_id uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
  selected_release_id uuid,
  provider_key text NOT NULL DEFAULT 'table' CHECK (provider_key = 'table'),
  updated_by uuid REFERENCES users(id) ON DELETE SET NULL,
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT fk_tax_settings_release FOREIGN KEY (org_id, selected_release_id) REFERENCES tax_table_releases (org_id, id) ON DELETE RESTRICT
);

-- --- registrations, nexus and party profiles --------------------------------
CREATE TABLE tax_registrations (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  kind text NOT NULL CHECK (kind IN ('vat', 'gst', 'sales_tax', 'oss', 'ioss', 'other')),
  country text NOT NULL CHECK (country ~ '^[A-Z]{2}$'),
  region text,
  scheme text,
  registration_number text NOT NULL CHECK (btrim(registration_number) <> '' AND char_length(registration_number) <= 80),
  effective_from date,
  effective_to date,
  status text NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'inactive', 'expired')),
  verified_at timestamptz,
  source text,
  notes text CHECK (notes IS NULL OR char_length(notes) <= 2000),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT tax_registrations_effective_order CHECK (effective_to IS NULL OR effective_from IS NULL OR effective_from <= effective_to)
);
CREATE UNIQUE INDEX uq_tax_registrations_number ON tax_registrations (org_id, kind, country, lower(coalesce(region, '')), lower(registration_number));
CREATE INDEX idx_tax_registrations_lookup ON tax_registrations (org_id, country, status);

CREATE TABLE tax_nexus (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  kind text NOT NULL CHECK (kind IN ('physical', 'economic_threshold', 'voluntary')),
  country text NOT NULL CHECK (country ~ '^[A-Z]{2}$'),
  region text,
  threshold_amount_minor bigint CHECK (threshold_amount_minor IS NULL OR threshold_amount_minor >= 0),
  threshold_currency text CHECK (threshold_currency IS NULL OR threshold_currency ~ '^[A-Z]{3}$'),
  threshold_source text,
  review_on date,
  next_review_on date,
  notes text CHECK (notes IS NULL OR char_length(notes) <= 2000),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX idx_tax_nexus_lookup ON tax_nexus (org_id, country);

CREATE TABLE client_tax_profiles (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  client_id uuid NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
  legal_name text CHECK (legal_name IS NULL OR char_length(legal_name) <= 200),
  address_line1 text CHECK (address_line1 IS NULL OR char_length(address_line1) <= 200),
  address_line2 text CHECK (address_line2 IS NULL OR char_length(address_line2) <= 200),
  city text CHECK (city IS NULL OR char_length(city) <= 120),
  region text CHECK (region IS NULL OR char_length(region) <= 120),
  postal_code text CHECK (postal_code IS NULL OR char_length(postal_code) <= 32),
  country text CHECK (country IS NULL OR country ~ '^[A-Z]{2}$'),
  tax_id_type text,
  tax_id_value text CHECK (tax_id_value IS NULL OR char_length(tax_id_value) <= 120),
  tax_id_normalized text CHECK (tax_id_normalized IS NULL OR char_length(tax_id_normalized) <= 120),
  tax_id_validation_status text CHECK (tax_id_validation_status IS NULL OR tax_id_validation_status IN ('valid', 'invalid', 'unchecked')),
  tax_id_validation_source text,
  tax_id_validated_at timestamptz,
  default_tax_code_id uuid,
  notes text CHECK (notes IS NULL OR char_length(notes) <= 2000),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_client_tax_profiles_client UNIQUE (org_id, client_id),
  CONSTRAINT fk_client_tax_profiles_code FOREIGN KEY (org_id, default_tax_code_id) REFERENCES tax_codes (org_id, id) ON DELETE RESTRICT
);
CREATE INDEX idx_client_tax_profiles_client ON client_tax_profiles (org_id, client_id);

CREATE TABLE vendor_tax_profiles (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  vendor_id uuid NOT NULL REFERENCES vendors(id) ON DELETE CASCADE,
  legal_name text CHECK (legal_name IS NULL OR char_length(legal_name) <= 200),
  address_line1 text CHECK (address_line1 IS NULL OR char_length(address_line1) <= 200),
  address_line2 text CHECK (address_line2 IS NULL OR char_length(address_line2) <= 200),
  city text CHECK (city IS NULL OR char_length(city) <= 120),
  region text CHECK (region IS NULL OR char_length(region) <= 120),
  postal_code text CHECK (postal_code IS NULL OR char_length(postal_code) <= 32),
  country text CHECK (country IS NULL OR country ~ '^[A-Z]{2}$'),
  tax_id_type text,
  tax_id_value text CHECK (tax_id_value IS NULL OR char_length(tax_id_value) <= 120),
  tax_id_normalized text CHECK (tax_id_normalized IS NULL OR char_length(tax_id_normalized) <= 120),
  tax_id_validation_status text CHECK (tax_id_validation_status IS NULL OR tax_id_validation_status IN ('valid', 'invalid', 'unchecked')),
  tax_id_validation_source text,
  tax_id_validated_at timestamptz,
  default_tax_treatment text CHECK (default_tax_treatment IS NULL OR default_tax_treatment IN ('standard', 'reduced', 'zero', 'exempt', 'reverse_charge', 'outside_scope')),
  notes text CHECK (notes IS NULL OR char_length(notes) <= 2000),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_vendor_tax_profiles_vendor UNIQUE (org_id, vendor_id)
);
CREATE INDEX idx_vendor_tax_profiles_vendor ON vendor_tax_profiles (org_id, vendor_id);

-- --- exemption certificates (append/void only) ------------------------------
CREATE TABLE tax_exemptions (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  client_id uuid NOT NULL REFERENCES clients(id) ON DELETE CASCADE,
  jurisdiction_country text NOT NULL CHECK (jurisdiction_country ~ '^[A-Z]{2}$'),
  jurisdiction_region text,
  scope text CHECK (scope IS NULL OR char_length(scope) <= 200),
  exemption_type text NOT NULL CHECK (exemption_type IN ('resale', 'nonprofit', 'government', 'other')),
  certificate_number text NOT NULL CHECK (btrim(certificate_number) <> '' AND char_length(certificate_number) <= 120),
  issued_on date,
  expires_on date,
  status text NOT NULL DEFAULT 'recorded' CHECK (status IN ('recorded', 'verified', 'expired', 'revoked')),
  verified_by uuid REFERENCES users(id) ON DELETE SET NULL,
  verified_at timestamptz,
  voided_at timestamptz,
  voided_by uuid REFERENCES users(id) ON DELETE SET NULL,
  void_reason text,
  supersedes_id uuid REFERENCES tax_exemptions(id) ON DELETE SET NULL,
  notes text CHECK (notes IS NULL OR char_length(notes) <= 2000),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT tax_exemptions_date_order CHECK (expires_on IS NULL OR issued_on IS NULL OR issued_on <= expires_on)
);
CREATE INDEX idx_tax_exemptions_client ON tax_exemptions (org_id, client_id, status);

ALTER TABLE attachments
  ADD COLUMN tax_exemption_id uuid REFERENCES tax_exemptions(id) ON DELETE CASCADE;

ALTER TABLE attachments DROP CONSTRAINT attachments_owner_shape;
ALTER TABLE attachments DROP CONSTRAINT attachments_link_shape;
ALTER TABLE attachments ADD CONSTRAINT attachments_owner_shape CHECK (
  (
    email_message_id IS NOT NULL AND ticket_id IS NULL
      AND ticket_comment_id IS NULL AND tax_exemption_id IS NULL
  )
  OR (
    email_message_id IS NULL AND ticket_id IS NOT NULL
      AND tax_exemption_id IS NULL
  )
  OR (
    email_message_id IS NULL AND ticket_id IS NULL
      AND ticket_comment_id IS NULL AND tax_exemption_id IS NOT NULL
  )
);
ALTER TABLE attachments ADD CONSTRAINT attachments_link_shape CHECK (
  ticket_comment_id IS NULL
  OR (ticket_id IS NOT NULL AND email_message_id IS NULL AND tax_exemption_id IS NULL)
);
CREATE UNIQUE INDEX uq_tax_exemptions_attachment
  ON attachments (org_id, tax_exemption_id)
  WHERE tax_exemption_id IS NOT NULL;

-- --- immutability and append/void triggers ----------------------------------
CREATE OR REPLACE FUNCTION tax_release_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF current_setting('app.dev_reset_bypass', true) = 'on' THEN
    IF TG_OP = 'DELETE' THEN
      RETURN OLD;
    END IF;
    RETURN NEW;
  END IF;
  IF TG_OP = 'DELETE' THEN
    IF NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id) THEN
      RETURN OLD;
    END IF;
    IF OLD.status <> 'draft' THEN
      RAISE EXCEPTION 'published or retired tax releases cannot be deleted';
    END IF;
    RETURN OLD;
  END IF;
  IF OLD.status <> 'draft' THEN
    IF OLD.status = 'published' AND NEW.status = 'retired'
       AND NEW.label = OLD.label
       AND NEW.content_hash IS NOT DISTINCT FROM OLD.content_hash
       AND NEW.source_notes IS NOT DISTINCT FROM OLD.source_notes
       AND NEW.published_at IS NOT DISTINCT FROM OLD.published_at THEN
      RETURN NEW;
    END IF;
    IF (NEW.created_by IS NOT DISTINCT FROM OLD.created_by
        OR (NEW.created_by IS NULL AND OLD.created_by IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM users u WHERE u.id = OLD.created_by)))
       AND (NEW.copied_from_release_id IS NOT DISTINCT FROM OLD.copied_from_release_id
        OR (NEW.copied_from_release_id IS NULL AND OLD.copied_from_release_id IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM tax_table_releases r WHERE r.id = OLD.copied_from_release_id)))
       AND (to_jsonb(NEW) - 'created_by' - 'copied_from_release_id')
         = (to_jsonb(OLD) - 'created_by' - 'copied_from_release_id') THEN
      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'published or retired tax releases are immutable';
  END IF;
  RETURN NEW;
END;
$$;
CREATE TRIGGER trg_tax_releases_guard
  BEFORE UPDATE OR DELETE ON tax_table_releases
  FOR EACH ROW EXECUTE FUNCTION tax_release_guard();

CREATE OR REPLACE FUNCTION tax_release_child_guard() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  rel_status text;
  target_id uuid;
  target_org uuid;
  old_status text;
BEGIN
  IF current_setting('app.dev_reset_bypass', true) = 'on' THEN
    IF TG_OP = 'DELETE' THEN
      RETURN OLD;
    END IF;
    RETURN NEW;
  END IF;
  IF TG_OP = 'DELETE' THEN
    IF NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id) THEN
      RETURN OLD;
    END IF;
    target_id := OLD.release_id;
    target_org := OLD.org_id;
    SELECT status INTO rel_status FROM tax_table_releases
     WHERE id = target_id AND org_id = target_org;
    IF rel_status IS NOT NULL AND rel_status <> 'draft' THEN
      RAISE EXCEPTION 'rules and rates can only change while their release is a draft';
    END IF;
    RETURN OLD;
  END IF;
  target_id := NEW.release_id;
  target_org := NEW.org_id;
  SELECT status INTO rel_status FROM tax_table_releases
   WHERE id = target_id AND org_id = target_org;
  IF rel_status IS NOT NULL AND rel_status <> 'draft' THEN
    RAISE EXCEPTION 'rules and rates can only change while their release is a draft';
  END IF;
  IF TG_OP = 'UPDATE' THEN
    SELECT status INTO old_status FROM tax_table_releases
     WHERE id = OLD.release_id AND org_id = OLD.org_id;
    IF old_status IS NOT NULL AND old_status <> 'draft' THEN
      RAISE EXCEPTION 'rules and rates can only change while their release is a draft';
    END IF;
  END IF;
  RETURN NEW;
END;
$$;
CREATE TRIGGER trg_tax_rules_guard
  BEFORE INSERT OR UPDATE OR DELETE ON tax_rules
  FOR EACH ROW EXECUTE FUNCTION tax_release_child_guard();
CREATE TRIGGER trg_tax_rates_guard
  BEFORE INSERT OR UPDATE OR DELETE ON tax_rates
  FOR EACH ROW EXECUTE FUNCTION tax_release_child_guard();

CREATE OR REPLACE FUNCTION tax_exemption_guard() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF current_setting('app.dev_reset_bypass', true) = 'on' THEN
    IF TG_OP = 'DELETE' THEN
      RETURN OLD;
    END IF;
    RETURN NEW;
  END IF;
  IF TG_OP = 'DELETE' THEN
    IF NOT EXISTS (SELECT 1 FROM orgs o WHERE o.id = OLD.org_id) THEN
      RETURN OLD;
    END IF;
    RAISE EXCEPTION 'tax exemption certificates are append/void only';
  END IF;
  IF NEW.client_id IS DISTINCT FROM OLD.client_id
     OR NEW.jurisdiction_country IS DISTINCT FROM OLD.jurisdiction_country
     OR NEW.jurisdiction_region IS DISTINCT FROM OLD.jurisdiction_region
     OR NEW.scope IS DISTINCT FROM OLD.scope
     OR NEW.exemption_type IS DISTINCT FROM OLD.exemption_type
     OR NEW.certificate_number IS DISTINCT FROM OLD.certificate_number
     OR NEW.issued_on IS DISTINCT FROM OLD.issued_on
     OR NEW.expires_on IS DISTINCT FROM OLD.expires_on THEN
    RAISE EXCEPTION 'recorded exemption certificate facts cannot be edited; void and record a new certificate';
  END IF;
  RETURN NEW;
END;
$$;
CREATE TRIGGER trg_tax_exemptions_guard
  BEFORE UPDATE OR DELETE ON tax_exemptions
  FOR EACH ROW EXECUTE FUNCTION tax_exemption_guard();

-- --- RLS on every new org-scoped table --------------------------------------
ALTER TABLE tax_codes ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_codes_org ON tax_codes
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE tax_code_mappings ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_code_mappings_org ON tax_code_mappings
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE tax_table_releases ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_table_releases_org ON tax_table_releases
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE tax_rules ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_rules_org ON tax_rules
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE tax_rates ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_rates_org ON tax_rates
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE tax_org_settings ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_org_settings_org ON tax_org_settings
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE tax_registrations ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_registrations_org ON tax_registrations
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE tax_nexus ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_nexus_org ON tax_nexus
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE client_tax_profiles ENABLE ROW LEVEL SECURITY;
CREATE POLICY client_tax_profiles_org ON client_tax_profiles
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE vendor_tax_profiles ENABLE ROW LEVEL SECURITY;
CREATE POLICY vendor_tax_profiles_org ON vendor_tax_profiles
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE tax_exemptions ENABLE ROW LEVEL SECURITY;
CREATE POLICY tax_exemptions_org ON tax_exemptions
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);
