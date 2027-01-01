//! Payroll provider plugin bridge and bundled Gusto registration (issue #486).
//!
//! Purpose: turn a plugin-declared `payroll_providers` surface into a
//! [`PayrollProvider`] on the #526 foundation seam, and make the first-party
//! Gusto plugin usable in Core without a marketplace install while still
//! going through the real plugin install/pin/artifact-store lifecycle.
//!
//! Boundary: Marula exports APPROVED TIME only. The worker calls the plugin
//! host executor; nothing here runs payroll, calculates taxes, makes direct
//! deposits or files returns.
//!
//! Data minimisation: the guest receives only what the provider needs —
//! provider metadata from the declaration, non-secret connection settings,
//! mapped worker ids + display names, mapped pay codes and aggregated
//! per-worker/per-pay-code minute totals. Raw time entries, notes and emails
//! are never sent. The bundled Gusto provider declares no secret fields and
//! receives no credential document.

use crate::error::{ApiError, ApiResult};
use crate::org_tx::OrgTx;
use crate::state::AppState;
use core_db::plugin_surface;
use core_domain::entities::plugins::{
    PluginCapability, PluginCatalogEntry, PluginInstall, PluginInstallStatus, PluginManifestV2,
    PluginVersion, SurfacePayrollHandoff, SurfacePayrollPayType, SurfacePayrollProvider,
    SurfacePayrollWorkerIdFormat, PLUGIN_RUNTIME_INTERFACE_VERSION,
};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::events;
use core_payroll::{
    ArtifactRequest, ConnectionTestResult, GeneratedArtifact, HandoffMode,
    MappingValidationRequest, MappingValidationResult, PayrollProvider, ProviderCapabilities,
    ProviderContext, ProviderError, ProviderStatus, ProviderStatusState, SubmissionReceipt,
    SubmissionRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

/// The first-party Gusto plugin's stable catalog slug (matches plugin-kit).
pub const BUNDLED_GUSTO_SLUG: &str = "gusto-payroll";
/// The provider key stored on Gusto payroll connections.
pub const BUNDLED_GUSTO_PROVIDER_KEY: &str = "gusto";
/// The bundled plugin version.
pub const BUNDLED_GUSTO_VERSION: &str = "1.0.0";
/// Pinned SHA-256 of `plugins/wasm/gusto-payroll/plugin.wasm`.
///
/// The Core binary is the trust anchor for a bundled plugin: the manifest is
/// compiled in from the same source tree and the module bytes are verified
/// against this digest before admission to the org's artifact store. A test
/// fails if the checked-in bytes drift from the pin.
pub const BUNDLED_GUSTO_MODULE_SHA256: &str =
    "fc9ae36411feabc21c7405040734759fd964cb14b8745d9dd147205b2208c37d";

/// Catalog slugs reserved for plugins compiled into the Core release. Tenant
/// publish and staged-import paths must not create or append these entries.
pub fn is_reserved_catalog_slug(slug: &str) -> bool {
    slug == BUNDLED_GUSTO_SLUG
}

fn ensure_bundled_catalog_owned(entry: &PluginCatalogEntry) -> ApiResult<()> {
    if entry.origin_org_id.is_some() {
        return Err(ApiError::Conflict(
            "the bundled Gusto catalog slug is reserved for the Core release; a workspace-owned catalog entry cannot provide it"
                .into(),
        ));
    }
    Ok(())
}

fn ensure_existing_bundled_catalog_owned(
    entry: &PluginCatalogEntry,
    install_catalog_id: Uuid,
) -> ApiResult<()> {
    if entry.id != install_catalog_id {
        return Err(ApiError::Conflict(
            "the bundled Gusto install points to a different catalog entry than the reserved slug"
                .into(),
        ));
    }
    ensure_bundled_catalog_owned(entry)
}

async fn ensure_bundled_entry_synced(
    tx: &mut PgConnection,
    org_id: Uuid,
    version: &str,
) -> ApiResult<()> {
    let entry_key = format!("plugin.{BUNDLED_GUSTO_SLUG}.{BUNDLED_GUSTO_PROVIDER_KEY}");
    plugin_surface::get_entry_by_key(&mut *tx, org_id, "payroll_provider", &entry_key)
        .await?
        .ok_or_else(|| {
            ApiError::Conflict(format!(
                "the bundled Gusto install pin {version:?} does not provide the Gusto payroll provider entry"
            ))
        })?;
    Ok(())
}

const BUNDLED_CATALOG_ID: u128 = 0x0486_0000_0000_7000_8000_0000_0000_0001;
const BUNDLED_VERSION_ID: u128 = 0x0486_0000_0000_7000_8000_0000_0000_0002;

const BUNDLED_GUSTO_MANIFEST_JSON: &str =
    include_str!("../../../../plugins/wasm/gusto-payroll/manifest.json");
const BUNDLED_GUSTO_MODULE: &[u8] =
    include_bytes!("../../../../plugins/wasm/gusto-payroll/plugin.wasm");

/// Format of one non-secret provider setting value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderSettingFormat {
    Text,
    Alphanumeric,
    Digits,
}

impl ProviderSettingFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Alphanumeric => "alphanumeric",
            Self::Digits => "digits",
        }
    }
}

/// One non-secret provider setting rendered by the shared payroll settings UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSettingField {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub hint: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default = "default_setting_format")]
    pub format: ProviderSettingFormat,
    #[serde(default = "default_setting_min_len")]
    pub min_len: usize,
    #[serde(default = "default_setting_max_len")]
    pub max_len: usize,
    #[serde(default)]
    pub uppercase: bool,
}

fn default_setting_format() -> ProviderSettingFormat {
    ProviderSettingFormat::Text
}
fn default_setting_min_len() -> usize {
    1
}
fn default_setting_max_len() -> usize {
    120
}

/// A payroll provider's catalogue metadata. Built-ins and plugin-declared
/// providers share this shape so the catalogue, connection views, mapping
/// validation and UI never special-case a provider key.
#[derive(Debug, Clone)]
pub struct ProviderDescriptor {
    pub key: String,
    pub display_name: String,
    pub description: String,
    pub setup_guidance: String,
    pub worker_identifier_label: String,
    pub worker_identifier_hint: String,
    pub pay_code_hint: String,
    pub handoff_mode: SurfacePayrollHandoff,
    pub supports_connection_test: bool,
    pub supports_mapping_validation: bool,
    pub supports_status_reconciliation: bool,
    pub supports_worker_refresh: bool,
    pub secret_fields: Vec<String>,
    /// Declared non-secret settings fields. An empty list keeps the legacy
    /// permissive settings object for existing providers.
    pub settings_fields: Vec<ProviderSettingField>,
    pub pay_types: Vec<SurfacePayrollPayType>,
    pub worker_identifier_format: SurfacePayrollWorkerIdFormat,
    /// True for a provider shipped inside the Core binary.
    pub bundled: bool,
    /// Present for a plugin-provided adapter; the plugin surface entry key.
    pub plugin_entry_key: Option<String>,
}

impl ProviderDescriptor {
    fn from_declaration(
        declaration: &SurfacePayrollProvider,
        entry_key: Option<String>,
        bundled: bool,
    ) -> Self {
        Self {
            key: declaration.id.clone(),
            display_name: declaration.display_name.clone(),
            description: declaration.description.clone(),
            setup_guidance: declaration.setup_guidance.clone(),
            worker_identifier_label: declaration.worker_identifier_label.clone(),
            worker_identifier_hint: declaration.worker_identifier_hint.clone(),
            pay_code_hint: declaration.pay_code_hint.clone(),
            handoff_mode: declaration.handoff_mode,
            supports_connection_test: declaration.supports_connection_test,
            supports_mapping_validation: declaration.supports_mapping_validation,
            supports_status_reconciliation: declaration.supports_status_reconciliation,
            supports_worker_refresh: declaration.supports_worker_refresh,
            secret_fields: declaration.secret_fields.clone(),
            settings_fields: Vec::new(),
            pay_types: declaration.pay_types.clone(),
            worker_identifier_format: declaration.worker_identifier_format,
            bundled,
            plugin_entry_key: entry_key,
        }
    }
}

