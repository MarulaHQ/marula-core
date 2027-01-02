-- E-signature provider foundation (issue #406). Additive-only.
--
-- Seven org-scoped tables with row-level security, the additive widening of
-- `document_links.to_kind` for quote and contract targets, and the new e-sign
-- event-type registrations. Nothing existing is rewritten.
--
--   * esign_provider_connections — one connection per provider per org, pinned
--     to the plugin surface entry that declared it. Non-secret settings, a
--     sealed credential document (write-only), a config version that must be
--     tested before sends, enable/disable, and a hashed public webhook token.
--   * esign_requests — one immutable snapshot PDF and its provider envelope.
--     Status is monotonic; `submission_uncertain` marks an ambiguous create
--     that must never be retried automatically.
--   * esign_request_recipients — ordered signers/copy recipients with monotonic
--     per-recipient status.
--   * esign_request_files — the content-addressed objects a request owns
--     (snapshot, signed PDF, audit certificate). Registered in
--     `object_inventory` as owners on the shared attachment key space.
--   * esign_request_events — append-only timeline (enforced by trigger).
--   * esign_webhook_events — the replay fence and audit ledger for public
--     webhook deliveries; one provider event id per connection.
--   * esign_temp_uploads — scanned PDF uploads waiting to be snapshotted; TTL
--     expiry, not a permanent store.

CREATE TABLE esign_provider_connections (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  provider_key text NOT NULL CHECK (provider_key ~ '^[a-z][a-z0-9_]{1,47}$'),
  provider_entry_key text NOT NULL
    CHECK (provider_entry_key ~ '^plugin\.[a-z0-9_-]+\.[a-z][a-z0-9_]{0,63}$'),
  display_label text NOT NULL
    CHECK (btrim(display_label) <> '' AND char_length(display_label) <= 120),
  base_url text
    CHECK (base_url IS NULL OR (btrim(base_url) <> '' AND char_length(base_url) <= 2048)),
  settings jsonb NOT NULL DEFAULT '{}'::jsonb
    CHECK (jsonb_typeof(settings) = 'object'),
  -- Sealed credential document (MRSE1 envelope AAD-bound to this org,
  -- connection and provider key). NULL means no credentials stored yet.
  sealed_secrets bytea,
  secret_version integer NOT NULL DEFAULT 0 CHECK (secret_version >= 0),
  -- Bumped on every settings/secret/base-url change. A test stamps
  -- tested_config_version with config_version; a send requires they match.
  config_version integer NOT NULL DEFAULT 1 CHECK (config_version >= 0),
  tested_config_version integer CHECK (tested_config_version IS NULL OR tested_config_version >= 0),
  status text NOT NULL DEFAULT 'unconfigured'
    CHECK (status IN ('unconfigured', 'connected', 'error')),
  status_detail text CHECK (status_detail IS NULL OR char_length(status_detail) <= 2000),
  last_tested_at timestamptz,
  enabled boolean NOT NULL DEFAULT false,
  -- SHA-256 hex of the public webhook URL token. The token itself is returned
  -- once on rotation and never stored.
  webhook_token_hash text CHECK (webhook_token_hash IS NULL OR webhook_token_hash ~ '^[0-9a-f]{64}$'),
  webhook_token_rotated_at timestamptz,
  -- Fixed one-minute delivery window for the public webhook rate limit; every
  -- delivery (including replays) increments it atomically on the connection.
  webhook_rate_window timestamptz,
  webhook_rate_count integer NOT NULL DEFAULT 0 CHECK (webhook_rate_count >= 0),
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_esign_provider_connections_org_provider
    UNIQUE (org_id, provider_key)
);

CREATE UNIQUE INDEX uq_esign_provider_connections_webhook_token_hash
  ON esign_provider_connections (webhook_token_hash)
  WHERE webhook_token_hash IS NOT NULL;

CREATE TABLE esign_temp_uploads (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  uploaded_by uuid REFERENCES users(id) ON DELETE SET NULL,
  filename text NOT NULL CHECK (btrim(filename) <> '' AND char_length(filename) <= 255),
  content_type text NOT NULL CHECK (content_type = 'application/pdf'),
  size_bytes bigint NOT NULL CHECK (size_bytes > 0),
  sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
  storage_key text NOT NULL,
  scan_status text NOT NULL CHECK (scan_status IN ('clean', 'skipped')),
  expires_at timestamptz NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX idx_esign_temp_uploads_expiry ON esign_temp_uploads (org_id, expires_at);

CREATE TABLE esign_requests (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  -- NO ACTION: the handler refuses to delete a connection that has signature
  -- history, while an org erase that cascades both tables in one statement still
  -- succeeds (RESTRICT would block the tenant cascade).
  connection_id uuid NOT NULL REFERENCES esign_provider_connections(id) ON DELETE NO ACTION,
  provider_key text NOT NULL,
  provider_entry_key text NOT NULL,
  status text NOT NULL DEFAULT 'created'
    CHECK (status IN ('created', 'sent', 'viewed', 'signed', 'declined', 'voided',
                      'expired', 'error', 'submission_uncertain')),
  -- Stable idempotency key for the create/send call: one request, one envelope.
  idempotency_key text NOT NULL CHECK (char_length(idempotency_key) BETWEEN 1 AND 120),
  provider_envelope_id text CHECK (provider_envelope_id IS NULL OR char_length(provider_envelope_id) <= 200),
  snapshot_filename text NOT NULL CHECK (char_length(snapshot_filename) BETWEEN 1 AND 255),
  snapshot_content_type text NOT NULL DEFAULT 'application/pdf'
    CHECK (snapshot_content_type = 'application/pdf'),
  snapshot_sha256 text NOT NULL CHECK (snapshot_sha256 ~ '^[0-9a-f]{64}$'),
  snapshot_size_bytes bigint NOT NULL CHECK (snapshot_size_bytes > 0),
  snapshot_storage_key text NOT NULL,
  source_kind text NOT NULL CHECK (source_kind IN ('document_attachment', 'temp_upload')),
  source_document_id uuid REFERENCES documents(id) ON DELETE SET NULL,
  source_document_attachment_id uuid REFERENCES documents_attachments(id) ON DELETE SET NULL,
  -- No FK: the temp-upload row is consumed (deleted) at snapshot time, while
  -- the request keeps the original upload id for idempotency fingerprinting.
  source_temp_upload_id uuid,
  -- The related records the request was sent from. Soft references: deleting a
  -- quote or contract later never deletes the legal request history.
  client_id uuid REFERENCES clients(id) ON DELETE SET NULL,
  quote_id uuid REFERENCES quotes(id) ON DELETE SET NULL,
  contract_id uuid REFERENCES contracts(id) ON DELETE SET NULL,
  subject text NOT NULL CHECK (char_length(subject) BETWEEN 1 AND 200),
  message text NOT NULL DEFAULT '' CHECK (char_length(message) <= 2000),
  sent_at timestamptz,
  viewed_at timestamptz,
  signed_at timestamptz,
  declined_at timestamptz,
  voided_at timestamptz,
  expired_at timestamptz,
  error_at timestamptz,
  submission_uncertain_at timestamptz,
  voided_by uuid REFERENCES users(id) ON DELETE SET NULL,
  void_reason text CHECK (void_reason IS NULL OR char_length(void_reason) <= 500),
  error_code text CHECK (error_code IS NULL OR char_length(error_code) <= 80),
  error_detail text CHECK (error_detail IS NULL OR char_length(error_detail) <= 2000),
  -- Worker send claim: one attempt claims the request with a conditional UPDATE
  -- and commits before any provider HTTP call, so no row lock is held across
  -- the network. A stale claim expires after five minutes.
  send_claimed_at timestamptz,
  -- Per-attempt identity: completion writes require it so an expired worker
  -- attempt can never clear a newer claim or overwrite its result.
  send_claim_id uuid,
  send_attempts integer NOT NULL DEFAULT 0 CHECK (send_attempts >= 0),
  last_resent_at timestamptz,
  resend_count integer NOT NULL DEFAULT 0 CHECK (resend_count >= 0),
  -- Whether the provider was expected to supply a separate certificate file
  -- for this request, snapshotted at creation from the provider declaration.
  certificate_expected boolean NOT NULL DEFAULT false,
  -- Whether the creation asked to enqueue send immediately; part of the
  -- idempotency fingerprint for replay.
  send_now_requested boolean NOT NULL DEFAULT false,
  -- Connection config_version when the request was created, so uncertain
  -- recovery refuses to reuse the idempotency key against changed creds.
  send_connection_config_version integer,
  -- Last scheduled/worker poll, so reconciliation cycles fairly across more
  -- requests than one batch.
  last_reconciled_at timestamptz,
  created_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_esign_requests_idempotency UNIQUE (org_id, idempotency_key)
);

CREATE UNIQUE INDEX uq_esign_requests_provider_envelope
  ON esign_requests (org_id, provider_key, provider_envelope_id)
  WHERE provider_envelope_id IS NOT NULL;
CREATE INDEX idx_esign_requests_org_recent
  ON esign_requests (org_id, created_at DESC, id DESC);
CREATE INDEX idx_esign_requests_connection
  ON esign_requests (org_id, connection_id, created_at DESC);
CREATE INDEX idx_esign_requests_document
  ON esign_requests (org_id, source_document_id)
  WHERE source_document_id IS NOT NULL;
CREATE INDEX idx_esign_requests_unsettled
  ON esign_requests (org_id, status)
  WHERE status IN ('created', 'sent', 'viewed', 'submission_uncertain');

CREATE TABLE esign_request_recipients (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  request_id uuid NOT NULL REFERENCES esign_requests(id) ON DELETE CASCADE,
  name text NOT NULL CHECK (btrim(name) <> '' AND char_length(name) <= 200),
  email text NOT NULL CHECK (char_length(email) BETWEEN 3 AND 254),
  role text NOT NULL CHECK (role IN ('signer', 'cc')),
  routing_order integer NOT NULL CHECK (routing_order >= 0),
  status text NOT NULL DEFAULT 'pending'
    CHECK (status IN ('pending', 'sent', 'viewed', 'signed', 'declined')),
  sent_at timestamptz,
  viewed_at timestamptz,
  signed_at timestamptz,
  declined_at timestamptz,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_esign_request_recipients_email UNIQUE (org_id, request_id, email)
);

CREATE INDEX idx_esign_request_recipients_request
  ON esign_request_recipients (org_id, request_id, routing_order, id);

CREATE TABLE esign_request_files (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  request_id uuid NOT NULL REFERENCES esign_requests(id) ON DELETE CASCADE,
  kind text NOT NULL CHECK (kind IN ('snapshot', 'signed_pdf', 'certificate')),
  filename text NOT NULL CHECK (char_length(filename) BETWEEN 1 AND 255),
  content_type text NOT NULL CHECK (char_length(content_type) BETWEEN 1 AND 160),
  size_bytes bigint NOT NULL CHECK (size_bytes > 0),
  sha256 text NOT NULL CHECK (sha256 ~ '^[0-9a-f]{64}$'),
  storage_key text NOT NULL,
  uploaded_by uuid REFERENCES users(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_esign_request_files_kind UNIQUE (request_id, kind)
);

CREATE INDEX idx_esign_request_files_storage_key
  ON esign_request_files (org_id, storage_key);
CREATE INDEX idx_esign_request_files_request
  ON esign_request_files (org_id, request_id);

CREATE TABLE esign_request_events (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  request_id uuid NOT NULL REFERENCES esign_requests(id) ON DELETE CASCADE,
  event_type text NOT NULL CHECK (char_length(event_type) BETWEEN 1 AND 80),
  source text NOT NULL CHECK (source IN ('staff', 'webhook', 'reconcile', 'worker')),
  provider_event_id text CHECK (provider_event_id IS NULL OR char_length(provider_event_id) <= 200),
  status text CHECK (status IS NULL OR status IN
    ('created', 'sent', 'viewed', 'signed', 'declined', 'voided', 'expired', 'error',
     'submission_uncertain')),
  conflict boolean NOT NULL DEFAULT false,
  detail jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(detail) = 'object'),
  actor_user_id uuid REFERENCES users(id) ON DELETE SET NULL,
  occurred_at timestamptz NOT NULL DEFAULT now(),
  created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX idx_esign_request_events_request
  ON esign_request_events (org_id, request_id, occurred_at, id);

-- Append-only: an event row can never be updated. A delete is allowed only when
-- the owning request is already gone (tenant/request cascade) or an explicit
-- test reset bypass is set.
CREATE OR REPLACE FUNCTION esign_request_events_append_only() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF TG_OP = 'UPDATE' THEN
    -- The actor_user_id foreign key uses ON DELETE SET NULL; PostgreSQL runs
    -- that action as an UPDATE, so allow exactly that clear while refusing
    -- every other mutation of an event row.
    IF OLD.actor_user_id IS NOT NULL
       AND NEW.actor_user_id IS NULL
       AND NEW.id = OLD.id
       AND NEW.org_id = OLD.org_id
       AND NEW.request_id = OLD.request_id
       AND NEW.event_type = OLD.event_type
       AND NEW.source = OLD.source
       AND NEW.provider_event_id IS NOT DISTINCT FROM OLD.provider_event_id
       AND NEW.status IS NOT DISTINCT FROM OLD.status
       AND NEW.conflict = OLD.conflict
       AND NEW.detail = OLD.detail
       AND NEW.occurred_at = OLD.occurred_at
       AND NEW.created_at = OLD.created_at THEN
      RETURN NEW;
    END IF;
    RAISE EXCEPTION 'esign request events are append-only';
  END IF;
  IF current_setting('app.dev_reset_bypass', true) = 'on'
     OR NOT EXISTS (SELECT 1 FROM esign_requests r WHERE r.id = OLD.request_id) THEN
    RETURN OLD;
  END IF;
  RAISE EXCEPTION 'esign request events are append-only';
END;
$$;

CREATE TRIGGER trg_esign_request_events_append_only
  BEFORE UPDATE OR DELETE ON esign_request_events
  FOR EACH ROW EXECUTE FUNCTION esign_request_events_append_only();

CREATE TABLE esign_webhook_events (
  id uuid PRIMARY KEY,
  org_id uuid NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
  connection_id uuid NOT NULL REFERENCES esign_provider_connections(id) ON DELETE CASCADE,
  provider_event_id text NOT NULL CHECK (char_length(provider_event_id) BETWEEN 1 AND 200),
  envelope_id text CHECK (envelope_id IS NULL OR char_length(envelope_id) <= 200),
  request_id uuid REFERENCES esign_requests(id) ON DELETE SET NULL,
  payload_sha256 text NOT NULL CHECK (payload_sha256 ~ '^[0-9a-f]{64}$'),
  outcome text NOT NULL CHECK (outcome IN
    ('applied', 'duplicate', 'stale', 'conflict', 'unmatched', 'ignored')),
  detail jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(detail) = 'object'),
  received_at timestamptz NOT NULL DEFAULT now(),
  CONSTRAINT uq_esign_webhook_events_event UNIQUE (org_id, connection_id, provider_event_id)
);

CREATE INDEX idx_esign_webhook_events_request
  ON esign_webhook_events (org_id, request_id, received_at DESC);

-- A request's referenced records must belong to the same organization as the
-- request. The foreign keys protect existence; this trigger prevents an org-A
-- row from naming org-B's connection, document, attachment, client, quote or
-- contract even if a caller bypasses the application lookup layer.
CREATE OR REPLACE FUNCTION esign_requests_org_refs() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  -- On UPDATE only re-check references that actually changed (or when the
  -- organization changed). ON DELETE SET NULL actions clear one reference at a
  -- time and may run after the other parent row was already removed during an
  -- org cascade; unchanged references are not revalidated.
  IF (TG_OP = 'INSERT' OR NEW.org_id IS DISTINCT FROM OLD.org_id
      OR NEW.connection_id IS DISTINCT FROM OLD.connection_id)
     AND NOT EXISTS (
       SELECT 1 FROM esign_provider_connections c
        WHERE c.id = NEW.connection_id AND c.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign request connection must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  IF (TG_OP = 'INSERT' OR NEW.org_id IS DISTINCT FROM OLD.org_id
      OR NEW.source_document_id IS DISTINCT FROM OLD.source_document_id)
     AND NEW.source_document_id IS NOT NULL AND NOT EXISTS (
       SELECT 1 FROM documents d
        WHERE d.id = NEW.source_document_id AND d.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign request document must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  IF (TG_OP = 'INSERT' OR NEW.org_id IS DISTINCT FROM OLD.org_id
      OR NEW.source_document_attachment_id IS DISTINCT FROM OLD.source_document_attachment_id)
     AND NEW.source_document_attachment_id IS NOT NULL AND NOT EXISTS (
       SELECT 1 FROM documents_attachments a
        WHERE a.id = NEW.source_document_attachment_id AND a.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign request attachment must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  IF (TG_OP = 'INSERT' OR NEW.org_id IS DISTINCT FROM OLD.org_id
      OR NEW.source_temp_upload_id IS DISTINCT FROM OLD.source_temp_upload_id)
     AND NEW.source_temp_upload_id IS NOT NULL AND NOT EXISTS (
       SELECT 1 FROM esign_temp_uploads u
        WHERE u.id = NEW.source_temp_upload_id AND u.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign request temp upload must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  IF (TG_OP = 'INSERT' OR NEW.org_id IS DISTINCT FROM OLD.org_id
      OR NEW.client_id IS DISTINCT FROM OLD.client_id)
     AND NEW.client_id IS NOT NULL AND NOT EXISTS (
       SELECT 1 FROM clients cl
        WHERE cl.id = NEW.client_id AND cl.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign request client must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  IF (TG_OP = 'INSERT' OR NEW.org_id IS DISTINCT FROM OLD.org_id
      OR NEW.quote_id IS DISTINCT FROM OLD.quote_id)
     AND NEW.quote_id IS NOT NULL AND NOT EXISTS (
       SELECT 1 FROM quotes q
        WHERE q.id = NEW.quote_id AND q.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign request quote must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  IF (TG_OP = 'INSERT' OR NEW.org_id IS DISTINCT FROM OLD.org_id
      OR NEW.contract_id IS DISTINCT FROM OLD.contract_id)
     AND NEW.contract_id IS NOT NULL AND NOT EXISTS (
       SELECT 1 FROM contracts ct
        WHERE ct.id = NEW.contract_id AND ct.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign request contract must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_esign_requests_org_refs
  BEFORE INSERT OR UPDATE ON esign_requests
  FOR EACH ROW EXECUTE FUNCTION esign_requests_org_refs();

CREATE OR REPLACE FUNCTION esign_request_child_org_refs() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM esign_requests r
     WHERE r.id = NEW.request_id AND r.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign request child must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_esign_request_recipients_org_refs
  BEFORE INSERT OR UPDATE OF org_id, request_id ON esign_request_recipients
  FOR EACH ROW EXECUTE FUNCTION esign_request_child_org_refs();
CREATE TRIGGER trg_esign_request_files_org_refs
  BEFORE INSERT OR UPDATE OF org_id, request_id ON esign_request_files
  FOR EACH ROW EXECUTE FUNCTION esign_request_child_org_refs();
CREATE TRIGGER trg_esign_request_events_org_refs
  BEFORE INSERT OR UPDATE OF org_id, request_id ON esign_request_events
  FOR EACH ROW EXECUTE FUNCTION esign_request_child_org_refs();

CREATE OR REPLACE FUNCTION esign_webhook_event_org_refs() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM esign_provider_connections c
     WHERE c.id = NEW.connection_id AND c.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign webhook connection must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  IF NEW.request_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM esign_requests r
     WHERE r.id = NEW.request_id AND r.org_id = NEW.org_id) THEN
    RAISE EXCEPTION 'esign webhook request must belong to the same organization'
      USING ERRCODE = '23514';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_esign_webhook_events_org_refs
  BEFORE INSERT OR UPDATE OF org_id, connection_id, request_id ON esign_webhook_events
  FOR EACH ROW EXECUTE FUNCTION esign_webhook_event_org_refs();

-- Row-level security on every new table.
ALTER TABLE esign_provider_connections ENABLE ROW LEVEL SECURITY;
CREATE POLICY esign_provider_connections_org ON esign_provider_connections
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE esign_temp_uploads ENABLE ROW LEVEL SECURITY;
CREATE POLICY esign_temp_uploads_org ON esign_temp_uploads
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE esign_requests ENABLE ROW LEVEL SECURITY;
CREATE POLICY esign_requests_org ON esign_requests
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE esign_request_recipients ENABLE ROW LEVEL SECURITY;
CREATE POLICY esign_request_recipients_org ON esign_request_recipients
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE esign_request_files ENABLE ROW LEVEL SECURITY;
CREATE POLICY esign_request_files_org ON esign_request_files
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE esign_request_events ENABLE ROW LEVEL SECURITY;
CREATE POLICY esign_request_events_org ON esign_request_events
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

ALTER TABLE esign_webhook_events ENABLE ROW LEVEL SECURITY;
CREATE POLICY esign_webhook_events_org ON esign_webhook_events
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

-- Widening document_links.to_kind additively so a document can link to a quote
-- or contract (esigned documents link to the record they belong to). Existing
-- kinds stay admitted and no row changes.
ALTER TABLE document_links DROP CONSTRAINT document_links_to_kind_check;
ALTER TABLE document_links
  ADD CONSTRAINT document_links_to_kind_check
  CHECK (to_kind IN ('document', 'password', 'client', 'ticket', 'kb_article',
                     'asset', 'secret', 'quote', 'contract'));

COMMENT ON TABLE esign_provider_connections IS
  'One e-signature provider connection per org, pinned to the plugin surface entry that declared it. Sealed write-only credentials, config-version test gate, hashed public webhook token.';
COMMENT ON TABLE esign_requests IS
  'Immutable PDF snapshot and provider envelope for one signature request; monotonic status with an explicit submission_uncertain state for ambiguous creates.';
COMMENT ON TABLE esign_request_recipients IS
  'Ordered signers and copy recipients with monotonic per-recipient status.';
COMMENT ON TABLE esign_request_files IS
  'Objects a signature request owns (snapshot, signed PDF, certificate) on the shared content-addressed attachment key space.';
COMMENT ON TABLE esign_request_events IS
  'Append-only signature request timeline; updates and standalone deletes are refused by trigger.';
COMMENT ON TABLE esign_webhook_events IS
  'Replay fence and audit ledger for public e-signature webhook deliveries; one provider event id per connection.';
COMMENT ON TABLE esign_temp_uploads IS
  'Scanned PDF uploads waiting to be snapshotted into a signature request; TTL expired.';

-- Pre-auth lookup for the public webhook URL: the URL token is a high-entropy
-- capability, its SHA-256 hash selects exactly one connection, and the narrow
-- SECURITY DEFINER function returns only what signature verification needs.
-- The signature check still runs before any event is applied.
CREATE FUNCTION esign_connection_by_webhook_token_hash(p_hash text)
RETURNS TABLE (
  r_id uuid,
  r_org_id uuid,
  r_provider_key text,
  r_provider_entry_key text,
  r_enabled boolean,
  r_sealed_secrets bytea,
  r_config_version integer
)
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = public, pg_temp AS $$
  SELECT id, org_id, provider_key, provider_entry_key, enabled, sealed_secrets, config_version
  FROM esign_provider_connections
  WHERE webhook_token_hash = p_hash
$$;

GRANT EXECUTE ON FUNCTION esign_connection_by_webhook_token_hash(text) TO marula_app;

INSERT INTO event_types (event_type, source, label, description) VALUES
  ('esign.connection_created', 'platform', 'E-sign connection created', 'An e-signature provider connection was created for the org'),
  ('esign.connection_updated', 'platform', 'E-sign connection updated', 'An e-signature provider connection changed settings, credentials or enablement'),
  ('esign.connection_deleted', 'platform', 'E-sign connection deleted', 'An e-signature provider connection was removed'),
  ('esign.connection_tested', 'platform', 'E-sign connection tested', 'An e-signature provider connection test completed'),
  ('esign.webhook_token_rotated', 'platform', 'E-sign webhook token rotated', 'The public webhook URL token for an e-signature connection was rotated'),
  ('esign.request_created', 'platform', 'Signature request created', 'A signature request snapshotted a PDF and recorded its recipients'),
  ('esign.request_state_changed', 'platform', 'Signature request state changed', 'A signature request moved to a new monotonic status'),
  ('esign.request_voided', 'platform', 'Signature request voided', 'An in-flight signature request was voided'),
  ('esign.request_resent', 'platform', 'Signature request resent', 'The provider was asked to resend a signature request'),
  ('esign.signed_copy_stored', 'platform', 'Signed copy stored', 'A fully signed PDF and optional certificate were stored immutably'),
  ('esign.signed_copy_downloaded', 'platform', 'Signed copy downloaded', 'An authenticated caller downloaded a signed copy or certificate')
ON CONFLICT (event_type) DO NOTHING;
