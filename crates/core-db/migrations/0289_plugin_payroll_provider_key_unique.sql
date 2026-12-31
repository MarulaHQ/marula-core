-- One payroll provider key per workspace plugin registration (issue #486).
--
-- A `payroll_provider_connections` row stores only `provider_key`, never the
-- installing plugin's entry key. If two enabled plugin installs declared the
-- same provider key, disabling the one a connection was created under could
-- silently resolve that connection to the other plugin and its mappings.
-- Enforce the provider key as an organization-wide namespace at registration.
--
-- Additive: the `payroll_provider` surface kind is new in 0288, so no existing
-- rows exist for this partial index to reject.

CREATE UNIQUE INDEX uq_plugin_surface_entries_payroll_provider_key
    ON plugin_surface_entries (org_id, (definition->>'id'))
    WHERE surface = 'payroll_provider';

COMMENT ON INDEX uq_plugin_surface_entries_payroll_provider_key IS
    'One enabled or installed plugin surface per organization may declare a '
    'payroll provider key; connections resolve by that key alone.';