pub fn generic_csv_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        key: "generic_csv".into(),
        display_name: "Generic CSV file".into(),
        description: "File-artifact handoff: one row per approved time entry, for any payroll provider that accepts CSV.".into(),
        setup_guidance: "No credentials are needed. Map each worker to a provider worker id and each pay code to a provider pay code, preview the period, generate the run and download the CSV.".into(),
        worker_identifier_label: "Provider worker id".into(),
        worker_identifier_hint: "The identifier your payroll system uses for this worker.".into(),
        pay_code_hint: "Map each Marula pay code to your provider's pay code or pay item.".into(),
        handoff_mode: SurfacePayrollHandoff::FileArtifact,
        supports_connection_test: true,
        supports_mapping_validation: true,
        supports_status_reconciliation: false,
        supports_worker_refresh: false,
        secret_fields: Vec::new(),
        settings_fields: Vec::new(),
        pay_types: Vec::new(),
        worker_identifier_format: SurfacePayrollWorkerIdFormat::Text,
        bundled: false,
        plugin_entry_key: None,
    }
}

pub fn stub_api_descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        key: "stub_api".into(),
        display_name: "Stub API (test provider)".into(),
        description: "Deterministic API-submission provider for local and test stacks; makes no network call.".into(),
        setup_guidance: "Development only. Store an api_key credential and use the stub to test submit, status reconciliation and retry.".into(),
        worker_identifier_label: "Stub worker id".into(),
        worker_identifier_hint: "Any non-empty worker id for the stub.".into(),
        pay_code_hint: "Any non-empty pay code for the stub.".into(),
        handoff_mode: SurfacePayrollHandoff::ApiSubmission,
        supports_connection_test: true,
        supports_mapping_validation: true,
        supports_status_reconciliation: true,
        supports_worker_refresh: false,
        secret_fields: vec!["api_key".into()],
        settings_fields: Vec::new(),
        pay_types: Vec::new(),
        worker_identifier_format: SurfacePayrollWorkerIdFormat::Text,
        bundled: false,
        plugin_entry_key: None,
    }
}

/// Validates a provider's non-secret settings object and returns the
/// normalized object to store. Providers that declare no fields keep the
/// existing permissive settings map (for example the stub's `fixture_mode`).
pub fn validate_provider_settings(
    descriptor: &ProviderDescriptor,
    settings: &Value,
) -> ApiResult<Value> {
    let Some(object) = settings.as_object() else {
        return Err(ApiError::Validation(
            "settings must be a JSON object of non-secret configuration".into(),
        ));
    };
    if descriptor.settings_fields.is_empty() {
        return Ok(settings.clone());
    }
    let allowed: HashSet<&str> = descriptor
        .settings_fields
        .iter()
        .map(|f| f.key.as_str())
        .collect();
    for key in object.keys() {
        if !allowed.contains(key.as_str()) {
            return Err(ApiError::Validation(format!(
                "unknown setting {key:?} for {}; allowed settings: {}",
                descriptor.display_name,
                allowed.iter().copied().collect::<Vec<_>>().join(", ")
            )));
        }
    }
    let mut out = Map::new();
    for field in &descriptor.settings_fields {
        let raw = match object.get(&field.key) {
            Some(Value::String(value)) => Some(value.trim().to_string()),
            Some(_) => {
                return Err(ApiError::Validation(format!(
                    "setting {:?} for {} must be a string",
                    field.key, descriptor.display_name
                )))
            }
            None => None,
        };
        let mut value = match raw {
            Some(value) if !value.is_empty() => value,
            _ => {
                if let Some(default) = &field.default {
                    default.clone()
                } else if field.required {
                    return Err(ApiError::Validation(format!(
                        "setting {:?} ({}) is required for {}",
                        field.key, field.label, descriptor.display_name
                    )));
                } else {
                    continue;
                }
            }
        };
        if value.chars().any(|c| c.is_control() || c == ',') {
            return Err(ApiError::Validation(format!(
                "setting {:?} must not contain control characters or commas",
                field.key
            )));
        }
        let len = value.chars().count();
        if len < field.min_len || len > field.max_len {
            return Err(ApiError::Validation(format!(
                "setting {:?} must be {}-{} characters",
                field.key, field.min_len, field.max_len
            )));
        }
        if field.uppercase {
            value = value.to_ascii_uppercase();
        }
        let shape_ok = match field.format {
            ProviderSettingFormat::Text => true,
            ProviderSettingFormat::Alphanumeric => value.chars().all(|c| c.is_ascii_alphanumeric()),
            ProviderSettingFormat::Digits => value.chars().all(|c| c.is_ascii_digit()),
        };
        if !shape_ok {
            let expected = match field.format {
                ProviderSettingFormat::Text => "text",
                ProviderSettingFormat::Alphanumeric => "ASCII letters or digits",
                ProviderSettingFormat::Digits => "ASCII digits",
            };
            return Err(ApiError::Validation(format!(
                "setting {:?} must contain {expected} only",
                field.key
            )));
        }
        out.insert(field.key.clone(), Value::String(value));
    }
    Ok(Value::Object(out))
}

/// Parses and validates the bundled Gusto manifest.
pub fn bundled_gusto_manifest() -> ApiResult<PluginManifestV2> {
    let manifest: PluginManifestV2 = serde_json::from_str(BUNDLED_GUSTO_MANIFEST_JSON)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("bundled Gusto manifest parse: {e}")))?;
    manifest
        .validate()
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("bundled Gusto manifest invalid: {e}")))?;
    if manifest.version != BUNDLED_GUSTO_VERSION
        || !manifest
            .capabilities
            .iter()
            .any(|c| c == PluginCapability::PayrollProviders.as_str())
    {
        return Err(ApiError::Internal(anyhow::anyhow!(
            "bundled Gusto manifest version or capability drifted"
        )));
    }
    Ok(manifest)
}

/// Rejects a catalog version whose stored manifest differs from the compiled
/// bundled release manifest (same digest is not enough: another org could
/// have published the slug with a different declaration).
fn ensure_bundled_manifest_matches(
    pinned: &PluginManifestV2,
    compiled: &PluginManifestV2,
) -> ApiResult<()> {
    let pinned = serde_json::to_value(pinned)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("pinned manifest serialize: {e}")))?;
    let compiled = serde_json::to_value(compiled)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("bundled manifest serialize: {e}")))?;
    if pinned != compiled {
        return Err(ApiError::Conflict(
            "the bundled Gusto catalog version pins a different manifest than this Core release; an operator must reconcile the catalog entry"
                .into(),
        ));
    }
    Ok(())
}

fn descriptor_from_manifest(
    manifest: &PluginManifestV2,
    bundled: bool,
) -> Option<ProviderDescriptor> {
    let decl = manifest
        .surface_profile
        .as_ref()?
        .payroll_providers
        .iter()
        .find(|p| p.id == BUNDLED_GUSTO_PROVIDER_KEY)?;
    Some(ProviderDescriptor::from_declaration(
        decl,
        Some(format!("plugin.{BUNDLED_GUSTO_SLUG}.{}", decl.id)),
        bundled,
    ))
}

