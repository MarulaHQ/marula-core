-- Wave 66: let the plugin signing-key trust store hold ML-DSA-65 public
-- keys beside the existing bare 64-hex Ed25519 keys. The distribution
-- verifier already understands `mldsa65:<3904 hex>` entries; without this
-- constraint update an operator could not register one in
-- `plugin_signing_keys`, and the server would never receive the post-quantum
-- trust anchor through the database registry.
--
-- Existing Ed25519 rows are unchanged and continue to satisfy the check.
SET LOCAL lock_timeout = '5s';
ALTER TABLE plugin_signing_keys
  DROP CONSTRAINT IF EXISTS plugin_signing_keys_public_key_check;

ALTER TABLE plugin_signing_keys
  ADD CONSTRAINT plugin_signing_keys_public_key_check
  CHECK (
    public_key ~ '^[0-9a-f]{64}$'
    OR (
      length(public_key) = 3912
      AND left(public_key, 8) = 'mldsa65:'
      AND substr(public_key, 9) ~ '^[0-9a-f]+$'
    )
  );

COMMENT ON COLUMN plugin_signing_keys.public_key IS
  'Verification-only public key: bare 64 lowercase hex chars for Ed25519, '
  'or mldsa65:<3904 lowercase hex> for ML-DSA-65. Private keys never live here.';
