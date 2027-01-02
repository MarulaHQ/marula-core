//! E-signature provider plugin bridge and bundled Dropbox Sign registration
//! (issue #406).
//!
//! Purpose: turn a plugin-declared `esign_providers` surface into an
//! [`core_esign::EsignProvider`] on the #406 seam, and make the first-party
//! Dropbox Sign plugin usable in Core without a marketplace install while
//! still going through the real plugin install/pin/artifact-store lifecycle.
//!
//! Security boundary:
//!   * the guest never receives a credential. The connection's sealed map is
//!     opened in the parent, each declared secret is re-sealed under a
//!     per-invocation AAD, and the parent transport (or `hmac_verify`) presents
//!     it; the worker and guest see only sealed bytes they have no key for;
//!   * document bytes never cross guest or worker memory: create binds the
//!     snapshot to an input slot (`http_upload`) and downloads stream into
//!     minted output slots (`http_download`);
//!   * a connection pins to the exact surface entry that created it, so
//!     removing the grant or another plugin reusing the key cannot redirect an
//!     existing connection.

use crate::error::{ApiError, ApiResult};
use crate::org_tx::OrgTx;
use crate::state::AppState;
use core_db::esign::{EsignConnectionRow, EsignWebhookConnectionRow};
use core_db::plugin_surface::{self, SurfaceEntryRow};
use core_domain::entities::plugins::{
    PluginCapability, PluginCatalogEntry, PluginInstall, PluginInstallStatus, PluginManifestV2,
    PluginVersion, SurfaceCredentialInjection, SurfaceEsignProvider, SurfaceEsignSecret,
    PLUGIN_RUNTIME_INTERFACE_VERSION,
};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::events;
use core_esign::provider::ProviderCapabilities;
use core_esign::{
    ConnectionTestResult, CreateEnvelopeRequest, CreatedEnvelope, EnvelopeStatus, EsignProvider,
    ProviderError, ProviderEvent, RecipientInput, RecipientStatus, RecipientUpdate, SignedCopy,
    WebhookHeaders, WebhookParseResult,
};
use plugin_host::egress::CredentialInjection;
use plugin_host::invocation::{InvocationContext, InvocationCredential};
use plugin_host::surface::SurfaceKind;
use serde_json::{json, Map, Value};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

/// The first-party Dropbox Sign plugin's stable catalog slug (matches
/// plugin-kit output for `name: "Dropbox Sign"`).
pub const BUNDLED_DROPBOX_SLUG: &str = "dropbox-sign";
/// The provider key stored on Dropbox Sign connections.
pub const BUNDLED_DROPBOX_PROVIDER_KEY: &str = "dropbox_sign";
/// The bundled plugin version.
pub const BUNDLED_DROPBOX_VERSION: &str = "1.0.0";
/// Pinned SHA-256 of `plugins/wasm/dropbox-sign/plugin.wasm`.
pub const BUNDLED_DROPBOX_MODULE_SHA256: &str =
    "99c8fd756a76a4e3e44d238694e17999c67e01ecf61d69507b6e5018f0e71598";

const BUNDLED_CATALOG_ID: u128 = 0x0406_0000_0000_7000_8000_0000_0000_0001;
const BUNDLED_VERSION_ID: u128 = 0x0406_0000_0000_7000_8000_0000_0000_0002;

const BUNDLED_DROPBOX_MANIFEST_JSON: &str =
    include_str!("../../../../plugins/wasm/dropbox-sign/manifest.json");
const BUNDLED_DROPBOX_MODULE: &[u8] =
    include_bytes!("../../../../plugins/wasm/dropbox-sign/plugin.wasm");

/// Whether `slug` is reserved for a plugin compiled into the Core release.
pub fn is_reserved_bundled_slug(slug: &str) -> bool {
    slug == BUNDLED_DROPBOX_SLUG
}

/// The AAD-bound coordinates for a connection's sealed secret document.
pub fn connection_aad(org_id: Uuid, connection_id: Uuid, provider_key: &str) -> Vec<u8> {
    format!("esign_connection:{org_id}:{connection_id}:{provider_key}").into_bytes()
}

fn secret_invocation_aad(
    org_id: Uuid,
    connection_id: Uuid,
    profile: &str,
    secret_field: &str,
) -> Vec<u8> {
    format!("esign_invocation:{org_id}:{connection_id}:{profile}:{secret_field}").into_bytes()
}

/// A catalogue descriptor for one plugin-declared e-signature provider.
#[derive(Debug, Clone)]
pub struct EsignProviderDescriptor {
    pub key: String,
    pub display_name: String,
    pub description: String,
    pub setup_guidance: String,
    pub provider_boundary: String,
    pub secret_fields: Vec<SurfaceEsignSecret>,
    pub supports_connection_test: bool,
    pub supports_webhook: bool,
    pub supports_certificate: bool,
    pub webhook_secret_field: Option<String>,
    pub bundled: bool,
    pub plugin_entry_key: String,
}

impl EsignProviderDescriptor {
    fn from_declaration(
        declaration: &SurfaceEsignProvider,
        entry_key: String,
        bundled: bool,
    ) -> Self {
        Self {
            key: declaration.id.clone(),
            display_name: declaration.display_name.clone(),
            description: declaration.description.clone(),
            setup_guidance: declaration.setup_guidance.clone(),
            provider_boundary: declaration.provider_boundary.clone(),
            secret_fields: declaration.secret_fields.clone(),
            supports_connection_test: declaration.supports_connection_test,
            supports_webhook: declaration.supports_webhook,
            supports_certificate: declaration.supports_certificate,
            webhook_secret_field: declaration.webhook_secret_field.clone(),
            bundled,
            plugin_entry_key: entry_key,
        }
    }

    /// The verify-only webhook secret field, when webhooks are declared.
    pub fn webhook_secret(&self) -> Option<&SurfaceEsignSecret> {
        let name = self.webhook_secret_field.as_deref()?;
        self.secret_fields
            .iter()
            .find(|field| field.name == name && field.injection.is_none())
    }
}

fn descriptor_from_manifest(
    manifest: &PluginManifestV2,
    bundled: bool,
) -> Option<EsignProviderDescriptor> {
    let slug = if bundled { BUNDLED_DROPBOX_SLUG } else { "" };
    let declaration = manifest
        .surface_profile
        .as_ref()?
        .esign_providers
        .iter()
        .find(|p| !bundled || p.id == BUNDLED_DROPBOX_PROVIDER_KEY)?;
    let entry_key = if bundled {
        format!("plugin.{slug}.{}", declaration.id)
    } else {
        return None;
    };
    Some(EsignProviderDescriptor::from_declaration(
        declaration,
        entry_key,
        bundled,
    ))
}