fn descriptor_from_entry(entry: &plugin_surface::SurfaceEntryRow) -> Option<ProviderDescriptor> {
    let decl: SurfacePayrollProvider = serde_json::from_value(entry.definition.clone()).ok()?;
    let bundled =
        entry.entry_key == format!("plugin.{BUNDLED_GUSTO_SLUG}.{BUNDLED_GUSTO_PROVIDER_KEY}");
    Some(ProviderDescriptor::from_declaration(
        &decl,
        Some(entry.entry_key.clone()),
        bundled,
    ))
}

/// Plugin providers currently registered for the org (enabled installs with
/// the `payroll.providers` grant derive these surface entries).
async fn plugin_descriptors(
    tx: &mut PgConnection,
    org_id: Uuid,
) -> core_db::DbResult<Vec<ProviderDescriptor>> {
    let entries = plugin_surface::list_entries(&mut *tx, org_id, "payroll_provider").await?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(entries.len());
    for entry in &entries {
        let Some(descriptor) = descriptor_from_entry(entry) else {
            continue;
        };
        if !seen.insert(descriptor.key.clone()) {
            return Err(core_db::DbError::Conflict(format!(
                "multiple enabled payroll provider plugins declare key {:?}",
                descriptor.key
            )));
        }
        out.push(descriptor);
    }
    Ok(out)
}

