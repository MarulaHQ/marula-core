-- Migration 0282: BI export connections and dataset credentials (#424).
--
-- One row per organization-configured BI target. Secrets are never stored
-- here: each connection links to a scoped API key row (`api_keys`), whose
-- HMAC hash is the only stored key material and whose raw token is returned
-- once at create/rotate. `credential_scopes` mirrors the scopes minted on the
-- linked key so rotation can mint the same grant without widening it.

CREATE TABLE bi_connections (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  label text NOT NULL CHECK (btrim(label) <> '' AND char_length(label) <= 120),
  target_kind text NOT NULL CHECK (target_kind IN
    ('metabase', 'superset', 'power_bi', 'generic_http', 'generic_csv')),
  config jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(config) = 'object'),
  enabled boolean NOT NULL DEFAULT true,
  credential_scopes jsonb NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(credential_scopes) = 'array'),
  credential_key_id uuid REFERENCES api_keys(id) ON DELETE SET NULL,
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  last_tested_at timestamptz,
  last_test_ok boolean,
  last_test_detail jsonb,
  CONSTRAINT bi_connections_org_label_key UNIQUE (org_id, label)
);

CREATE INDEX idx_bi_connections_org
  ON bi_connections (org_id, created_at DESC, id DESC);

ALTER TABLE bi_connections ENABLE ROW LEVEL SECURITY;
CREATE POLICY bi_connections_org ON bi_connections
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

GRANT SELECT, INSERT, UPDATE, DELETE ON bi_connections TO marula_app;