pub(crate) fn descriptor_from_entry(entry: &SurfaceEntryRow) -> Option<EsignProviderDescriptor> {
    if entry.surface != "esign_provider" {
        return None;
    }
    let declaration: SurfaceEsignProvider =
        serde_json::from_value(entry.definition.clone()).ok()?;
    // The entry key must carry this declaration's id; a hand-edited definition
    // that disagrees cannot silently stand in for another provider key.
    let expected = format!(
        "plugin.{}.{}",
        entry.entry_key.split('.').nth(1)?,
        declaration.id
    );
    if entry.entry_key != expected {
        return None;
    }
    Some(EsignProviderDescriptor::from_declaration(
        &declaration,
        entry.entry_key.clone(),
        entry.entry_key.starts_with("plugin.dropbox-sign."),
    ))
}

/// Parses and validates the bundled Dropbox Sign manifest.
pub fn bundled_dropbox_manifest() -> ApiResult<PluginManifestV2> {
    let manifest: PluginManifestV2 =
        serde_json::from_str(BUNDLED_DROPBOX_MANIFEST_JSON).map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("bundled Dropbox Sign manifest parse: {e}"))
        })?;
    manifest.validate().map_err(|e| {
        ApiError::Internal(anyhow::anyhow!(
            "bundled Dropbox Sign manifest invalid: {e}"
        ))
    })?;
    if manifest.version != BUNDLED_DROPBOX_VERSION
        || !manifest
            .capabilities
            .iter()
            .any(|c| c == PluginCapability::EsignProviders.as_str())
    {
        return Err(ApiError::Internal(anyhow::anyhow!(
            "bundled Dropbox Sign manifest version or capability drifted"
        )));
    }
    Ok(manifest)
}

fn verify_bundled_module() -> ApiResult<&'static [u8]> {
    let digest = core_payroll::artifact_sha256(BUNDLED_DROPBOX_MODULE);
    if digest != BUNDLED_DROPBOX_MODULE_SHA256 {
        return Err(ApiError::Internal(anyhow::anyhow!(
            "bundled Dropbox Sign plugin module digest mismatch: compiled bytes hash to {digest}, pin is {BUNDLED_DROPBOX_MODULE_SHA256}"
        )));
    }
    Ok(BUNDLED_DROPBOX_MODULE)
}

/// The full provider catalogue: enabled plugin declarations plus the bundled
/// Dropbox Sign declaration when its install is not provisioned yet or is
/// enabled with the grant.
pub async fn provider_catalog(
    state: &AppState,
    tx: &mut PgConnection,
    org_id: Uuid,
) -> ApiResult<Vec<EsignProviderDescriptor>> {
    let _ = state;
    let mut out: Vec<EsignProviderDescriptor> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for entry in plugin_surface::list_entries(&mut *tx, org_id, "esign_provider").await? {
        if let Some(descriptor) = descriptor_from_entry(&entry) {
            if !seen.contains(&descriptor.key) {
                seen.push(descriptor.key.clone());
                out.push(descriptor);
            }
        }
    }
    let manifest = bundled_dropbox_manifest()?;
    if let Some(compiled) = descriptor_from_manifest(&manifest, true) {
        if !seen.contains(&compiled.key) {
            let installs = core_db::plugins::list_installs(&mut *tx, org_id).await?;
            let existing = installs.iter().find(|i| i.slug == BUNDLED_DROPBOX_SLUG);
            let bundled = match existing {
                None => Some(compiled),
                Some(install)
                    if install.status == PluginInstallStatus::Enabled
                        && install.revoked_at.is_none()
                        && install
                            .granted_capabilities
                            .iter()
                            .any(|c| c == PluginCapability::EsignProviders.as_str()) =>
                {
                    match core_db::plugins::get_version(
                        &mut *tx,
                        install.catalog_id,
                        &install.version,
                    )
                    .await
                    {
                        Ok(pinned) => descriptor_from_manifest(&pinned.manifest, true),
                        Err(core_db::DbError::NotFound) => None,
                        Err(error) => return Err(error.into()),
                    }
                }
                Some(_) => None,
            };
            if let Some(bundled) = bundled {
                if !seen.contains(&bundled.key) {
                    out.push(bundled);
                }
            }
        }
    }
    Ok(out)
}

pub async fn find_descriptor(
    state: &AppState,
    tx: &mut PgConnection,
    org_id: Uuid,
    key: &str,
) -> ApiResult<Option<EsignProviderDescriptor>> {
    Ok(provider_catalog(state, tx, org_id)
        .await?
        .into_iter()
        .find(|d| d.key == key))
}

/// Resolves the descriptor pinned to an existing connection: only the exact
/// plugin surface entry that created it may serve it.
pub async fn descriptor_for_connection(
    tx: &mut PgConnection,
    org_id: Uuid,
    connection: &EsignConnectionRow,
) -> ApiResult<Option<EsignProviderDescriptor>> {
    let entries = plugin_surface::list_entries(&mut *tx, org_id, "esign_provider").await?;
    Ok(entries
        .iter()
        .filter(|entry| entry.entry_key == connection.provider_entry_key)
        .filter_map(descriptor_from_entry)
        .find(|descriptor| descriptor.key == connection.provider_key))
}

fn map_surface_sync_error(error: core_db::DbError) -> ApiError {
    match error {
        core_db::DbError::Conflict(message) => ApiError::Conflict(message),
        other => ApiError::Internal(anyhow::anyhow!(other.to_string())),
    }
}

fn audit_event(
    org_id: Uuid,
    actor: Actor,
    action: &str,
    entity_type: &str,
    entity_id: &str,
    detail: Value,
) -> AuditEvent {
    AuditEvent {
        id: Uuid::now_v7(),
        org_id,
        actor,
        action: action.to_string(),
        entity_type: Some(entity_type.to_string()),
        entity_id: Some(entity_id.to_string()),
        detail,
        ip: None,
        occurred_at: chrono::Utc::now(),
    }
}

async fn ensure_bundled_catalog_owned(entry: &PluginCatalogEntry) -> ApiResult<()> {
    if entry.origin_org_id.is_some() {
        return Err(ApiError::Conflict(
            "the bundled Dropbox Sign catalog slug is reserved for the Core release; a workspace-owned catalog entry cannot provide it"
                .into(),
        ));
    }
    Ok(())
}