/// The full provider catalogue: built-ins, then plugin declarations, then the
/// bundled Gusto declaration when its install has not been provisioned yet or
/// is enabled with the grant.
pub async fn provider_catalog(
    state: &AppState,
    tx: &mut PgConnection,
    org_id: Uuid,
) -> ApiResult<Vec<ProviderDescriptor>> {
    let mut out: Vec<ProviderDescriptor> = vec![generic_csv_descriptor()];
    if state.config.dev_tools {
        out.push(stub_api_descriptor());
    }
    out.push(crate::routes::payroll_adp::descriptor());
    out.push(crate::routes::payroll_deel::descriptor());
    let mut seen: Vec<String> = out.iter().map(|d| d.key.clone()).collect();
    for descriptor in plugin_descriptors(tx, org_id).await? {
        if !seen.contains(&descriptor.key) {
            seen.push(descriptor.key.clone());
            out.push(descriptor);
        }
    }
    let manifest = bundled_gusto_manifest()?;
    if let Some(compiled) = descriptor_from_manifest(&manifest, true) {
        if !seen.contains(&compiled.key) {
            let installs = core_db::plugins::list_installs(&mut *tx, org_id).await?;
            let existing = installs.iter().find(|i| i.slug == BUNDLED_GUSTO_SLUG);
            let bundled = match existing {
                None => Some(compiled),
                Some(install)
                    if install.status == PluginInstallStatus::Enabled
                        && install.revoked_at.is_none()
                        && install
                            .granted_capabilities
                            .iter()
                            .any(|c| c == PluginCapability::PayrollProviders.as_str()) =>
                {
                    // An existing install runs its PINNED version: advertise the
                    // provider only when that version's manifest still declares
                    // the Gusto provider, and use its declaration.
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

/// Resolves a plugin-provided payroll provider for the org by key AND the
/// exact plugin surface entry that owns the connection. Built-ins are resolved
/// by the caller; this returns `None` when no enabled install with the grant
/// declares that pair, including when another plugin reuses the same key.
pub async fn resolve_plugin_descriptor(
    tx: &mut PgConnection,
    org_id: Uuid,
    key: &str,
    provider_entry_key: &str,
) -> core_db::DbResult<Option<ProviderDescriptor>> {
    let entries = plugin_surface::list_entries(&mut *tx, org_id, "payroll_provider").await?;
    let Some(candidate) = entries
        .iter()
        .find(|entry| entry.entry_key == provider_entry_key)
    else {
        return Ok(None);
    };
    // Lock the install while reading the descriptor so this snapshot sees one
    // pinned version and surface declaration. Provider validation and artifact
    // generation run after the snapshot transaction commits.
    let install = match core_db::plugins::lock_install(tx, org_id, candidate.install_id).await {
        Ok(install) => install,
        Err(core_db::DbError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    if install.status != PluginInstallStatus::Enabled || install.revoked_at.is_some() {
        return Ok(None);
    }
    // Re-read after the lock: a concurrent update that committed while this
    // transaction waited replaced the surface row with the new version's
    // declaration.
    let entries = plugin_surface::list_entries(&mut *tx, org_id, "payroll_provider").await?;
    Ok(entries
        .iter()
        .filter(|entry| entry.install_id == install.id)
        .filter_map(descriptor_from_entry)
        .find(|descriptor| {
            descriptor.key == key
                && descriptor.plugin_entry_key.as_deref() == Some(provider_entry_key)
        }))
}

/// Finds a provider descriptor by key from the catalogue (used by new
/// connection creation where no connection identity exists yet).
pub async fn find_descriptor(
    state: &AppState,
    tx: &mut PgConnection,
    org_id: Uuid,
    key: &str,
) -> ApiResult<Option<ProviderDescriptor>> {
    Ok(provider_catalog(state, tx, org_id)
        .await?
        .into_iter()
        .find(|d| d.key == key))
}

/// Finds the provider descriptor bound to an existing connection: a built-in
/// connection (`provider_entry_key == None`) resolves only a built-in, and a
/// plugin connection resolves only the exact plugin surface entry that created
/// it. Returns `None` when that provider is unavailable, so a connection never
/// switches to another plugin that reuses the key.
pub async fn find_descriptor_for_connection(
    state: &AppState,
    tx: &mut PgConnection,
    org_id: Uuid,
    key: &str,
    provider_entry_key: Option<&str>,
) -> ApiResult<Option<ProviderDescriptor>> {
    Ok(provider_catalog(state, tx, org_id)
        .await?
        .into_iter()
        .find(|d| d.key == key && d.plugin_entry_key.as_deref() == provider_entry_key))
}

/// Identifies the pinned plugin install version and module behind a provider
/// surface entry, so a run build can reject a plugin change between mapping
/// validation and artifact generation.
pub async fn plugin_provider_revision(
    tx: &mut PgConnection,
    org_id: Uuid,
    entry_key: &str,
) -> core_db::DbResult<Option<String>> {
    let Some(entry) =
        plugin_surface::get_entry_by_key(&mut *tx, org_id, "payroll_provider", entry_key).await?
    else {
        return Ok(None);
    };
    let install = match core_db::plugins::get_install(&mut *tx, org_id, entry.install_id).await {
        Ok(install) => install,
        Err(core_db::DbError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    if install.status != PluginInstallStatus::Enabled || install.revoked_at.is_some() {
        return Ok(None);
    }
    Ok(Some(format!(
        "{}:{}:{}:{}",
        install.catalog_id,
        install.version,
        install.module_digest,
        install.updated_at.timestamp_micros()
    )))
}

/// Validates a worker mapping value against the provider declaration on save.
pub fn validate_worker_id(descriptor: &ProviderDescriptor, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("provider_worker_id must not be empty".into());
    }
    let label = if descriptor.worker_identifier_label.is_empty() {
        "provider_worker_id"
    } else {
        descriptor.worker_identifier_label.as_str()
    };
    match descriptor.worker_identifier_format {
        SurfacePayrollWorkerIdFormat::Text => {}
        SurfacePayrollWorkerIdFormat::Digits => {
            if trimmed.len() > 32 || !trimmed.chars().all(|c| c.is_ascii_digit()) {
                return Err(format!("{label} must be 1-32 digits"));
            }
        }
        SurfacePayrollWorkerIdFormat::Alphanumeric => {
            if trimmed.len() > 32 || !trimmed.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(format!("{label} must be 1-32 ASCII letters or digits"));
            }
        }
    }
    if descriptor.key == crate::routes::payroll_adp::PROVIDER_KEY {
        crate::routes::payroll_adp::validate_file_number(trimmed)
            .map_err(|error| format!("{label}: {error}"))?;
    }
    if descriptor.key == crate::routes::payroll_deel::PROVIDER_KEY {
        crate::routes::payroll_deel::validate_contract_id(trimmed)
            .map_err(|error| format!("{label}: {error}"))?;
    }
    Ok(())
}

/// Validates a pay code against the provider's declared allowed pay types.
pub fn validate_pay_code(descriptor: &ProviderDescriptor, code: &str) -> Result<(), String> {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return Err("provider_pay_code must not be empty".into());
    }
    if descriptor.key == crate::routes::payroll_adp::PROVIDER_KEY {
        crate::routes::payroll_adp::validate_pay_code(trimmed)?;
    }
    if descriptor.pay_types.is_empty() {
        return Ok(());
    }
    if descriptor.pay_types.iter().any(|t| t.code == trimmed) {
        return Ok(());
    }
    let allowed: Vec<String> = descriptor
        .pay_types
        .iter()
        .map(|t| format!("{} ({})", t.code, t.label))
        .collect();
    Err(format!(
        "provider_pay_code {trimmed:?} is not an allowed {} pay type; allowed: {}",
        descriptor.display_name,
        allowed.join(", ")
    ))
}

fn verify_bundled_module() -> ApiResult<&'static [u8]> {
    let digest = core_payroll::artifact_sha256(BUNDLED_GUSTO_MODULE);
    if digest != BUNDLED_GUSTO_MODULE_SHA256 {
        return Err(ApiError::Internal(anyhow::anyhow!(
            "bundled Gusto plugin module digest mismatch: compiled bytes hash to {digest}, pin is {BUNDLED_GUSTO_MODULE_SHA256}"
        )));
    }
    Ok(BUNDLED_GUSTO_MODULE)
}

/// Ensures the bundled provider install exists, is enabled, holds the
/// `payroll.providers` grant, has its module bytes admitted to the org's
/// artifact store and has its surface entry synced. The first call provisions
/// the catalog entry/version, install and grant in the caller's transaction
/// with audit rows; it never resurrects an install an admin disabled/revoked.
pub async fn ensure_bundled_provider_install(
    state: &AppState,
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor: &Actor,
    staff_id: Option<Uuid>,
) -> ApiResult<()> {
    let manifest = bundled_gusto_manifest()?;
    let module_bytes = verify_bundled_module()?;
    let digest = core_payroll::artifact_sha256(module_bytes);
    // Admission goes through the same content-addressed store path every
    // plugin artifact uses; the digest pin is verified by `admit_module`.
    plugin_host::lifecycle::admit_module(&*state.store, org_id, module_bytes, &digest)
        .await
        .map_err(|e| {
            ApiError::Internal(anyhow::anyhow!(
                "admitting bundled Gusto module failed ({}): {e}",
                e.as_str()
            ))
        })?;

    let installs = core_db::plugins::list_installs(&mut ctx.tx, org_id).await?;
    if let Some(existing) = installs.into_iter().find(|i| i.slug == BUNDLED_GUSTO_SLUG) {
        let catalog_entry = core_db::plugins::get_catalog_entry(&mut ctx.tx, BUNDLED_GUSTO_SLUG)
            .await
            .map_err(|e| match e.normalized() {
                core_db::DbError::NotFound => ApiError::Conflict(
                    "the bundled Gusto catalog entry is missing for the install".into(),
                ),
                other => other.into(),
            })?;
        if catalog_entry.revoked_at.is_some() {
            return Err(ApiError::Conflict(
                "the bundled Gusto catalog entry is revoked".into(),
            ));
        }
        ensure_existing_bundled_catalog_owned(&catalog_entry, existing.catalog_id)?;
        if existing.revoked_at.is_some() || existing.status == PluginInstallStatus::Revoked {
            return Err(ApiError::Conflict(
                "the bundled Gusto payroll provider install is revoked; an admin must restore it in Settings → Plugins"
                    .into(),
            ));
        }
        if existing.status != PluginInstallStatus::Enabled {
            return Err(ApiError::Conflict(
                "the bundled Gusto payroll provider install is disabled; enable it in Settings → Plugins before creating a Gusto connection"
                    .into(),
            ));
        }
        if !existing
            .granted_capabilities
            .iter()
            .any(|c| c == PluginCapability::PayrollProviders.as_str())
        {
            return Err(ApiError::Conflict(
                "the bundled Gusto payroll provider install is missing the payroll.providers grant; grant it in Settings → Plugins"
                    .into(),
            ));
        }
        // Repair the derived surface row from the install's PINNED version,
        // not the compiled manifest: an enabled install may run a different
        // version than the one bundled in this binary.
        let pinned =
            core_db::plugins::get_version(&mut ctx.tx, existing.catalog_id, &existing.version)
                .await
                .map_err(|e| match e.normalized() {
                    core_db::DbError::NotFound => ApiError::Conflict(format!(
                "the bundled Gusto install pins version {:?}, which is missing from the catalog",
                existing.version
            )),
                    other => other.into(),
                })?;
        if pinned.module_digest != existing.module_digest {
            return Err(ApiError::Conflict(
                "the bundled Gusto install module digest does not match its pinned catalog version"
                    .into(),
            ));
        }
        if pinned.version == BUNDLED_GUSTO_VERSION {
            ensure_bundled_manifest_matches(&pinned.manifest, &manifest)?;
        }
        if descriptor_from_manifest(&pinned.manifest, true).is_none() {
            return Err(ApiError::Conflict(format!(
                "the bundled Gusto install pins version {:?}, which does not declare the Gusto payroll provider",
                existing.version
            )));
        }
        plugin_host::surface::sync_install_surface(&mut ctx.tx, &existing, &pinned.manifest)
            .await
            .map_err(map_surface_sync_error)?;
        ensure_bundled_entry_synced(&mut ctx.tx, org_id, &existing.version).await?;
        return Ok(());
    }

    let now = chrono::Utc::now();
    let catalog_id = Uuid::from_u128(BUNDLED_CATALOG_ID);
    let existing_entry = match core_db::plugins::get_catalog_entry(&mut ctx.tx, BUNDLED_GUSTO_SLUG)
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
                    "the bundled Gusto catalog entry is revoked".into(),
                ));
            }
            ensure_bundled_catalog_owned(&entry)?;
            entry
        }
        None => {
            let entry = PluginCatalogEntry {
                id: catalog_id,
                slug: BUNDLED_GUSTO_SLUG.to_string(),
                name: manifest.name.clone(),
                description: manifest.description.clone(),
                publisher: "Marula".into(),
                origin_org_id: None,
                latest_version: Some(BUNDLED_GUSTO_VERSION.to_string()),
                interface_version: PLUGIN_RUNTIME_INTERFACE_VERSION,
                revoked_at: None,
                revoked_reason: None,
                created_at: now,
                updated_at: now,
            };
            let version = PluginVersion {
                id: Uuid::from_u128(BUNDLED_VERSION_ID),
                catalog_id: entry.id,
                version: BUNDLED_GUSTO_VERSION.to_string(),
                manifest: manifest.clone(),
                module_digest: digest.clone(),
                created_at: now,
            };
            // Bundled plugin: the manifest and module digest are compiled into
            // the Core binary and the module digest is verified above. This is
            // the Core-release trust anchor, not an operator marketplace
            // signature, so `manifest_authenticated` stays false (honest about
            // the absence of a detached signature); the install path here does
            // not use the cross-org marketplace adoption guard.
            let returned_id = core_db::plugins::ensure_catalog_entry_with_version(
                &mut ctx.tx,
                &entry,
                &version,
                false,
            )
            .await?;
            let stored = core_db::plugins::get_catalog_entry(&mut ctx.tx, BUNDLED_GUSTO_SLUG)
                .await
                .map_err(|e| e.normalized())?;
            ensure_bundled_catalog_owned(&stored)?;
            if returned_id == entry.id && stored.id == entry.id {
                core_db::audit::insert(
                    &mut *ctx.tx,
                    &audit_event(
                        org_id,
                        actor.clone(),
                        "plugin.catalog_entry_created",
                        "plugin_catalog_entry",
                        &entry.id.to_string(),
                        json!({
                            "slug": BUNDLED_GUSTO_SLUG,
                            "version": BUNDLED_GUSTO_VERSION,
                            "publisher": "Marula",
                            "trust": "core_bundled_sha256_pin",
                            "module_digest": digest,
                            "capabilities": manifest.capabilities,
                        }),
                    ),
                )
                .await?;
            }
            stored
        }
    };
    // Ensure the pinned version exists and names the verified digest. The
    // insert is conflict-tolerant so two workspaces provisioning the same
    // bundled plugin cannot race on the global catalog rows; always reload
    // the winner and verify its digest before pinning the install.
    let existing_version =
        match core_db::plugins::get_version(&mut ctx.tx, entry.id, BUNDLED_GUSTO_VERSION)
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
            version: BUNDLED_GUSTO_VERSION.to_string(),
            manifest: manifest.clone(),
            module_digest: digest.clone(),
            created_at: now,
        };
        core_db::plugins::ensure_catalog_entry_with_version(&mut ctx.tx, &entry, &version, false)
            .await?;
    }
    let pinned = core_db::plugins::get_version(&mut ctx.tx, entry.id, BUNDLED_GUSTO_VERSION)
        .await
        .map_err(|e| match e.normalized() {
            core_db::DbError::NotFound => ApiError::Conflict(
                "the bundled Gusto catalog version is missing after provisioning".into(),
            ),
            other => other.into(),
        })?;
    if pinned.module_digest != digest {
        return Err(ApiError::Conflict(
            "the bundled Gusto catalog version pins a different module digest; an operator must reconcile the catalog entry"
                .into(),
        ));
    }
    ensure_bundled_manifest_matches(&pinned.manifest, &manifest)?;

    let granted = vec![PluginCapability::PayrollProviders.as_str().to_string()];
    let disabled = PluginInstall {
        id: Uuid::now_v7(),
        org_id,
        catalog_id: entry.id,
        slug: BUNDLED_GUSTO_SLUG.to_string(),
        version: BUNDLED_GUSTO_VERSION.to_string(),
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
    ensure_bundled_entry_synced(&mut ctx.tx, org_id, &enabled.version).await?;
    core_db::audit::insert(
        &mut *ctx.tx,
        &audit_event(
            org_id,
            actor.clone(),
            "plugin.installed",
            "plugin_install",
            &enabled.id.to_string(),
            json!({
                "slug": BUNDLED_GUSTO_SLUG,
                "version": BUNDLED_GUSTO_VERSION,
                "granted_capabilities": granted,
                "status": "disabled",
                "bundled": true,
                "module_digest": digest,
            }),
        ),
    )
    .await?;
    core_db::audit::insert(
        &mut *ctx.tx,
        &audit_event(
            org_id,
            actor.clone(),
            "plugin.install_updated",
            "plugin_install",
            &enabled.id.to_string(),
            json!({
                "install_id": enabled.id,
                "slug": BUNDLED_GUSTO_SLUG,
                "version": BUNDLED_GUSTO_VERSION,
                "status": "enabled",
                "granted_capabilities": granted,
                "bundled": true,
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

// --- the PayrollProvider bridge -------------------------------------------------

/// A [`PayrollProvider`] backed by an enabled, granted plugin surface entry.
pub struct PluginPayrollProvider {
    state: AppState,
    org_id: Uuid,
    descriptor: ProviderDescriptor,
    entry_key: String,
}

impl PluginPayrollProvider {
    pub fn from_descriptor(
        state: AppState,
        org_id: Uuid,
        descriptor: ProviderDescriptor,
    ) -> Option<Arc<Self>> {
        let entry_key = descriptor.plugin_entry_key.clone()?;
        Some(Arc::new(Self {
            state,
            org_id,
            descriptor,
            entry_key,
        }))
    }

    fn provider_metadata(&self) -> Value {
        let pay_types: Vec<Value> = self
            .descriptor
            .pay_types
            .iter()
            .map(|t| {
                json!({
                    "code": t.code,
                    "label": t.label,
                    "column": t.column,
                })
            })
            .collect();
        json!({
            "key": self.descriptor.key,
            "display_name": self.descriptor.display_name,
            "handoff_mode": self.descriptor.handoff_mode.as_str(),
            "worker_identifier_format": self.descriptor.worker_identifier_format.as_str(),
            "pay_types": pay_types,
        })
    }

    fn context_value(&self, ctx: &ProviderContext) -> Value {
        let mut credentials = Map::new();
        if !self.descriptor.secret_fields.is_empty() {
            for field in &self.descriptor.secret_fields {
                if let Some(value) = ctx.credentials.get(field) {
                    credentials.insert(field.clone(), Value::String(value.to_string()));
                }
            }
        }
        let mut out = Map::new();
        out.insert(
            "connection_id".into(),
            Value::String(ctx.connection_id.to_string()),
        );
        out.insert(
            "base_url".into(),
            ctx.base_url
                .as_ref()
                .map(|s| Value::String(s.clone()))
                .unwrap_or(Value::Null),
        );
        out.insert("settings".into(), ctx.settings.clone());
        if !credentials.is_empty() {
            out.insert("credentials".into(), Value::Object(credentials));
        }
        Value::Object(out)
    }

    fn request_params(
        &self,
        method: &str,
        ctx: &ProviderContext,
        extra: Map<String, Value>,
    ) -> Result<Value, ProviderError> {
        let mut root = Map::new();
        root.insert("method".into(), Value::String(method.to_string()));
        root.insert("provider".into(), self.provider_metadata());
        root.insert("context".into(), self.context_value(ctx));
        for (key, value) in extra {
            root.insert(key, value);
        }
        let params = Value::Object(root);
        let serialized = serde_json::to_vec(&params).map_err(|e| ProviderError::Configuration {
            detail: format!("could not serialize payroll provider request: {e}"),
        })?;
        if serialized.len() > plugin_host::abi::MAX_INPUT_BYTES {
            return Err(ProviderError::Validation {
                detail: Some(format!(
                    "payroll export payload is {} bytes, above the plugin input limit of {} bytes; shorten the period or reduce the mapping set — nothing was generated or truncated",
                    serialized.len(),
                    plugin_host::abi::MAX_INPUT_BYTES
                )),
            });
        }
        Ok(params)
    }

    async fn invoke_on_connection(
        &self,
        tx: &mut PgConnection,
        method: &str,
        params: &Value,
    ) -> Result<Value, ProviderError> {
        let mut egress = plugin_host::egress::NoHttpEgress;
        let call = plugin_host::exec::SurfaceCall {
            org_id: self.org_id,
            entry_key: &self.entry_key,
            surface: plugin_host::surface::SurfaceKind::PayrollProvider,
            params,
            ticket_id: None,
        };
        let outcome = plugin_host::exec::invoke_surface_with(
            tx,
            &self.state.pool,
            self.state.store.as_ref(),
            &self.state.plugin_pool,
            &mut egress,
            &call,
        )
        .await
        .map_err(|error| ProviderError::Unavailable {
            detail: Some(format!("payroll plugin invocation failed: {error}")),
        })?;
        outcome_reply(method, outcome)
    }

    async fn invoke(
        &self,
        method: &str,
        ctx: &ProviderContext,
        extra: Map<String, Value>,
    ) -> Result<Value, ProviderError> {
        let params = self.request_params(method, ctx, extra)?;
        let mut tx = self
            .state
            .pool
            .begin()
            .await
            .map_err(|e| ProviderError::Unavailable {
                detail: Some(format!("payroll plugin transaction could not start: {e}")),
            })?;
        core_db::set_org(&mut tx, self.org_id)
            .await
            .map_err(|e| ProviderError::Unavailable {
                detail: Some(format!("payroll plugin scope could not be set: {e}")),
            })?;
        let mut egress = plugin_host::egress::NoHttpEgress;
        let call = plugin_host::exec::SurfaceCall {
            org_id: self.org_id,
            entry_key: &self.entry_key,
            surface: plugin_host::surface::SurfaceKind::PayrollProvider,
            params: &params,
            ticket_id: None,
        };
        let outcome = match plugin_host::exec::invoke_surface_with(
            &mut tx,
            &self.state.pool,
            self.state.store.as_ref(),
            &self.state.plugin_pool,
            &mut egress,
            &call,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(ProviderError::Unavailable {
                    detail: Some(format!("payroll plugin invocation failed: {error}")),
                });
            }
        };
        // Persist the plugin audit row even when the guest refused the call.
        tx.commit().await.map_err(|e| ProviderError::Unavailable {
            detail: Some(format!("payroll plugin audit row did not commit: {e}")),
        })?;
        outcome_reply(method, outcome)
    }

    /// Mapping validation that runs inside the caller's transaction, so an
    /// export build holding the connection lock never waits for a second pool
    /// connection (which can starve the whole pool under concurrency).
    pub async fn validate_mappings_in_tx(
        &self,
        tx: &mut PgConnection,
        ctx: &ProviderContext,
        req: &MappingValidationRequest,
    ) -> Result<MappingValidationResult, ProviderError> {
        let params = self.request_params("validate_mappings", ctx, validate_mappings_extra(req))?;
        let reply = self
            .invoke_on_connection(tx, "validate_mappings", &params)
            .await?;
        Ok(parse_validate_mappings_reply(&reply))
    }

    /// Artifact generation that runs inside the caller's transaction, with the
    /// same pool-starvation guarantee as [`Self::validate_mappings_in_tx`].
    pub async fn generate_artifact_in_tx(
        &self,
        tx: &mut PgConnection,
        ctx: &ProviderContext,
        req: &ArtifactRequest<'_>,
    ) -> Result<GeneratedArtifact, ProviderError> {
        let params = self.request_params("generate_artifact", ctx, generate_artifact_extra(req))?;
        let reply = self
            .invoke_on_connection(tx, "generate_artifact", &params)
            .await?;
        parse_generated_artifact_reply(&reply)
    }
}

fn outcome_reply(
    method: &str,
    outcome: plugin_host::exec::SurfaceOutcome,
) -> Result<Value, ProviderError> {
    if outcome.outcome != plugin_host::abi::InvocationOutcome::Ok {
        return Err(map_refusal(outcome.reason, outcome.is_fault()));
    }
    let output = outcome.output.ok_or_else(|| ProviderError::Unavailable {
        detail: Some(format!(
            "payroll plugin `{method}` returned no reply payload"
        )),
    })?;
    let reply: Value = serde_json::from_slice(&output).map_err(|e| ProviderError::Unavailable {
        detail: Some(format!(
            "payroll plugin `{method}` returned malformed JSON: {e}"
        )),
    })?;
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(map_guest_error(&reply));
    }
    Ok(reply)
}

fn validate_mappings_extra(req: &MappingValidationRequest) -> Map<String, Value> {
    let mut extra = Map::new();
    extra.insert("workers".into(), workers_json(&req.workers));
    extra.insert("pay_codes".into(), pay_codes_json(&req.pay_codes));
    extra
}

fn parse_validate_mappings_reply(reply: &Value) -> MappingValidationResult {
    let issues: Vec<String> = reply
        .get("issues")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    MappingValidationResult {
        ok: issues.is_empty(),
        issues,
    }
}

fn generate_artifact_extra(req: &ArtifactRequest<'_>) -> Map<String, Value> {
    // Aggregate raw entries into per-worker/per-pay-code totals so the guest
    // receives no notes, timestamps, ticket references or emails and the
    // payload stays bounded well under the ABI 1 MiB input cap.
    let mut totals: BTreeMap<(String, String), i64> = BTreeMap::new();
    let mut display_names: BTreeMap<String, String> = BTreeMap::new();
    for entry in &req.dataset.entries {
        let user_id = entry.worker_id.to_string();
        display_names
            .entry(user_id.clone())
            .or_insert_with(|| entry.display_name.clone());
        let key = (user_id, entry.pay_code_key.clone());
        *totals.entry(key).or_insert(0) += entry.minutes;
    }
    for worker in &req.dataset.worker_totals {
        display_names
            .entry(worker.worker_id.to_string())
            .or_insert_with(|| worker.display_name.clone());
    }
    let workers: Vec<Value> = req
        .workers
        .iter()
        .map(|w| {
            let user_id = w.user_id.to_string();
            let display_name = w
                .provider_display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| display_names.get(&user_id).cloned())
                .unwrap_or_default();
            json!({
                "user_id": user_id,
                "provider_worker_id": w.provider_worker_id,
                "display_name": display_name,
            })
        })
        .collect();
    let totals_json: Vec<Value> = totals
        .into_iter()
        .map(|((user_id, pay_code_key), minutes)| {
            json!({
                "user_id": user_id,
                "pay_code_key": pay_code_key,
                "minutes": minutes,
            })
        })
        .collect();
    let dataset = json!({
        "period_from": req.dataset.period.from.to_string(),
        "period_to": req.dataset.period.to.to_string(),
        "timezone": req.dataset.period.timezone,
        "total_minutes": req.dataset.total_minutes,
        "worker_pay_code_totals": totals_json,
    });
    let mut extra = Map::new();
    extra.insert("workers".into(), Value::Array(workers));
    extra.insert("pay_codes".into(), pay_codes_json(req.pay_codes));
    extra.insert("dataset".into(), dataset);
    extra
}

fn parse_generated_artifact_reply(reply: &Value) -> Result<GeneratedArtifact, ProviderError> {
    let filename = reply
        .get("filename")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProviderError::Validation {
            detail: Some("payroll plugin returned no artifact filename".into()),
        })?;
    if filename.len() > 255
        || filename.contains(['/', '\\'])
        || filename.chars().any(char::is_control)
    {
        return Err(ProviderError::Validation {
            detail: Some("payroll plugin returned an invalid artifact filename".into()),
        });
    }
    let content = reply
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| ProviderError::Validation {
            detail: Some("payroll plugin returned no artifact content".into()),
        })?;
    let content_type = reply
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("text/csv; charset=utf-8")
        .to_string();
    let bytes = content.as_bytes().to_vec();
    if bytes.len() > plugin_host::abi::MAX_OUTPUT_BYTES {
        return Err(ProviderError::Validation {
            detail: Some(format!(
                "generated payroll artifact is {} bytes, above the plugin output limit of {} bytes; nothing was generated",
                bytes.len(),
                plugin_host::abi::MAX_OUTPUT_BYTES
            )),
        });
    }
    let sha256 = core_payroll::artifact_sha256(&bytes);
    Ok(GeneratedArtifact {
        filename: filename.to_string(),
        content_type,
        bytes,
        sha256,
    })
}

