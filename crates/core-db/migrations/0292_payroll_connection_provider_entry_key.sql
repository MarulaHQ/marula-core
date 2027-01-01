-- Pin a plugin-backed payroll connection to the plugin surface entry that
-- created it (issue #486).
--
-- A connection stores `provider_key`, which is also the provider's public key.
-- Without the originating surface entry, removing plugin A's grant (or
-- uninstalling A) and registering plugin B under the same key would let A's
-- existing connection resolve to B with A's mappings and settings. The entry
-- key is `plugin.<slug>.<provider-id>`; NULL for built-in providers.
--
-- Additive: existing rows (built-in providers only) stay NULL.

ALTER TABLE payroll_provider_connections
    ADD COLUMN provider_entry_key text;

ALTER TABLE payroll_provider_connections
    ADD CONSTRAINT payroll_provider_connections_provider_entry_key_shape
    CHECK (provider_entry_key IS NULL
           OR provider_entry_key ~ '^plugin\.[a-z0-9_-]+\.[a-z][a-z0-9_]{0,63}$');

COMMENT ON COLUMN payroll_provider_connections.provider_entry_key IS
    'Plugin surface entry key that owns this connection; NULL for built-in providers. Resolution requires this exact entry.';
