-- Payroll provider plugin surface (issue #486).
--
-- Additive: widen `plugin_surface_entries.surface` so the plugin host can
-- register the `payroll_provider` declarations a `payroll.providers` grant
-- derives from a manifest's `surface_profile.payroll_providers`. Every existing
-- surface value stays admitted and no rows change.
--
-- The Rust parse arm (`core-db/src/plugin_surface.rs::parse_surface`) and this
-- CHECK land together, matching migration 0126: the parse arm runs on READ and
-- would refuse a row the CHECK admitted. The closed capability vocabulary stays
-- in Rust (`PluginCapability::parse`), because `granted_capabilities` is JSONB.

ALTER TABLE plugin_surface_entries
    DROP CONSTRAINT IF EXISTS plugin_surface_entries_surface_check;

ALTER TABLE plugin_surface_entries
    ADD CONSTRAINT plugin_surface_entries_surface_check
    CHECK (surface IN
        ('widget', 'automation_action', 'report_render', 'field_validator',
         'automation_trigger', 'read', 'payroll_provider'));

COMMENT ON COLUMN plugin_surface_entries.surface IS
    'widget/report_render/field_validator are wasm-only (ADR 0017 §3, UI coherence); '
    'automation_action/automation_trigger/read are executor kinds a connector may '
    'contribute under the matching install grant; payroll_provider is a wasm payroll '
    'provider declaration derived under the payroll.providers grant.';