fn map_refusal(reason: Option<&'static str>, is_fault: bool) -> ProviderError {
    let code = reason.unwrap_or("plugin_worker_failed");
    match code {
        "plugin_capability_not_granted" => ProviderError::Configuration {
            detail: "the payroll provider plugin install does not hold the payroll.providers grant".into(),
        },
        "plugin_entry_unavailable" => ProviderError::Configuration {
            detail: "the payroll provider plugin surface entry is unavailable (install disabled, revoked or grant withdrawn)".into(),
        },
        "plugin_install_unavailable" => ProviderError::Configuration {
            detail: "the payroll provider plugin install is no longer present for this workspace".into(),
        },
        "plugin_manifest_unavailable" => ProviderError::Configuration {
            detail: "the payroll provider plugin manifest or pinned version is unavailable".into(),
        },
        "plugin_entry_schema_invalid" | "plugin_params_refused" => ProviderError::Validation {
            detail: Some(format!("payroll plugin refused the request ({code})")),
        },
        "plugin_input_too_large" | "plugin_output_too_large" => ProviderError::Validation {
            detail: Some(format!(
                "payroll plugin payload exceeded the 1 MiB ABI limit ({code}); nothing was truncated"
            )),
        },
        "plugin_rate_limited" => ProviderError::RateLimited {
            retry_after_secs: None,
            detail: Some("payroll provider plugin is rate limited".into()),
        },
        "plugin_install_quarantined" => ProviderError::Unavailable {
            detail: Some("payroll provider plugin install is quarantined".into()),
        },
        "plugin_runtime_disabled" => ProviderError::Unavailable {
            detail: Some("the plugin runtime is disabled in this deployment".into()),
        },
        "plugin_guest_trap" | "plugin_fuel_exhausted" | "plugin_wall_clock_exceeded" => {
            ProviderError::Unavailable {
                detail: Some(format!(
                    "payroll provider plugin failed while running ({code})"
                )),
            }
        }
        other => ProviderError::Unavailable {
            detail: Some(format!(
                "payroll provider plugin could not run ({other}){}",
                if is_fault { "; worker fault" } else { "" }
            )),
        },
    }
}