/// Provisions the bundled Dropbox Sign plugin for a workspace on first
/// connection, through the same content-addressed artifact store, pinned
/// digest and install lifecycle every plugin uses.
pub async fn ensure_bundled_dropbox_install(
    state: &AppState,
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor: &Actor,
    staff_id: Option<Uuid>,
) -> ApiResult<()> {
    let manifest = bundled_dropbox_manifest()?;
    let module_bytes = verify_bundled_module()?;
    let digest = core_payroll::artifact_sha256(module_bytes);
    plugin_host::lifecycle::admit_module(&*state.store, org_id, module_bytes, &digest)
        .await
        .map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "admitting bundled Dropbox Sign module failed ({}): {e}",
                e.as_str()
            ))
        })?;

    let entry_key = format!("plugin.{BUNDLED_DROPBOX_SLUG}.{BUNDLED_DROPBOX_PROVIDER_KEY}");
    let installs = core_db::plugins::list_installs(&mut ctx.tx, org_id).await?;
    if let Some(existing) = installs
        .into_iter()
        .find(|i| i.slug == BUNDLED_DROPBOX_SLUG)
    {
        let catalog_entry = core_db::plugins::get_catalog_entry(&mut ctx.tx, BUNDLED_DROPBOX_SLUG)
            .await
            .map_err(|e| match e.normalized() {
                core_db::DbError::NotFound => ApiError::Conflict(
                    "the bundled Dropbox Sign catalog entry is missing for the install".into(),
                ),
                other => other.into(),
            })?;
        if catalog_entry.revoked_at.is_some() {
            return Err(ApiError::Conflict(
                "the bundled Dropbox Sign catalog entry is revoked".into(),
            ));
        }
        ensure_bundled_catalog_owned(&catalog_entry).await?;
        if existing.revoked_at.is_some() || existing.status == PluginInstallStatus::Revoked {
            return Err(ApiError::Conflict(
                "the bundled Dropbox Sign install is revoked; an admin must restore it in Settings → Plugins"
                    .into(),
            ));
        }
        if existing.status != PluginInstallStatus::Enabled {
            return Err(ApiError::Conflict(
                "the bundled Dropbox Sign install is disabled; enable it in Settings → Plugins before creating a Dropbox Sign connection"
                    .into(),
            ));
        }
        if !existing
            .granted_capabilities
            .iter()
            .any(|c| c == PluginCapability::EsignProviders.as_str())
        {
            return Err(ApiError::Conflict(
                "the bundled Dropbox Sign install is missing the esign.providers grant; grant it in Settings → Plugins"
                    .into(),
            ));
        }
        let pinned =
            core_db::plugins::get_version(&mut ctx.tx, existing.catalog_id, &existing.version)
                .await
                .map_err(|e| match e.normalized() {
                    core_db::DbError::NotFound => ApiError::Conflict(format!(
                        "the bundled Dropbox Sign install pins version {:?}, which is missing from the catalog",
                        existing.version
                    )),
                    other => other.into(),
                })?;
        if pinned.module_digest != existing.module_digest {
            return Err(ApiError::Conflict(
                "the bundled Dropbox Sign install module digest does not match its pinned catalog version"
                    .into(),
            ));
        }
        if pinned.version == BUNDLED_DROPBOX_VERSION
            && serde_json::to_value(&pinned.manifest)
                .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?
                != serde_json::to_value(&manifest)
                    .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?
        {
            return Err(ApiError::Conflict(
                "the bundled Dropbox Sign catalog version pins a different manifest than this Core release; an operator must reconcile the catalog entry"
                    .into(),
            ));
        }
        if descriptor_from_manifest(&pinned.manifest, true).is_none() {
            return Err(ApiError::Conflict(format!(
                "the bundled Dropbox Sign install pins version {:?}, which does not declare the Dropbox Sign provider",
                existing.version
            )));
        }
        plugin_host::surface::sync_install_surface(&mut ctx.tx, &existing, &pinned.manifest)
            .await
            .map_err(map_surface_sync_error)?;
        plugin_surface::get_entry_by_key(&mut *ctx.tx, org_id, "esign_provider", &entry_key)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(format!(
                    "the bundled Dropbox Sign install pin {:?} does not provide the Dropbox Sign esign provider entry",
                    existing.version
                ))
            })?;
        return Ok(());
    }

    let now = chrono::Utc::now();
    let existing_entry =
        match core_db::plugins::get_catalog_entry(&mut ctx.tx, BUNDLED_DROPBOX_SLUG)
            .await
            .map_err(|e| e.normalized())
        {
            Ok(entry) => Some(entry),
            Err(core_db::DbError::NotFound) => None,
            Err(error) => return Err(error.into()),
        };
    let entry = match existing_entry {
        Some(entry) => {
            if entry.revoked_at.is_some() {
                return Err(ApiError::Conflict(
                    "the bundled Dropbox Sign catalog entry is revoked".into(),
                ));
            }
            ensure_bundled_catalog_owned(&entry).await?;
            entry
        }
        None => {
            let entry = PluginCatalogEntry {
                id: Uuid::from_u128(BUNDLED_CATALOG_ID),
                slug: BUNDLED_DROPBOX_SLUG.to_string(),
                name: manifest.name.clone(),
                description: manifest.description.clone(),
                publisher: "Marula".into(),
                origin_org_id: None,
                latest_version: Some(BUNDLED_DROPBOX_VERSION.to_string()),
                interface_version: PLUGIN_RUNTIME_INTERFACE_VERSION,
                revoked_at: None,
                revoked_reason: None,
                created_at: now,
                updated_at: now,
            };
            let version = PluginVersion {
                id: Uuid::from_u128(BUNDLED_VERSION_ID),
                catalog_id: entry.id,
                version: BUNDLED_DROPBOX_VERSION.to_string(),
                manifest: manifest.clone(),
                module_digest: digest.clone(),
                created_at: now,
            };
            core_db::plugins::ensure_catalog_entry_with_version(
                &mut ctx.tx,
                &entry,
                &version,
                false,
            )
            .await?;
            let stored = core_db::plugins::get_catalog_entry(&mut ctx.tx, BUNDLED_DROPBOX_SLUG)
                .await
                .map_err(|e| e.normalized())?;
            ensure_bundled_catalog_owned(&stored).await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &audit_event(
                    org_id,
                    actor.clone(),
                    "plugin.catalog_entry_created",
                    "plugin_catalog_entry",
                    &stored.id.to_string(),
                    json!({
                        "slug": BUNDLED_DROPBOX_SLUG,
                        "version": BUNDLED_DROPBOX_VERSION,
                        "publisher": "Marula",
                        "trust": "core_bundled_sha256_pin",
                        "module_digest": digest,
                        "capabilities": manifest.capabilities,
                    }),
                ),
            )
            .await?;
            stored
        }
    };

    let existing_version =
        match core_db::plugins::get_version(&mut ctx.tx, entry.id, BUNDLED_DROPBOX_VERSION)
            .await
            .map_err(|e| e.normalized())
        {
            Ok(existing) => Some(existing),
            Err(core_db::DbError::NotFound) => None,
            Err(error) => return Err(error.into()),
        };
    if existing_version.is_none() {
        let version = PluginVersion {
            id: Uuid::now_v7(),
            catalog_id: entry.id,
            version: BUNDLED_DROPBOX_VERSION.to_string(),
            manifest: manifest.clone(),
            module_digest: digest.clone(),
            created_at: now,
        };
        core_db::plugins::ensure_catalog_entry_with_version(&mut ctx.tx, &entry, &version, false)
            .await?;
    }
    let pinned = core_db::plugins::get_version(&mut ctx.tx, entry.id, BUNDLED_DROPBOX_VERSION)
        .await
        .map_err(|e| match e.normalized() {
            core_db::DbError::NotFound => ApiError::Conflict(
                "the bundled Dropbox Sign catalog version is missing after provisioning".into(),
            ),
            other => other.into(),
        })?;
    if pinned.module_digest != digest {
        return Err(ApiError::Conflict(
            "the bundled Dropbox Sign catalog version pins a different module digest; an operator must reconcile the catalog entry".into(),
        ));
    }
    if serde_json::to_value(&pinned.manifest).map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?
        != serde_json::to_value(&manifest).map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?
    {
        return Err(ApiError::Conflict(
            "the bundled Dropbox Sign catalog version pins a different manifest than this Core release".into(),
        ));
    }

    let granted = vec![PluginCapability::EsignProviders.as_str().to_string()];
    let disabled = PluginInstall {
        id: Uuid::now_v7(),
        org_id,
        catalog_id: entry.id,
        slug: BUNDLED_DROPBOX_SLUG.to_string(),
        version: BUNDLED_DROPBOX_VERSION.to_string(),
        module_digest: digest.clone(),
        status: PluginInstallStatus::Disabled,
        granted_capabilities: granted.clone(),
        installed_by: staff_id,
        installed_at: now,
        updated_at: now,
        revoked_at: None,
        revoked_by: None,
        revoked_reason: None,
        previous_version: None,
        previous_module_digest: None,
        previous_capabilities: Vec::new(),
    };
    core_db::plugins::create_install(&mut ctx.tx, &disabled).await?;
    core_db::plugins::update_install(
        &mut ctx.tx,
        org_id,
        disabled.id,
        Some(PluginInstallStatus::Enabled),
        None,
        None,
    )
    .await?;
    let mut enabled = disabled.clone();
    enabled.status = PluginInstallStatus::Enabled;
    enabled.updated_at = now;
    plugin_host::surface::sync_install_surface(&mut ctx.tx, &enabled, &manifest)
        .await
        .map_err(map_surface_sync_error)?;
    plugin_surface::get_entry_by_key(&mut *ctx.tx, org_id, "esign_provider", &entry_key)
        .await?
        .ok_or_else(|| {
            ApiError::Conflict(
                "the bundled Dropbox Sign install did not derive the esign provider entry".into(),
            )
        })?;
    core_db::audit::insert(
        &mut *ctx.tx,
        &audit_event(
            org_id,
            actor.clone(),
            "plugin.installed",
            "plugin_install",
            &enabled.id.to_string(),
            json!({
                "slug": BUNDLED_DROPBOX_SLUG,
                "version": BUNDLED_DROPBOX_VERSION,
                "granted_capabilities": granted,
                "status": "enabled",
                "bundled": true,
                "module_digest": digest,
            }),
        ),
    )
    .await?;
    ctx.emit(
        events::types::PLUGIN_INSTALLED,
        "plugin_install",
        Some(enabled.id.to_string().as_str()),
        &serde_json::to_value(events::PluginInstalled {
            install_id: enabled.id,
            catalog_id: enabled.catalog_id,
            slug: enabled.slug.clone(),
            version: enabled.version.clone(),
            granted_capabilities: granted,
            installed_at: now,
        })
        .unwrap_or(Value::Null),
    )
    .await?;
    Ok(())
}

