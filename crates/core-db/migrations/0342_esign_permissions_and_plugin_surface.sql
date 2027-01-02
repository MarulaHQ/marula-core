-- E-signature provider plugin surface and permissions (issue #406).
--
-- Additive: widen `plugin_surface_entries.surface` so the plugin host can
-- register the `esign_provider` declarations an `esign.providers` grant
-- derives from a manifest's `surface_profile.esign_providers`, make the
-- provider key an organization-wide namespace for the new surface, and
-- backfill the new `esign:read` / `esign:manage` permission pair onto the
-- shipped Owner and Admin presets. Every existing surface value and role row
-- stays admitted; no rows are removed.
--
-- The Rust parse arm (`core-db/src/plugin_surface.rs::parse_surface`) and this
-- CHECK land together, matching migrations 0126 and 0290.

ALTER TABLE plugin_surface_entries
    DROP CONSTRAINT IF EXISTS plugin_surface_entries_surface_check;

ALTER TABLE plugin_surface_entries
    ADD CONSTRAINT plugin_surface_entries_surface_check
    CHECK (surface IN
        ('widget', 'automation_action', 'report_render', 'field_validator',
         'automation_trigger', 'read', 'payroll_provider', 'esign_provider'));

COMMENT ON COLUMN plugin_surface_entries.surface IS
    'widget/report_render/field_validator are wasm-only (ADR 0017 §3, UI coherence); '
    'automation_action/automation_trigger/read are executor kinds a connector may '
    'contribute under the matching install grant; payroll_provider is a wasm payroll '
    'provider declaration derived under the payroll.providers grant; esign_provider is '
    'a wasm e-signature provider declaration derived under the esign.providers grant.';

-- One e-signature provider key per organization registration. A connection pins
-- to the surface entry key that created it, and this index keeps two installs
-- from declaring the same public provider key at once.
CREATE UNIQUE INDEX uq_plugin_surface_entries_esign_provider_key
    ON plugin_surface_entries (org_id, (definition->>'id'))
    WHERE surface = 'esign_provider';

COMMENT ON INDEX uq_plugin_surface_entries_esign_provider_key IS
    'One enabled or installed plugin surface per organization may declare an '
    'esign provider key; the provider catalogue resolves by that key alone.';

-- Backfill the new e-signature permission pair onto the shipped Owner and Admin
-- preset rows. No other preset is widened, and custom roles are untouched.
DO $presets$
DECLARE
  org record;
  grant_json jsonb;
BEGIN
  FOR org IN SELECT id FROM orgs LOOP
    FOREACH grant_json IN ARRAY ARRAY[
      '"esign:read"'::jsonb,
      '"esign:manage"'::jsonb
    ]
    LOOP
      UPDATE roles r
        SET permissions = r.permissions || grant_json
        WHERE r.org_id = org.id
          AND r.builtin IN ('owner', 'admin')
          AND NOT (r.permissions @> grant_json);
    END LOOP;
  END LOOP;
END
$presets$;