fn map_guest_error(reply: &Value) -> ProviderError {
    let error = reply.get("error").cloned().unwrap_or(Value::Null);
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("provider_rejected");
    let detail = error
        .get("detail")
        .and_then(Value::as_str)
        .map(str::to_string);
    let retry_after_secs = error.get("retry_after_secs").and_then(Value::as_u64);
    match code {
        "auth_failed" => ProviderError::Auth { detail },
        "configuration_error" => ProviderError::Configuration {
            detail: detail.unwrap_or_else(|| "payroll provider configuration is invalid".into()),
        },
        "validation_rejected" => ProviderError::Validation { detail },
        "provider_rejected" => ProviderError::Rejected { detail },
        "rate_limited" => ProviderError::RateLimited {
            retry_after_secs,
            detail,
        },
        "provider_unavailable" => ProviderError::Unavailable { detail },
        "network_failed" => ProviderError::Network {
            detail: detail.unwrap_or_else(|| "payroll provider network failure".into()),
        },
        other => ProviderError::Rejected {
            detail: Some(format!(
                "{other}: {}",
                detail.unwrap_or_else(|| "payroll provider plugin refused the call".into())
            )),
        },
    }
}

fn workers_json(workers: &[core_payroll::WorkerMapping]) -> Value {
    Value::Array(
        workers
            .iter()
            .map(|w| {
                json!({
                    "user_id": w.user_id.to_string(),
                    "provider_worker_id": w.provider_worker_id,
                    "provider_display_name": w.provider_display_name,
                    "provider_status": w.provider_status,
                })
            })
            .collect(),
    )
}