// --- the EsignProvider bridge -------------------------------------------------

/// A [`core_esign::EsignProvider`] backed by an enabled, granted plugin
/// surface entry.
pub struct PluginEsignProvider {
    state: AppState,
    org_id: Uuid,
    connection: EsignConnectionRow,
    descriptor: EsignProviderDescriptor,
}

impl PluginEsignProvider {
    pub fn new(
        state: AppState,
        org_id: Uuid,
        connection: EsignConnectionRow,
        descriptor: EsignProviderDescriptor,
    ) -> Arc<Self> {
        Arc::new(Self {
            state,
            org_id,
            connection,
            descriptor,
        })
    }

    /// Opens the stored sealed map (parent process only; fail closed). A
    /// re-keyed or malformed document is `SecretsUnreadable`, never an empty
    /// map that would downgrade the provider to anonymous.
    fn sealed_map(&self) -> Result<BTreeMap<String, String>, ProviderError> {
        let Some(sealed) = self.connection.sealed_secrets.as_deref() else {
            return Err(ProviderError::SecretsUnreadable {
                detail: "no credentials are stored for this connection".into(),
            });
        };
        let aad = connection_aad(
            self.org_id,
            self.connection.id,
            &self.connection.provider_key,
        );
        let plain = crate::crypto::open_with_aad(&self.state.config.secret_key, sealed, &aad)
            .map_err(|_| ProviderError::SecretsUnreadable {
                detail: "stored credentials could not be opened; re-enter them in Settings → E-signature".into(),
            })?;
        serde_json::from_slice::<BTreeMap<String, String>>(&plain).map_err(|_| {
            ProviderError::SecretsUnreadable {
                detail: "stored credentials have an unreadable shape".into(),
            }
        })
    }