fn pay_codes_json(codes: &[core_payroll::PayCodeMapping]) -> Value {
    Value::Array(
        codes
            .iter()
            .map(|c| {
                json!({
                    "source_key": c.source_key,
                    "provider_pay_code": c.provider_pay_code,
                    "provider_label": c.provider_label,
                })
            })
            .collect(),
    )
}

#[async_trait::async_trait]
impl PayrollProvider for PluginPayrollProvider {
    fn key(&self) -> &str {
        &self.descriptor.key
    }

    fn display_name(&self) -> &str {
        &self.descriptor.display_name
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            handoff: match self.descriptor.handoff_mode {
                SurfacePayrollHandoff::FileArtifact => HandoffMode::FileArtifact,
                SurfacePayrollHandoff::ApiSubmission => HandoffMode::ApiSubmission,
            },
            supports_connection_test: self.descriptor.supports_connection_test,
            supports_mapping_validation: self.descriptor.supports_mapping_validation,
            supports_status_reconciliation: self.descriptor.supports_status_reconciliation,
            supports_worker_refresh: self.descriptor.supports_worker_refresh,
        }
    }

    async fn test_connection(
        &self,
        ctx: &ProviderContext,
    ) -> Result<ConnectionTestResult, ProviderError> {
        let reply = self.invoke("test_connection", ctx, Map::new()).await?;
        let detail = reply
            .get("detail")
            .and_then(Value::as_str)
            .unwrap_or("payroll provider plugin accepted the configuration")
            .to_string();
        let account = reply
            .get("account")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(ConnectionTestResult {
            ok: true,
            detail,
            account,
        })
    }

    async fn validate_mappings(
        &self,
        ctx: &ProviderContext,
        req: &MappingValidationRequest,
    ) -> Result<MappingValidationResult, ProviderError> {
        let reply = self
            .invoke("validate_mappings", ctx, validate_mappings_extra(req))
            .await?;
        Ok(parse_validate_mappings_reply(&reply))
    }

    async fn generate_artifact(
        &self,
        ctx: &ProviderContext,
        req: &ArtifactRequest<'_>,
    ) -> Result<GeneratedArtifact, ProviderError> {
        let reply = self
            .invoke("generate_artifact", ctx, generate_artifact_extra(req))
            .await?;
        parse_generated_artifact_reply(&reply)
    }

    async fn submit(
        &self,
        ctx: &ProviderContext,
        req: &SubmissionRequest<'_>,
    ) -> Result<SubmissionReceipt, ProviderError> {
        let mut extra = Map::new();
        extra.insert(
            "idempotency_key".into(),
            Value::String(req.idempotency_key.to_string()),
        );
        let reply = self.invoke("submit", ctx, extra).await?;
        Ok(SubmissionReceipt {
            provider_reference: reply
                .get("provider_reference")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            status: reply
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("submitted")
                .to_string(),
            detail: reply
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }

    async fn fetch_status(
        &self,
        ctx: &ProviderContext,
        provider_reference: &str,
    ) -> Result<ProviderStatus, ProviderError> {
        let mut extra = Map::new();
        extra.insert(
            "provider_reference".into(),
            Value::String(provider_reference.to_string()),
        );
        let reply = self.invoke("fetch_status", ctx, extra).await?;
        let state_value = reply.get("state").cloned().unwrap_or(Value::Null);
        let state: ProviderStatusState =
            serde_json::from_value(state_value).unwrap_or(ProviderStatusState::Unknown);
        Ok(ProviderStatus {
            provider_reference: reply
                .get("provider_reference")
                .and_then(Value::as_str)
                .unwrap_or(provider_reference)
                .to_string(),
            state,
            detail: reply
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLDEN_CSV: &str =
        include_str!("../../../../plugins/wasm/gusto-payroll/tests/golden/gusto-smart-import.csv");
    const GOLDEN_SHA256: &str = "27eb621d7b6ba3419abb8476a44a09ae4b3fe32ff0ba2ad8d3724f746b811b22";

    #[test]
    fn bundled_manifest_and_module_pin_agree() {
        let manifest = bundled_gusto_manifest().expect("bundled manifest validates");
        let digest = core_payroll::artifact_sha256(BUNDLED_GUSTO_MODULE);
        assert_eq!(digest, BUNDLED_GUSTO_MODULE_SHA256);
        let descriptor = descriptor_from_manifest(&manifest, true).expect("gusto declaration");
        assert_eq!(descriptor.key, "gusto");
        assert_eq!(descriptor.handoff_mode, SurfacePayrollHandoff::FileArtifact);
        assert!(descriptor.secret_fields.is_empty());
        assert_eq!(
            descriptor.worker_identifier_format,
            SurfacePayrollWorkerIdFormat::Alphanumeric
        );
        assert_eq!(
            descriptor.plugin_entry_key.as_deref(),
            Some("plugin.gusto-payroll.gusto")
        );
        let columns: Vec<&str> = descriptor
            .pay_types
            .iter()
            .map(|t| t.column.as_str())
            .collect();
        assert_eq!(
            columns,
            vec![
                "Regular Hours",
                "Overtime Hours",
                "Double Overtime Hours",
                "Vacation Hours",
                "Sick Hours",
                "Holiday Hours"
            ]
        );
        assert_eq!(
            core_payroll::artifact_sha256(GOLDEN_CSV.as_bytes()),
            GOLDEN_SHA256
        );
    }

    #[test]
    fn descriptor_validation_checks_worker_ids_and_pay_types() {
        let manifest = bundled_gusto_manifest().expect("manifest");
        let descriptor = descriptor_from_manifest(&manifest, true).expect("descriptor");
        assert!(validate_worker_id(&descriptor, "7757869431").is_ok());
        assert!(validate_worker_id(&descriptor, "5G9934").is_ok());
        assert!(validate_worker_id(&descriptor, "Maria Lopez").is_err());
        assert!(validate_worker_id(&descriptor, "5G-9934").is_err());
        assert!(validate_worker_id(&descriptor, "").is_err());
        assert!(validate_pay_code(&descriptor, "regular").is_ok());
        let err = validate_pay_code(&descriptor, "tips").expect_err("unknown code refused");
        assert!(err.contains("regular"), "allowed codes are named: {err}");
    }

    fn bundled_catalog_entry(origin_org_id: Option<Uuid>) -> PluginCatalogEntry {
        let now = chrono::Utc::now();
        PluginCatalogEntry {
            id: Uuid::now_v7(),
            slug: BUNDLED_GUSTO_SLUG.to_string(),
            name: "Gusto Payroll".into(),
            description: "bundled provider".into(),
            publisher: "Marula".into(),
            origin_org_id,
            latest_version: Some(BUNDLED_GUSTO_VERSION.to_string()),
            interface_version: PLUGIN_RUNTIME_INTERFACE_VERSION,
            revoked_at: None,
            revoked_reason: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn existing_bundled_install_rejects_workspace_owned_catalog_entry() {
        let workspace_owned = bundled_catalog_entry(Some(Uuid::now_v7()));
        let err = match ensure_existing_bundled_catalog_owned(&workspace_owned, workspace_owned.id)
        {
            Ok(()) => panic!("workspace-owned catalog entry must be refused"),
            Err(error) => error,
        };
        assert!(matches!(err, ApiError::Conflict(_)), "{err:?}");

        let core_owned = bundled_catalog_entry(None);
        ensure_existing_bundled_catalog_owned(&core_owned, core_owned.id)
            .expect("Core-owned catalog entry is accepted");

        let mismatched = bundled_catalog_entry(None);
        let err = match ensure_existing_bundled_catalog_owned(&mismatched, Uuid::now_v7()) {
            Ok(()) => panic!("catalog identity mismatch must be refused"),
            Err(error) => error,
        };
        assert!(matches!(err, ApiError::Conflict(_)), "{err:?}");
    }

    #[test]
    fn provider_settings_validate_declared_fields_and_keep_legacy_providers() {
        let descriptor = ProviderDescriptor {
            key: "adp".into(),
            display_name: "ADP".into(),
            description: "file".into(),
            setup_guidance: String::new(),
            worker_identifier_label: "File #".into(),
            worker_identifier_hint: String::new(),
            pay_code_hint: String::new(),
            handoff_mode: SurfacePayrollHandoff::FileArtifact,
            supports_connection_test: true,
            supports_mapping_validation: true,
            supports_status_reconciliation: false,
            supports_worker_refresh: false,
            secret_fields: Vec::new(),
            settings_fields: vec![
                ProviderSettingField {
                    key: "company_code".into(),
                    label: "Company code".into(),
                    hint: "3 characters".into(),
                    required: true,
                    default: None,
                    format: ProviderSettingFormat::Alphanumeric,
                    min_len: 3,
                    max_len: 3,
                    uppercase: true,
                },
                ProviderSettingField {
                    key: "pay_number".into(),
                    label: "Pay number".into(),
                    hint: String::new(),
                    required: false,
                    default: Some("1".into()),
                    format: ProviderSettingFormat::Digits,
                    min_len: 1,
                    max_len: 2,
                    uppercase: false,
                },
                ProviderSettingField {
                    key: "batch_id".into(),
                    label: "Batch ID".into(),
                    hint: String::new(),
                    required: false,
                    default: None,
                    format: ProviderSettingFormat::Alphanumeric,
                    min_len: 1,
                    max_len: 6,
                    uppercase: false,
                },
            ],
            pay_types: Vec::new(),
            worker_identifier_format: SurfacePayrollWorkerIdFormat::Text,
            bundled: false,
            plugin_entry_key: None,
        };
        let normalized = validate_provider_settings(
            &descriptor,
            &json!({ "company_code": " ab1 ", "pay_number": "", "batch_id": "" }),
        )
        .expect("valid settings");
        assert_eq!(
            normalized,
            json!({ "company_code": "AB1", "pay_number": "1" })
        );
        let missing = validate_provider_settings(&descriptor, &json!({}))
            .expect_err("missing required setting");
        assert!(missing.to_string().contains("company_code"), "{missing}");
        let unknown = validate_provider_settings(
            &descriptor,
            &json!({ "company_code": "AB1", "secret": "x" }),
        )
        .expect_err("unknown key refused");
        assert!(unknown.to_string().contains("unknown setting"), "{unknown}");
        let comma = validate_provider_settings(&descriptor, &json!({ "company_code": "A,B" }))
            .expect_err("comma refused");
        assert!(comma.to_string().contains("commas"), "{comma}");
        let shape = validate_provider_settings(&descriptor, &json!({ "company_code": "AB!" }))
            .expect_err("shape refused");
        assert!(
            shape.to_string().contains("ASCII letters or digits"),
            "{shape}"
        );

        // Providers without declared fields keep the permissive legacy map.
        assert!(generic_csv_descriptor().settings_fields.is_empty());
        assert!(stub_api_descriptor().settings_fields.is_empty());
        assert_eq!(
            validate_provider_settings(
                &generic_csv_descriptor(),
                &json!({ "include_notes": true })
            )
            .expect("legacy setting"),
            json!({ "include_notes": true })
        );
    }

    #[test]
    fn guest_errors_map_onto_the_foundation_taxonomy() {
        let err = map_guest_error(&json!({
            "ok": false,
            "error": {"code": "validation_rejected", "detail": "bad input"}
        }));
        assert_eq!(err.code(), "validation_rejected");
        assert_eq!(err.detail().as_deref(), Some("bad input"));
        let err = map_guest_error(&json!({
            "ok": false,
            "error": {"code": "configuration_error", "detail": "file only"}
        }));
        assert_eq!(err.code(), "configuration_error");
        let err = map_refusal(Some("plugin_output_too_large"), false);
        assert_eq!(err.code(), "validation_rejected");
        assert!(err.detail().unwrap().contains("1 MiB"));
        let err = map_refusal(Some("plugin_guest_trap"), true);
        assert_eq!(err.code(), "provider_unavailable");
    }
}