    /// Builds the parent-side invocation context: sealed invocation credentials
    /// for every declared field, the optional input slot, and minted outputs.
    fn build_context(
        &self,
        input: Option<(String, Vec<u8>)>,
        outputs: &[String],
    ) -> Result<InvocationContext, ProviderError> {
        let map = self.sealed_map()?;
        let mut context = InvocationContext::new();
        for field in &self.descriptor.secret_fields {
            let Some(value) = map.get(&field.name) else {
                if field.required {
                    return Err(ProviderError::SecretsUnreadable {
                        detail: format!(
                            "required credential field {:?} is missing from the connection",
                            field.name
                        ),
                    });
                }
                continue;
            };
            if value.is_empty() {
                if field.required {
                    return Err(ProviderError::SecretsUnreadable {
                        detail: format!("required credential field {:?} is empty", field.name),
                    });
                }
                continue;
            }
            let aad =
                secret_invocation_aad(self.org_id, self.connection.id, &field.profile, &field.name);
            let sealed =
                crate::crypto::seal_with_aad(&self.state.config.secret_key, value.as_bytes(), &aad)
                    .map_err(|_| ProviderError::SecretsUnreadable {
                        detail: "could not prepare an invocation credential".into(),
                    })?;
            let injection = field.injection.map(|injection| match injection {
                SurfaceCredentialInjection::Raw => CredentialInjection::Raw,
                SurfaceCredentialInjection::Bearer => CredentialInjection::Bearer,
                SurfaceCredentialInjection::Basic => CredentialInjection::Basic,
            });
            context
                .add_credential(InvocationCredential {
                    profile: field.profile.clone(),
                    secret_field: field.name.clone(),
                    injection,
                    header_name: field.header_name.clone(),
                    aad,
                    sealed,
                })
                .map_err(|detail| ProviderError::Configuration { detail })?;
        }
        if let Some((slot, bytes)) = input {
            context
                .slots
                .bind_input(slot, bytes)
                .map_err(|detail| ProviderError::DocumentRejected { detail })?;
        }
        for slot in outputs {
            context
                .slots
                .mint_output(slot.clone())
                .map_err(|detail| ProviderError::Configuration { detail })?;
        }
        Ok(context)
    }

    fn request_params(
        &self,
        method: &str,
        extra: Map<String, Value>,
    ) -> Result<Value, ProviderError> {
        let mut root = Map::new();
        root.insert("method".into(), Value::String(method.to_string()));
        root.insert(
            "provider".into(),
            json!({
                "key": self.descriptor.key,
                "display_name": self.descriptor.display_name,
            }),
        );
        root.insert(
            "context".into(),
            json!({
                "connection_id": self.connection.id.to_string(),
                "base_url": self.connection.base_url,
                "settings": self.connection.settings,
            }),
        );
        for (key, value) in extra {
            root.insert(key, value);
        }
        let params = Value::Object(root);
        let serialized = serde_json::to_vec(&params).map_err(|e| ProviderError::Configuration {
            detail: format!("could not serialize provider request: {e}"),
        })?;
        if serialized.len() > plugin_host::abi::MAX_INPUT_BYTES {
            return Err(ProviderError::Configuration {
                detail: format!(
                    "provider request is {} bytes, above the plugin input limit of {} bytes",
                    serialized.len(),
                    plugin_host::abi::MAX_INPUT_BYTES
                ),
            });
        }
        Ok(params)
    }

    async fn invoke_method(
        &self,
        method: &str,
        extra: Map<String, Value>,
        mut context: InvocationContext,
    ) -> Result<(Value, InvocationContext), ProviderError> {
        let params = self.request_params(method, extra)?;
        let ambiguous_create = |detail: String| ProviderError::Timeout {
            detail,
            ambiguous: true,
        };
        let is_create = method == "create_envelope";
        let mut tx = self
            .state
            .pool
            .begin()
            .await
            .map_err(|error| ProviderError::Unavailable {
                detail: format!("e-sign plugin transaction could not start: {error}"),
            })?;
        core_db::set_org(&mut tx, self.org_id)
            .await
            .map_err(|error| ProviderError::Unavailable {
                detail: format!("e-sign plugin scope could not be set: {error}"),
            })?;
        let mut egress =
            crate::plugin_http::ParentEgress::new(self.state.config.secret_key.clone());
        let call = plugin_host::exec::SurfaceCall {
            org_id: self.org_id,
            entry_key: &self.descriptor.plugin_entry_key,
            surface: SurfaceKind::EsignProvider,
            params: &params,
            ticket_id: None,
        };
        let outcome = match plugin_host::exec::invoke_surface_with_context(
            &mut tx,
            &self.state.pool,
            self.state.store.as_ref(),
            &self.state.plugin_pool,
            &mut egress,
            &mut context,
            &call,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ = tx.rollback().await;
                let detail = format!("e-sign plugin invocation failed: {error}");
                // For a create the provider call may have completed before the
                // invocation failed; report it as ambiguous so the send path
                // records submission_uncertain instead of retrying create.
                return Err(if is_create {
                    ambiguous_create(detail)
                } else {
                    ProviderError::Unavailable { detail }
                });
            }
        };
        // Persist the plugin audit row even when the guest refused the call.
        if let Err(error) = tx.commit().await {
            let detail = format!("e-sign plugin audit row did not commit: {error}");
            return Err(if is_create {
                ambiguous_create(detail)
            } else {
                ProviderError::Unavailable { detail }
            });
        }
        if outcome.outcome != plugin_host::abi::InvocationOutcome::Ok {
            let reason = outcome.reason.unwrap_or("plugin_worker_failed");
            if is_create && outcome.is_fault() {
                return Err(ambiguous_create(format!(
                    "e-sign plugin invocation failed: {reason}"
                )));
            }
            return Err(map_surface_refusal(reason, outcome.is_fault()));
        }
        let output = match outcome.output {
            Some(output) => output,
            None => {
                let detail = format!("e-sign plugin `{method}` returned no reply payload");
                return Err(if is_create {
                    ambiguous_create(detail)
                } else {
                    ProviderError::InvalidResponse { detail }
                });
            }
        };
        let reply: Value = match serde_json::from_slice(&output) {
            Ok(reply) => reply,
            Err(error) => {
                let detail = format!("e-sign plugin `{method}` returned malformed JSON: {error}");
                return Err(if is_create {
                    ambiguous_create(detail)
                } else {
                    ProviderError::InvalidResponse { detail }
                });
            }
        };
        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
            let code = reply
                .get("error")
                .and_then(|e| e.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("invalid_response");
            let detail = reply
                .get("error")
                .and_then(|e| e.get("detail"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if is_create && matches!(code, "invalid_response" | "provider_unavailable") {
                return Err(ambiguous_create(format!(
                    "the provider send response was not conclusive: {detail}"
                )));
            }
            return Err(ProviderError::from_guest_code(code, detail));
        }
        Ok((reply, context))
    }
}

fn map_surface_refusal(reason: &str, is_fault: bool) -> ProviderError {
    if is_fault {
        return ProviderError::Unavailable {
            detail: format!("e-sign plugin invocation failed: {reason}"),
        };
    }
    match reason {
        "plugin_entry_unavailable"
        | "plugin_install_unavailable"
        | "plugin_manifest_unavailable"
        | "plugin_capability_not_granted"
        | "plugin_install_disabled"
        | "plugin_install_revoked"
        | "plugin_entry_revoked"
        | "plugin_interface_mismatch"
        | "plugin_runtime_disabled"
        | "plugin_params_refused"
        | "plugin_entry_schema_invalid" => ProviderError::Configuration {
            detail: format!("the e-signature provider is not available: {reason}"),
        },
        other => ProviderError::Unavailable {
            detail: format!("e-sign plugin refused the call: {other}"),
        },
    }
}

fn parse_status(value: &str) -> Option<core_esign::EsignRequestStatus> {
    core_esign::EsignRequestStatus::parse(value)
}

fn recipient_json(recipient: &RecipientInput) -> Value {
    json!({
        "name": recipient.name.trim(),
        "email": recipient.email.trim(),
        "role": recipient.role.as_str(),
        "routing_order": recipient.routing_order,
    })
}

fn parse_recipient_updates(reply: &Value) -> Vec<RecipientUpdate> {
    reply
        .get("recipients")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let email = row.get("email").and_then(Value::as_str)?;
                    let status = row
                        .get("status")
                        .and_then(Value::as_str)
                        .and_then(RecipientStatus::parse)
                        .unwrap_or(RecipientStatus::Pending);
                    Some(RecipientUpdate {
                        email: email.to_ascii_lowercase(),
                        status,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[async_trait::async_trait]
impl EsignProvider for PluginEsignProvider {
    fn name(&self) -> &str {
        &self.descriptor.key
    }

    fn capabilities(&self) -> ProviderCapabilities {
        let webhook_ready =
            self.descriptor.supports_webhook && self.descriptor.webhook_secret().is_some();
        ProviderCapabilities {
            connection_test: self.descriptor.supports_connection_test,
            webhooks: webhook_ready,
            resend: true,
            signed_copy: true,
            certificate: self.descriptor.supports_certificate,
        }
    }

    async fn test_connection(&self) -> Result<ConnectionTestResult, ProviderError> {
        let context = self.build_context(None, &[])?;
        let (reply, _) = self
            .invoke_method("test_connection", Map::new(), context)
            .await?;
        Ok(ConnectionTestResult {
            ok: true,
            account_label: reply
                .get("account_label")
                .and_then(Value::as_str)
                .map(str::to_string),
            detail: reply
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }

    async fn create_envelope(
        &self,
        request: &CreateEnvelopeRequest,
    ) -> Result<CreatedEnvelope, ProviderError> {
        core_esign::validate_snapshot_bytes(&request.snapshot)
            .map_err(|error| ProviderError::DocumentRejected { detail: error.0 })?;
        let context = self.build_context(
            Some(("document".to_string(), request.snapshot.clone())),
            &[],
        )?;
        let recipients: Vec<Value> = request.recipients.iter().map(recipient_json).collect();
        let mut extra = Map::new();
        extra.insert(
            "request_id".into(),
            Value::String(request.request_id.to_string()),
        );
        // The caller passes the provider-facing idempotency key already
        // namespaced by organization and request id.
        extra.insert(
            "idempotency_key".into(),
            Value::String(request.idempotency_key.clone()),
        );
        extra.insert("filename".into(), Value::String(request.filename.clone()));
        extra.insert("subject".into(), Value::String(request.subject.clone()));
        extra.insert("message".into(), Value::String(request.message.clone()));
        extra.insert("recipients".into(), Value::Array(recipients));
        extra.insert("document_slot".into(), Value::String("document".into()));
        if !request.metadata.is_empty() {
            extra.insert(
                "metadata".into(),
                serde_json::to_value(&request.metadata).unwrap_or(Value::Null),
            );
        }
        let (reply, _) = self
            .invoke_method("create_envelope", extra, context)
            .await?;
        let envelope_id = reply
            .get("envelope_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ProviderError::Timeout {
                detail: "provider send returned no readable envelope id; the outcome is unknown"
                    .into(),
                ambiguous: true,
            })?
            .to_string();
        let status = reply
            .get("status")
            .and_then(Value::as_str)
            .and_then(parse_status)
            .unwrap_or(core_esign::EsignRequestStatus::Sent);
        Ok(CreatedEnvelope {
            envelope_id,
            status,
            detail: reply
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }

    async fn void_envelope(
        &self,
        envelope_id: &str,
        reason: Option<&str>,
    ) -> Result<(), ProviderError> {
        let context = self.build_context(None, &[])?;
        let mut extra = Map::new();
        extra.insert("envelope_id".into(), Value::String(envelope_id.to_string()));
        if let Some(reason) = reason {
            extra.insert("reason".into(), Value::String(reason.to_string()));
        }
        self.invoke_method("void_envelope", extra, context).await?;
        Ok(())
    }

    async fn resend_envelope(&self, envelope_id: &str) -> Result<(), ProviderError> {
        let context = self.build_context(None, &[])?;
        let mut extra = Map::new();
        extra.insert("envelope_id".into(), Value::String(envelope_id.to_string()));
        self.invoke_method("resend_envelope", extra, context)
            .await?;
        Ok(())
    }

    async fn fetch_status(&self, envelope_id: &str) -> Result<EnvelopeStatus, ProviderError> {
        let context = self.build_context(None, &[])?;
        let mut extra = Map::new();
        extra.insert("envelope_id".into(), Value::String(envelope_id.to_string()));
        let (reply, _) = self.invoke_method("fetch_status", extra, context).await?;
        let status = reply
            .get("status")
            .and_then(Value::as_str)
            .and_then(parse_status)
            .ok_or_else(|| ProviderError::InvalidResponse {
                detail: "provider status reply has no recognised status".into(),
            })?;
        Ok(EnvelopeStatus {
            envelope_id: reply
                .get("envelope_id")
                .and_then(Value::as_str)
                .unwrap_or(envelope_id)
                .to_string(),
            status,
            recipients: parse_recipient_updates(&reply),
            provider_event_id: reply
                .get("provider_event_id")
                .and_then(Value::as_str)
                .map(str::to_string),
            detail: reply
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }

    async fn download_signed_copy(&self, envelope_id: &str) -> Result<SignedCopy, ProviderError> {
        let mut outputs = vec!["signed_pdf".to_string()];
        if self.descriptor.supports_certificate {
            outputs.push("certificate".to_string());
        }
        let context = self.build_context(None, &outputs)?;
        let mut extra = Map::new();
        extra.insert("envelope_id".into(), Value::String(envelope_id.to_string()));
        extra.insert("signed_pdf_slot".into(), Value::String("signed_pdf".into()));
        if self.descriptor.supports_certificate {
            extra.insert(
                "certificate_slot".into(),
                Value::String("certificate".into()),
            );
        }
        let (reply, context) = self
            .invoke_method("download_signed_copy", extra, context)
            .await?;
        let pdf = context
            .slots
            .output("signed_pdf")
            .ok_or_else(|| ProviderError::InvalidResponse {
                detail: "provider download wrote no signed PDF into its slot".into(),
            })?
            .to_vec();
        if pdf.is_empty() || !pdf.starts_with(b"%PDF-") {
            return Err(ProviderError::InvalidResponse {
                detail: "downloaded signed copy is not a PDF".into(),
            });
        }
        let certificate_present = reply
            .get("certificate_present")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let certificate = if certificate_present {
            let bytes = context.slots.output("certificate").map(|b| b.to_vec());
            match bytes {
                Some(bytes) if bytes.starts_with(b"%PDF-") => Some(bytes),
                _ => None,
            }
        } else {
            None
        };
        let safe_id: String = envelope_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .take(64)
            .collect();
        let safe_id = if safe_id.is_empty() {
            "envelope".to_string()
        } else {
            safe_id
        };
        let certificate_filename = certificate
            .as_ref()
            .map(|_| format!("{safe_id}-certificate.pdf"));
        Ok(SignedCopy {
            pdf,
            pdf_filename: format!("{safe_id}-signed.pdf"),
            certificate,
            certificate_filename,
        })
    }

    async fn verify_and_parse_webhook(
        &self,
        headers: &WebhookHeaders,
        raw_body: &[u8],
    ) -> Result<WebhookParseResult, ProviderError> {
        if raw_body.is_empty() || raw_body.len() > 200 * 1024 {
            return Err(ProviderError::WebhookMalformed {
                detail: "webhook body is empty or above the 200 KiB limit".into(),
            });
        }
        let payload_bytes = extract_webhook_json(headers, raw_body)?;
        let body =
            std::str::from_utf8(&payload_bytes).map_err(|_| ProviderError::WebhookMalformed {
                detail: "webhook body is not UTF-8".into(),
            })?;
        let context = self.build_context(None, &[])?;
        let mut extra = Map::new();
        extra.insert("raw_body".into(), Value::String(body.to_string()));
        // Delivery headers are available to provider plugins that require a
        // header beyond the body (for example a provider-specific signature
        // header); the bundled Dropbox Sign plugin uses the JSON event hash.
        let header_map: Map<String, Value> = headers
            .values
            .iter()
            .map(|(name, value)| (name.clone(), Value::String(value.clone())))
            .collect();
        extra.insert("headers".into(), Value::Object(header_map));
        let (reply, _) = self.invoke_method("verify_webhook", extra, context).await?;
        let mut events = Vec::new();
        if let Some(rows) = reply.get("events").and_then(Value::as_array) {
            for row in rows {
                let event_id = row
                    .get("event_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ProviderError::WebhookMalformed {
                        detail: "event has no event id".into(),
                    })?
                    .to_string();
                let envelope_id = row
                    .get("envelope_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ProviderError::WebhookMalformed {
                        detail: "event has no envelope id".into(),
                    })?
                    .to_string();
                let status = row
                    .get("status")
                    .and_then(Value::as_str)
                    .and_then(parse_status)
                    .ok_or_else(|| ProviderError::WebhookMalformed {
                        detail: "event has no recognised status".into(),
                    })?;
                events.push(ProviderEvent {
                    event_id,
                    envelope_id,
                    status,
                    recipients: parse_recipient_updates(row),
                    occurred_at: row
                        .get("occurred_at")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    detail: row
                        .get("detail")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                });
            }
        }
        Ok(WebhookParseResult::Accepted(events))
    }
}

// --- pre-auth webhook connection bootstrap -----------------------------------

/// Builds the provider bridge for a public webhook delivery from the narrow
/// pre-auth lookup row. The row's sealed document is AAD-bound to its real org
/// and connection coordinates, so the bridge is constructed with the same
/// connection shape the authenticated path uses.
/// The acknowledgement body a provider expects on a successful webhook. Any
/// other provider keeps the default JSON acknowledgement.
pub fn webhook_acknowledgement(provider_key: &str) -> Option<&'static str> {
    if provider_key == BUNDLED_DROPBOX_PROVIDER_KEY {
        Some("Hello API Event Received")
    } else {
        None
    }
}

/// Extracts the JSON payload from a Dropbox Sign `multipart/form-data` callback
/// (`json` form field), or passes a plain JSON body through unchanged. The raw
/// body stays the replay-fence digest; only the extracted JSON is parsed.
fn extract_webhook_json(
    headers: &WebhookHeaders,
    raw_body: &[u8],
) -> Result<Vec<u8>, ProviderError> {
    let content_type = headers.get("content-type").unwrap_or("");
    let content_type_lower = content_type.to_ascii_lowercase();
    if !content_type_lower.starts_with("multipart/form-data") {
        return Ok(raw_body.to_vec());
    }
    let boundary = content_type
        .split(';')
        .skip(1)
        .filter_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("boundary")
                .then(|| value.trim().trim_matches('"').to_string())
        })
        .find(|value| !value.is_empty() && value.len() <= 70)
        .ok_or_else(|| ProviderError::WebhookMalformed {
            detail: "multipart webhook has no boundary".into(),
        })?;
    let delimiter = format!("--{boundary}");
    let delimiter = delimiter.as_bytes();
    let mut cursor = 0usize;
    while let Some(start) = find_boundary_line(raw_body, delimiter, cursor) {
        let after = start + delimiter.len();
        if raw_body.get(after..after + 2) == Some(b"--") {
            break;
        }
        let mut part_start = after;
        if raw_body.get(part_start..part_start + 2) == Some(b"\r\n") {
            part_start += 2;
        }
        let next = find_boundary_line(raw_body, delimiter, part_start).unwrap_or(raw_body.len());
        let part = &raw_body[part_start..next];
        if let Some(header_split) = find_bytes(part, b"\r\n\r\n", 0) {
            let part_headers = String::from_utf8_lossy(&part[..header_split]);
            let name_is_json = part_headers.lines().any(|line| {
                let lower = line.to_ascii_lowercase();
                if !lower.starts_with("content-disposition:") {
                    return false;
                }
                line.split(';').skip(1).any(|param| {
                    param.trim().split_once('=').is_some_and(|(name, value)| {
                        name.trim().eq_ignore_ascii_case("name")
                            && value.trim().trim_matches('"') == "json"
                    })
                })
            });
            if name_is_json {
                let mut value = &part[header_split + 4..];
                // Strip the CRLF that precedes the next boundary.
                if value.ends_with(b"\r\n") {
                    value = &value[..value.len() - 2];
                } else if value.ends_with(b"\n") {
                    value = &value[..value.len() - 1];
                }
                return Ok(value.to_vec());
            }
        }
        cursor = next;
    }
    Err(ProviderError::WebhookMalformed {
        detail: "multipart webhook has no json field".into(),
    })
}

/// Finds a boundary delimiter only at the start of a line (body start or after
/// CRLF/LF), so the bytes of a JSON body cannot be mistaken for a delimiter.
fn find_boundary_line(haystack: &[u8], delimiter: &[u8], from: usize) -> Option<usize> {
    let mut cursor = from;
    while let Some(found) = find_bytes(haystack, delimiter, cursor) {
        let at_line_start = found == 0 || haystack.get(found - 1) == Some(&b'\n');
        let after = found + delimiter.len();
        let valid_tail = matches!(
            haystack.get(after..),
            Some(rest)
                if rest.is_empty()
                    || rest.starts_with(b"\r\n")
                    || rest.starts_with(b"\n")
                    || rest.starts_with(b"--")
        );
        if at_line_start && valid_tail {
            return Some(found);
        }
        cursor = found + 1;
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() || haystack.len() - from < needle.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

pub fn webhook_provider_from_lookup(
    state: &AppState,
    row: &EsignWebhookConnectionRow,
    descriptor: EsignProviderDescriptor,
) -> Arc<PluginEsignProvider> {
    let connection = EsignConnectionRow {
        id: row.r_id,
        org_id: row.r_org_id,
        provider_key: row.r_provider_key.clone(),
        provider_entry_key: row.r_provider_entry_key.clone(),
        display_label: String::new(),
        base_url: None,
        settings: json!({}),
        sealed_secrets: row.r_sealed_secrets.clone(),
        secret_version: 0,
        config_version: row.r_config_version,
        tested_config_version: Some(row.r_config_version),
        status: "connected".into(),
        status_detail: None,
        last_tested_at: None,
        enabled: row.r_enabled,
        webhook_token_hash: None,
        webhook_token_rotated_at: None,
        created_by: None,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    };
    PluginEsignProvider::new(state.clone(), row.r_org_id, connection, descriptor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_webhook_extracts_only_the_json_field_and_accepts_plain_json() {
        let body = r#"{"event":{"event_type":"signature_request_all_signed"},"signature_request":{"signature_request_id":"env-1"}}"#;
        let headers = WebhookHeaders::new([(
            "Content-Type".to_string(),
            "multipart/form-data; boundary=bound-123".to_string(),
        )]);
        let multipart = format!(
            "--bound-123\r\nContent-Disposition: form-data; name=\"json\"\r\n\r\n{body}\r\n--bound-123--\r\n"
        );
        let extracted =
            extract_webhook_json(&headers, multipart.as_bytes()).expect("multipart json");
        assert_eq!(std::str::from_utf8(&extracted).expect("utf8"), body);
        let plain =
            WebhookHeaders::new([("content-type".to_string(), "application/json".to_string())]);
        assert_eq!(
            extract_webhook_json(&plain, body.as_bytes()).expect("plain json"),
            body.as_bytes()
        );
        let empty = WebhookHeaders::default();
        assert_eq!(
            extract_webhook_json(&empty, b"not json").expect("plain body passes"),
            b"not json"
        );
        let missing_field = WebhookHeaders::new([(
            "content-type".to_string(),
            "multipart/form-data; boundary=bound-123".to_string(),
        )]);
        assert!(matches!(
            extract_webhook_json(&missing_field, b"--bound-123\r\n\r\nx\r\n--bound-123--"),
            Err(ProviderError::WebhookMalformed { .. })
        ));
        assert_eq!(
            webhook_acknowledgement("dropbox_sign"),
            Some("Hello API Event Received")
        );
        assert_eq!(webhook_acknowledgement("other"), None);
    }

    #[test]
    fn bundled_dropbox_module_matches_pin_and_manifest_declares_esign_providers() {
        let bytes = verify_bundled_module().expect("checked-in module matches the compiled pin");
        assert!(!bytes.is_empty());
        let manifest = bundled_dropbox_manifest().expect("bundled manifest validates");
        let provider = manifest
            .surface_profile
            .as_ref()
            .and_then(|profile| profile.esign_providers.first())
            .expect("manifest declares an esign provider");
        assert_eq!(provider.id, BUNDLED_DROPBOX_PROVIDER_KEY);
        assert!(provider.supports_webhook);
        assert_eq!(
            provider.webhook_secret_field.as_deref(),
            Some("webhook_secret")
        );
        let api_key = provider
            .secret_fields
            .iter()
            .find(|field| field.name == "api_key")
            .expect("api_key field");
        assert_eq!(api_key.injection, Some(SurfaceCredentialInjection::Basic));
        let descriptor = descriptor_from_manifest(&manifest, true).expect("descriptor");
        assert_eq!(
            descriptor.plugin_entry_key,
            "plugin.dropbox-sign.dropbox_sign"
        );
        assert!(descriptor.webhook_secret().is_some());
    }
}
