//! Payroll exports — approved-time export foundation (issue #526).
//!
//! Purpose: the HTTP surface over `core-payroll` and the payroll ledger.
//! Providers catalogue, connections (sealed write-only credentials),
//! worker/pay-code mappings and mapping health, the read-only period preview,
//! the immutable export run ledger (create / submit / retry / list / get),
//! and the authenticated artifact download.
//!
//! Boundary: Marula exports APPROVED TIME. It does not run payroll, calculate
//! withholding or taxes, make direct deposits, or file payroll returns.
//!
//! Security posture:
//!   * payroll carries people's hours and identifiers, so every handler
//!     checks its own `payroll:read` or `payroll:manage` permission — never a
//!     generic admin grant. Custom roles can hold either key; the closed
//!     API-key scope vocabulary deliberately has no payroll scope;
//!   * credentials are write-only: sealed with the existing MRSE1 envelope,
//!     AAD-bound to `(org_id, connection_id, provider_key)`, never returned,
//!     never logged, never placed in an event or audit document. An
//!     unreadable sealed document fails closed (`secrets_unreadable`, typed
//!     409 on operations that need the credential);
//!   * every table is org-scoped with RLS; every mutation runs in an
//!     org-bound transaction;
//!   * creation, submission and retry ride the instant-first idempotency
//!     envelope so double-clicks and retries cannot create or submit the same
//!     export twice;
//!   * artifacts are downloaded only through an authenticated `payroll:manage`
//!     request (no bare signed link) and every download writes an audit row
//!     and a `payroll.export_downloaded` event.
//!
//! Non-purpose: no payroll calculation, no scheduled/automatic submission,
//! no provider-specific credential refresh, no bare signed download links.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::instant::{self, InstantClaim, MutationOutcome};
use crate::org_tx::{self, OrgTx};
use crate::routes::payroll_plugin;
use crate::state::AppState;
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, Extensions, StatusCode},
    response::Response,
    Json,
};
use chrono::{DateTime, NaiveDate, Utc};
use core_db::payroll::{
    NewPayrollConnection, NewPayrollRun, PayCodeMappingRow, PayCodeMappingUpsert,
    PayrollConnectionRow, PayrollConnectionUpdate, PayrollRunRow, RunFilters, WorkerMappingRow,
    WorkerMappingUpsert,
};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::events::{self, types};
use core_domain::policy::Permission;
use core_payroll::{
    assemble_dataset, dataset_diff, offered_pay_code_keys, validate_mappings, ArtifactRequest,
    ConnectionTestResult as CoreConnectionTestResult, DatasetDiff, FixturePayrollProvider,
    GeneratedArtifact, GenericCsvProvider, HandoffMode, MappingRefusal, PayCodeMapping,
    PayrollDataset, PayrollError, PayrollProvider, ProviderContext, ProviderContextCreds,
    ProviderStatusState, SourceTimeEntry, SubmissionRequest, WorkerMapping,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, OnceLock};
use utoipa::ToSchema;
use uuid::Uuid;

const ENTITY_CONNECTION: &str = "payroll_connection";
const ENTITY_MAPPING: &str = "payroll_mapping";
const ENTITY_RUN: &str = "payroll_export_run";

const MAX_LABEL: usize = 120;
const MAX_BASE_URL: usize = 2048;
const MAX_SETTINGS_BYTES: usize = 16 * 1024;
const MAX_SECRET_FIELDS: usize = 32;
const MAX_SECRET_KEY_LEN: usize = 64;
const MAX_SECRET_VALUE_LEN: usize = 4096;
const MAX_PROVIDER_WORKER_ID: usize = 200;
const MAX_PROVIDER_PAY_CODE: usize = 120;
const MAX_SOURCE_KEY: usize = 80;
const MAX_RUNS: i64 = 200;
const DEFAULT_TIMEZONE_SETTING: &str = "general.default_timezone";

fn read_perm() -> Permission {
    Permission::ViewPayrollExports
}
fn manage_perm() -> Permission {
    Permission::ManagePayrollExports
}

// --- provider registry ---------------------------------------------------------

pub fn fixture_provider() -> Arc<FixturePayrollProvider> {
    static STUB: OnceLock<Arc<FixturePayrollProvider>> = OnceLock::new();
    STUB.get_or_init(|| Arc::new(FixturePayrollProvider::new()))
        .clone()
}

/// Built-in providers available in this process. `generic_csv` ships
/// everywhere; `stub_api` is the deterministic test provider and is registered
/// only when the process runs with `dev_tools` on (local/dev/e2e), never in
/// production. Plugin-provided providers are resolved through
/// `payroll_plugin` from enabled, granted plugin installs.
fn builtin_provider(state: &AppState, key: &str) -> Option<Arc<dyn PayrollProvider>> {
    match key {
        "generic_csv" => Some(Arc::new(GenericCsvProvider::new())),
        "stub_api" if state.config.dev_tools => Some(fixture_provider()),
        _ => None,
    }
}

struct ResolvedProvider {
    provider: Arc<dyn PayrollProvider>,
}

/// Resolves a provider for one org: a built-in when the key matches, else the
/// org's enabled plugin install holding the `payroll.providers` grant. The
/// plugin handle is kept beside the trait object so callers inside a
/// transaction can invoke it on that connection instead of acquiring a second
/// pool connection.
async fn resolve_provider(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    org_id: Uuid,
    key: &str,
    provider_entry_key: Option<&str>,
) -> ApiResult<Option<ResolvedProvider>> {
    let Some(entry_key) = provider_entry_key else {
        return Ok(builtin_provider(state, key).map(|provider| ResolvedProvider { provider }));
    };
    let descriptor = payroll_plugin::resolve_plugin_descriptor(tx, org_id, key, entry_key).await?;
    Ok(descriptor.and_then(|d| {
        let plugin =
            payroll_plugin::PluginPayrollProvider::from_descriptor(state.clone(), org_id, d)?;
        let provider: Arc<dyn PayrollProvider> = plugin.clone();
        Some(ResolvedProvider { provider })
    }))
}

fn provider_view(descriptor: payroll_plugin::ProviderDescriptor) -> PayrollProviderView {
    PayrollProviderView {
        key: descriptor.key,
        display_name: descriptor.display_name,
        description: descriptor.description,
        setup_guidance: descriptor.setup_guidance,
        worker_identifier_label: descriptor.worker_identifier_label,
        worker_identifier_hint: descriptor.worker_identifier_hint,
        pay_code_hint: descriptor.pay_code_hint,
        handoff_mode: descriptor.handoff_mode.as_str().to_string(),
        supports_connection_test: descriptor.supports_connection_test,
        supports_mapping_validation: descriptor.supports_mapping_validation,
        supports_status_reconciliation: descriptor.supports_status_reconciliation,
        supports_worker_refresh: descriptor.supports_worker_refresh,
        secret_fields: descriptor.secret_fields,
        settings_fields: descriptor
            .settings_fields
            .into_iter()
            .map(|f| PayrollSettingFieldView {
                key: f.key,
                label: f.label,
                hint: f.hint,
                required: f.required,
                default: f.default,
                format: f.format.as_str().to_string(),
                min_len: f.min_len,
                max_len: f.max_len,
                uppercase: f.uppercase,
            })
            .collect(),
        pay_types: descriptor
            .pay_types
            .into_iter()
            .map(|t| PayrollPayTypeView {
                code: t.code,
                label: t.label,
                column: t.column,
            })
            .collect(),
        worker_identifier_format: descriptor.worker_identifier_format.as_str().to_string(),
        bundled: descriptor.bundled,
    }
}

fn validate_secret_fields_for_descriptor(
    descriptor: &payroll_plugin::ProviderDescriptor,
    secrets: &BTreeMap<String, String>,
) -> ApiResult<()> {
    for (field, value) in secrets {
        if !descriptor.secret_fields.contains(field) {
            let detail = if descriptor.secret_fields.is_empty() {
                format!(
                    "{} is a file-only provider and accepts no stored credentials",
                    descriptor.display_name
                )
            } else {
                format!(
                    "credential field {field:?} is not accepted by {}; accepted fields: {}",
                    descriptor.display_name,
                    descriptor.secret_fields.join(", ")
                )
            };
            return Err(ApiError::Validation(detail));
        }
        for binding in descriptor
            .credential_bindings
            .iter()
            .filter(|binding| binding.field == *field)
        {
            match binding.value_format {
                core_domain::entities::plugins::SurfacePayrollCredentialFormat::HeaderValue => {
                    if value.contains(['\r', '\n', '\0']) {
                        return Err(ApiError::Validation(format!(
                            "credential field {field:?} cannot contain control characters"
                        )));
                    }
                    if binding.prefix.len() + value.len() > 4096 {
                        return Err(ApiError::Validation(format!(
                            "credential field {field:?} is too long to send as an HTTP header"
                        )));
                    }
                }
                core_domain::entities::plugins::SurfacePayrollCredentialFormat::Token => {
                    if value.is_empty()
                        || value.len() > 4096 - binding.prefix.len()
                        || !value.bytes().all(|b| (0x21..=0x7e).contains(&b))
                    {
                        return Err(ApiError::Validation(format!(
                            "credential field {field:?} must be a printable ASCII token without spaces or control characters"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

// --- wire structs --------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ProviderCatalogResponse {
    pub providers: Vec<PayrollProviderView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayrollPayTypeView {
    pub code: String,
    pub label: String,
    pub column: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayrollSettingFieldView {
    pub key: String,
    pub label: String,
    pub hint: String,
    pub required: bool,
    pub default: Option<String>,
    /// `text` | `alphanumeric` | `digits`
    pub format: String,
    pub min_len: usize,
    pub max_len: usize,
    pub uppercase: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PayrollProviderView {
    pub key: String,
    pub display_name: String,
    pub description: String,
    pub setup_guidance: String,
    pub worker_identifier_label: String,
    pub worker_identifier_hint: String,
    pub pay_code_hint: String,
    /// `file_artifact` | `api_submission`.
    pub handoff_mode: String,
    pub supports_connection_test: bool,
    pub supports_mapping_validation: bool,
    pub supports_status_reconciliation: bool,
    pub supports_worker_refresh: bool,
    /// Names of credential fields this provider reads. Values are never
    /// returned anywhere.
    pub secret_fields: Vec<String>,
    /// Non-secret provider setup fields rendered by the generic settings form.
    pub settings_fields: Vec<PayrollSettingFieldView>,
    /// Allowed provider pay types/columns (empty for providers that accept
    /// arbitrary pay codes).
    pub pay_types: Vec<PayrollPayTypeView>,
    /// `text` | `digits` | `alphanumeric`.
    pub worker_identifier_format: String,
    /// True when the provider is shipped inside the Core binary.
    pub bundled: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PayrollConnectionView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub provider_key: String,
    pub provider_name: String,
    pub label: String,
    pub base_url: Option<String>,
    pub settings: Value,
    /// Names only — the credential values are write-only.
    pub secrets_set: Vec<String>,
    /// True when a sealed credential document exists but cannot be opened
    /// with this server's key. Operations that need the credential refuse.
    pub secrets_unreadable: bool,
    pub mapping_version: i32,
    pub worker_mapping_count: i64,
    pub pay_code_mapping_count: i64,
    pub run_count: i64,
    /// `unconfigured` | `connected` | `error`.
    pub status: String,
    pub status_detail: Option<String>,
    pub last_tested_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PayrollCreateConnectionRequest {
    pub provider_key: String,
    pub label: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub settings: Option<Value>,
    /// Credential values keyed by field name. Write-only: never returned,
    /// never logged.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub secrets: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PayrollUpdateConnectionRequest {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub settings: Option<Value>,
    /// Replaces the whole credential document when present. Write-only.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub secrets: Option<BTreeMap<String, String>>,
    /// Remove the stored credential document.
    #[serde(default)]
    pub clear_secrets: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PayrollTestConnectionResponse {
    pub ok: bool,
    pub detail: String,
    pub account: Option<String>,
    /// `connected` | `error`.
    pub status: String,
    pub tested_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkerView {
    #[schema(value_type = uuid::Uuid)]
    pub user_id: Uuid,
    pub display_name: String,
    pub email: String,
    pub provider_worker_id: String,
    pub provider_display_name: Option<String>,
    pub provider_status: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct WorkerMappingListResponse {
    pub mapping_version: i32,
    pub mappings: Vec<WorkerView>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertWorkerMappingRequest {
    pub provider_worker_id: String,
    #[serde(default)]
    pub provider_display_name: Option<String>,
    #[serde(default)]
    pub provider_status: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct WorkerMappingMutation {
    pub mapping_version: i32,
    pub mapping: WorkerView,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayCodeMappingView {
    pub source_key: String,
    pub provider_pay_code: String,
    pub provider_label: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PayCodeMappingListResponse {
    pub mapping_version: i32,
    pub mappings: Vec<PayCodeMappingView>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpsertPayCodeMappingRequest {
    pub provider_pay_code: String,
    #[serde(default)]
    pub provider_label: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PayCodeMappingMutation {
    pub mapping_version: i32,
    pub mapping: PayCodeMappingView,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct StaffLiteView {
    #[schema(value_type = uuid::Uuid)]
    pub user_id: Uuid,
    pub display_name: String,
    pub email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayCodeOptionView {
    pub key: String,
    pub label: String,
    pub standard: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct MappingHealthResponse {
    pub mapping_version: i32,
    pub unmapped_workers: Vec<StaffLiteView>,
    pub unmapped_pay_codes: Vec<PayCodeOptionView>,
    pub pay_code_options: Vec<PayCodeOptionView>,
    /// Provider-specific mapping guidance and allowed pay types.
    pub provider_key: String,
    pub provider_name: String,
    pub worker_identifier_label: String,
    pub worker_identifier_hint: String,
    pub pay_code_hint: String,
    pub worker_identifier_format: String,
    pub pay_types: Vec<PayrollPayTypeView>,
    pub settings_fields: Vec<PayrollSettingFieldView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ExcludedStatusView {
    pub entries: i64,
    pub minutes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ExcludedCountsView {
    pub draft: ExcludedStatusView,
    pub submitted: ExcludedStatusView,
    pub rejected: ExcludedStatusView,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PreviewEntryView {
    #[schema(value_type = uuid::Uuid)]
    pub entry_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub user_id: Uuid,
    pub display_name: String,
    pub email: String,
    pub work_date: String,
    pub started_at: DateTime<Utc>,
    pub minutes: i64,
    pub billable: bool,
    pub work_type: Option<String>,
    pub category_label: Option<String>,
    pub pay_code_key: String,
    pub notes: Option<String>,
    pub reference: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct WorkerTotalView {
    #[schema(value_type = uuid::Uuid)]
    pub user_id: Uuid,
    pub display_name: String,
    pub minutes: i64,
    pub entries: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PayCodeTotalView {
    pub pay_code_key: String,
    pub minutes: i64,
    pub entries: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UnmappedWorkerView {
    #[schema(value_type = uuid::Uuid)]
    pub user_id: Uuid,
    pub display_name: String,
    pub email: String,
    pub entry_ids: Vec<Uuid>,
    pub minutes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UnmappedPayCodeView {
    pub source_key: String,
    pub entry_ids: Vec<Uuid>,
    pub minutes: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct MappingRefusalView {
    pub unmapped_workers: Vec<UnmappedWorkerView>,
    pub unmapped_pay_codes: Vec<UnmappedPayCodeView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DatasetView {
    pub schema_version: u32,
    pub period_from: NaiveDate,
    pub period_to: NaiveDate,
    pub timezone: String,
    pub period_start_utc: DateTime<Utc>,
    pub period_end_utc: DateTime<Utc>,
    pub entries: Vec<PreviewEntryView>,
    pub excluded_counts: ExcludedCountsView,
    pub worker_totals: Vec<WorkerTotalView>,
    pub pay_code_totals: Vec<PayCodeTotalView>,
    pub total_minutes: i64,
    pub total_entries: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EntryChangeView {
    #[schema(value_type = uuid::Uuid)]
    pub entry_id: Uuid,
    pub kind: String,
    pub before_minutes: Option<i64>,
    pub after_minutes: Option<i64>,
    pub before_pay_code_key: Option<String>,
    pub after_pay_code_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DatasetDiffView {
    pub added_entries: i64,
    pub removed_entries: i64,
    pub changed_entries: i64,
    pub minutes_delta: i64,
    pub before_total_minutes: i64,
    pub after_total_minutes: i64,
    pub changes: Vec<EntryChangeView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct MappingSnapshotView {
    pub mapping_version: i32,
    pub workers: Vec<WorkerView>,
    pub pay_codes: Vec<PayCodeMappingView>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PreviewResponse {
    #[schema(value_type = uuid::Uuid)]
    pub connection_id: Uuid,
    pub provider_key: String,
    pub mapping_version: i32,
    pub dataset: DatasetView,
    pub unmapped: MappingRefusalView,
}

#[derive(Debug, Deserialize, ToSchema, utoipa::IntoParams)]
pub struct PayrollPreviewQuery {
    pub connection_id: Uuid,
    pub period_from: NaiveDate,
    pub period_to: NaiveDate,
    /// IANA timezone; defaults to the org's `general.default_timezone`
    /// setting, then UTC.
    pub timezone: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct CreateRunRequest {
    #[serde(flatten)]
    pub instant: instant::MutationParams,
    pub connection_id: Uuid,
    pub period_from: NaiveDate,
    pub period_to: NaiveDate,
    /// IANA timezone; defaults to the org's `general.default_timezone`
    /// setting, then UTC.
    #[serde(default)]
    pub timezone: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct SubmitRunRequest {
    #[serde(flatten)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct RunSummaryView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub connection_id: Uuid,
    pub connection_label: String,
    pub provider_key: String,
    pub period_from: NaiveDate,
    pub period_to: NaiveDate,
    pub timezone: String,
    /// `draft` | `ready` | `submitted` | `succeeded` | `held` | `failed`.
    pub status: String,
    pub run_version: i32,
    pub total_minutes: i64,
    pub total_entries: i32,
    pub total_workers: i32,
    pub content_hash: Option<String>,
    pub provider_reference: Option<String>,
    pub error_code: Option<String>,
    pub error_detail: Option<String>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub retry_of_run_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub previous_run_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub submitted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PayrollRunDetailView {
    #[serde(flatten)]
    pub summary: RunSummaryView,
    pub artifact_filename: Option<String>,
    pub has_artifact: bool,
    pub mapping_version: i32,
    pub dataset: DatasetView,
    pub mappings: MappingSnapshotView,
    pub refusal: Option<MappingRefusalView>,
    pub diff: Option<DatasetDiffView>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct RunMutationResponse {
    #[serde(flatten)]
    pub run: PayrollRunDetailView,
    pub mutation: instant::MutationMeta,
}

#[derive(Debug, Deserialize, ToSchema, utoipa::IntoParams)]
pub struct PayrollRunListQuery {
    pub connection_id: Option<Uuid>,
    #[param(pattern = "^(draft|ready|submitted|succeeded|held|failed)$")]
    pub status: Option<String>,
    pub period_from: Option<NaiveDate>,
    pub period_to: Option<NaiveDate>,
    /// Page size (1–200, default 50).
    pub limit: Option<i64>,
    /// Offset into the newest-first history (default 0).
    pub offset: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PayrollRunListResponse {
    pub runs: Vec<RunSummaryView>,
    pub total: i64,
    pub limit: i64,
    pub offset: i64,
}

// --- views & conversions -------------------------------------------------------

fn connection_aad(org_id: Uuid, connection_id: Uuid, provider_key: &str) -> Vec<u8> {
    format!("payroll-connection:{org_id}:{connection_id}:{provider_key}").into_bytes()
}

fn open_secrets_map(
    key: &crate::config::SecretKey,
    aad: &[u8],
    sealed: Option<&[u8]>,
) -> Result<BTreeMap<String, String>, ()> {
    let Some(bytes) = sealed else {
        return Ok(BTreeMap::new());
    };
    let plain = crate::crypto::open_with_aad(key, bytes, aad).map_err(|_| ())?;
    serde_json::from_slice::<BTreeMap<String, String>>(&plain).map_err(|_| ())
}

fn seal_secrets_map(
    key: &crate::config::SecretKey,
    aad: &[u8],
    map: &BTreeMap<String, String>,
) -> ApiResult<Option<Vec<u8>>> {
    validate_secret_map(map)?;
    if map.is_empty() {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(map).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("sealing payroll credential failed: {e}"))
    })?;
    crate::crypto::seal_with_aad(key, &bytes, aad)
        .map(Some)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("sealing payroll credential failed: {e}")))
}

fn validate_secret_map(map: &BTreeMap<String, String>) -> ApiResult<()> {
    if map.len() > MAX_SECRET_FIELDS {
        return Err(ApiError::Validation(format!(
            "at most {MAX_SECRET_FIELDS} credential fields are allowed"
        )));
    }
    for (name, value) in map {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed != name
            || trimmed.len() > MAX_SECRET_KEY_LEN
            || !trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(ApiError::Validation(format!(
                "credential field name {name:?} must be 1-{MAX_SECRET_KEY_LEN} characters of ASCII letters, digits, `_` or `-`, with no surrounding whitespace"
            )));
        }
        if value.len() > MAX_SECRET_VALUE_LEN {
            return Err(ApiError::Validation(format!(
                "credential field {name:?} is too long (max {MAX_SECRET_VALUE_LEN} characters)"
            )));
        }
        if value.trim().is_empty() {
            return Err(ApiError::Validation(format!(
                "credential field {name:?} must not be blank"
            )));
        }
    }
    Ok(())
}

fn validate_label(label: &str) -> ApiResult<String> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_LABEL {
        return Err(ApiError::Validation(format!(
            "label must be 1-{MAX_LABEL} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_base_url(base_url: Option<&str>) -> ApiResult<Option<String>> {
    let Some(raw) = base_url else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_BASE_URL
        || !(trimmed.starts_with("http://") || trimmed.starts_with("https://"))
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ApiError::Validation(
            "base_url must be an http(s) URL of at most 2048 characters".into(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_settings(settings: &Value) -> ApiResult<()> {
    if !settings.is_object() {
        return Err(ApiError::Validation(
            "settings must be a JSON object of non-secret configuration".into(),
        ));
    }
    let encoded = serde_json::to_vec(settings)
        .map_err(|e| ApiError::Validation(format!("settings are not serializable: {e}")))?;
    if encoded.len() > MAX_SETTINGS_BYTES {
        return Err(ApiError::Validation(format!(
            "settings are too large (max {MAX_SETTINGS_BYTES} bytes)"
        )));
    }
    Ok(())
}

async fn connection_view(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    org_id: Uuid,
    row: &PayrollConnectionRow,
) -> ApiResult<PayrollConnectionView> {
    let provider_name = payroll_plugin::find_descriptor_for_connection(
        state,
        &mut *tx,
        org_id,
        &row.provider_key,
        row.provider_entry_key.as_deref(),
    )
    .await?
    .map(|d| d.display_name)
    .unwrap_or_else(|| row.provider_key.clone());
    let aad = connection_aad(row.org_id, row.id, &row.provider_key);
    let (secrets_set, secrets_unreadable) = match open_secrets_map(
        &state.config.secret_key,
        &aad,
        row.sealed_secrets.as_deref(),
    ) {
        Ok(map) => (map.keys().cloned().collect::<Vec<_>>(), false),
        Err(()) => (Vec::new(), true),
    };
    Ok(PayrollConnectionView {
        id: row.id,
        provider_key: row.provider_key.clone(),
        provider_name,
        label: row.label.clone(),
        base_url: row.base_url.clone(),
        settings: row.settings.clone(),
        secrets_set,
        secrets_unreadable,
        mapping_version: row.mapping_version,
        worker_mapping_count: row.worker_mapping_count,
        pay_code_mapping_count: row.pay_code_mapping_count,
        run_count: row.run_count,
        status: row.status.clone(),
        status_detail: row.status_detail.clone(),
        last_tested_at: row.last_tested_at,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn worker_view(row: &WorkerMappingRow) -> WorkerView {
    WorkerView {
        user_id: row.user_id,
        display_name: row.user_display_name.clone(),
        email: row.user_email.clone(),
        provider_worker_id: row.provider_worker_id.clone(),
        provider_display_name: row.provider_display_name.clone(),
        provider_status: row.provider_status.clone(),
        updated_at: row.updated_at,
    }
}

fn pay_code_view(row: &PayCodeMappingRow) -> PayCodeMappingView {
    PayCodeMappingView {
        source_key: row.source_key.clone(),
        provider_pay_code: row.provider_pay_code.clone(),
        provider_label: row.provider_label.clone(),
        updated_at: row.updated_at,
    }
}

fn excluded_view(counts: &core_payroll::ExcludedCounts) -> ExcludedCountsView {
    ExcludedCountsView {
        draft: ExcludedStatusView {
            entries: counts.draft.entries,
            minutes: counts.draft.minutes,
        },
        submitted: ExcludedStatusView {
            entries: counts.submitted.entries,
            minutes: counts.submitted.minutes,
        },
        rejected: ExcludedStatusView {
            entries: counts.rejected.entries,
            minutes: counts.rejected.minutes,
        },
    }
}

fn entry_view(entry: &core_payroll::PayrollEntry) -> PreviewEntryView {
    PreviewEntryView {
        entry_id: entry.entry_id,
        user_id: entry.worker_id,
        display_name: entry.display_name.clone(),
        email: entry.email.clone(),
        work_date: entry.work_date.to_string(),
        started_at: entry.started_at,
        minutes: entry.minutes,
        billable: entry.billable,
        work_type: entry.work_type.clone(),
        category_label: entry.time_category_label.clone(),
        pay_code_key: entry.pay_code_key.clone(),
        notes: entry.notes.clone(),
        reference: entry.reference.clone(),
    }
}

fn dataset_view(dataset: &PayrollDataset) -> DatasetView {
    DatasetView {
        schema_version: dataset.schema_version,
        period_from: dataset.period.from,
        period_to: dataset.period.to,
        timezone: dataset.period.timezone.clone(),
        period_start_utc: dataset.period_start_utc,
        period_end_utc: dataset.period_end_utc,
        entries: dataset.entries.iter().map(entry_view).collect(),
        excluded_counts: excluded_view(&dataset.excluded_counts),
        worker_totals: dataset
            .worker_totals
            .iter()
            .map(|w| WorkerTotalView {
                user_id: w.worker_id,
                display_name: w.display_name.clone(),
                minutes: w.minutes,
                entries: w.entries,
            })
            .collect(),
        pay_code_totals: dataset
            .pay_code_totals
            .iter()
            .map(|p| PayCodeTotalView {
                pay_code_key: p.pay_code_key.clone(),
                minutes: p.minutes,
                entries: p.entries,
            })
            .collect(),
        total_minutes: dataset.total_minutes,
        total_entries: dataset.total_entries,
    }
}

fn refusal_view(refusal: &MappingRefusal) -> MappingRefusalView {
    MappingRefusalView {
        unmapped_workers: refusal
            .unmapped_workers
            .iter()
            .map(|w| UnmappedWorkerView {
                user_id: w.user_id,
                display_name: w.display_name.clone(),
                email: w.email.clone(),
                entry_ids: w.entry_ids.clone(),
                minutes: w.minutes,
            })
            .collect(),
        unmapped_pay_codes: refusal
            .unmapped_pay_codes
            .iter()
            .map(|c| UnmappedPayCodeView {
                source_key: c.source_key.clone(),
                entry_ids: c.entry_ids.clone(),
                minutes: c.minutes,
            })
            .collect(),
    }
}

fn diff_view(diff: &DatasetDiff) -> DatasetDiffView {
    DatasetDiffView {
        added_entries: diff.added_entries,
        removed_entries: diff.removed_entries,
        changed_entries: diff.changed_entries,
        minutes_delta: diff.minutes_delta,
        before_total_minutes: diff.before_total_minutes,
        after_total_minutes: diff.after_total_minutes,
        changes: diff
            .changes
            .iter()
            .map(|c| EntryChangeView {
                entry_id: c.entry_id,
                kind: c.kind.clone(),
                before_minutes: c.before_minutes,
                after_minutes: c.after_minutes,
                before_pay_code_key: c.before_pay_code_key.clone(),
                after_pay_code_key: c.after_pay_code_key.clone(),
            })
            .collect(),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WorkerProfileSnapshot {
    user_id: Uuid,
    display_name: String,
    email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MappingSnapshot {
    workers: Vec<WorkerMapping>,
    pay_codes: Vec<PayCodeMapping>,
    /// Names and emails captured at run time so a run's mapping snapshot
    /// still names a mapped worker who had no entries in the period.
    #[serde(default)]
    worker_profiles: Vec<WorkerProfileSnapshot>,
}

fn run_summary(row: &PayrollRunRow) -> RunSummaryView {
    RunSummaryView {
        id: row.id,
        connection_id: row.connection_id,
        connection_label: row.connection_label.clone(),
        provider_key: row.provider_key.clone(),
        period_from: row.period_from,
        period_to: row.period_to,
        timezone: row.timezone.clone(),
        status: row.status.clone(),
        run_version: row.run_version,
        total_minutes: row.total_minutes,
        total_entries: row.total_entries,
        total_workers: row.total_workers,
        content_hash: row.content_hash.clone(),
        provider_reference: row.provider_reference.clone(),
        error_code: row.error_code.clone(),
        error_detail: row.error_detail.clone(),
        retry_of_run_id: row.retry_of_run_id,
        previous_run_id: row.previous_run_id,
        created_at: row.created_at,
        updated_at: row.updated_at,
        submitted_at: row.submitted_at,
    }
}

fn run_detail(row: &PayrollRunRow, has_artifact: bool) -> ApiResult<PayrollRunDetailView> {
    let dataset: PayrollDataset =
        serde_json::from_value(row.dataset_snapshot.clone()).map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("corrupt payroll run dataset snapshot: {e}"))
        })?;
    let mapping_snapshot: MappingSnapshot = serde_json::from_value(row.mapping_snapshot.clone())
        .map_err(|e| {
            ApiError::Internal(anyhow::anyhow!("corrupt payroll run mapping snapshot: {e}"))
        })?;
    let refusal = row
        .refusal
        .clone()
        .map(serde_json::from_value::<MappingRefusal>)
        .transpose()
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("corrupt payroll run refusal: {e}")))?
        .map(|r| refusal_view(&r));
    let diff = row
        .diff
        .clone()
        .map(serde_json::from_value::<DatasetDiff>)
        .transpose()
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("corrupt payroll run diff: {e}")))?
        .map(|d| diff_view(&d));
    Ok(PayrollRunDetailView {
        summary: run_summary(row),
        artifact_filename: row.artifact_filename.clone(),
        has_artifact,
        mapping_version: row.mapping_version,
        dataset: dataset_view(&dataset),
        mappings: MappingSnapshotView {
            mapping_version: row.mapping_version,
            workers: mapping_snapshot
                .workers
                .iter()
                .map(|w| {
                    let profile = mapping_snapshot
                        .worker_profiles
                        .iter()
                        .find(|p| p.user_id == w.user_id);
                    WorkerView {
                        user_id: w.user_id,
                        display_name: profile
                            .map(|p| p.display_name.clone())
                            .or_else(|| {
                                dataset
                                    .worker_totals
                                    .iter()
                                    .find(|t| t.worker_id == w.user_id)
                                    .map(|t| t.display_name.clone())
                            })
                            .unwrap_or_default(),
                        email: profile
                            .map(|p| p.email.clone())
                            .or_else(|| {
                                dataset
                                    .entries
                                    .iter()
                                    .find(|e| e.worker_id == w.user_id)
                                    .map(|e| e.email.clone())
                            })
                            .unwrap_or_default(),
                        provider_worker_id: w.provider_worker_id.clone(),
                        provider_display_name: w.provider_display_name.clone(),
                        provider_status: w.provider_status.clone(),
                        updated_at: w.updated_at.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
                    }
                })
                .collect(),
            pay_codes: mapping_snapshot
                .pay_codes
                .iter()
                .map(|c| PayCodeMappingView {
                    source_key: c.source_key.clone(),
                    provider_pay_code: c.provider_pay_code.clone(),
                    provider_label: c.provider_label.clone(),
                    updated_at: c.updated_at.unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
                })
                .collect(),
        },
        refusal,
        diff,
    })
}

/// Read an artifact when present, propagating any real database error rather
/// than rendering it as "no artifact".
async fn optional_artifact(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
) -> ApiResult<Option<core_db::payroll::PayrollArtifactRow>> {
    match core_db::payroll::get_artifact(conn, org_id, run_id).await {
        Ok(artifact) => Ok(Some(artifact)),
        Err(core_db::DbError::NotFound) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

// --- audit & event helpers -----------------------------------------------------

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
        occurred_at: Utc::now(),
    }
}

/// Attribution for a payroll mutation: a human bearer is `Actor::Human` and
/// its id backs `created_by`/`submitted_by`; a certified service account is
/// `Actor::Agent("service-account:<id>")` and its id is NOT a `users` row, so
/// user-only attribution columns stay `NULL` instead of failing the FK.
fn acting_identity(authed: &crate::auth::AuthedUser) -> (Actor, Option<Uuid>) {
    let id = authed.principal.user.id;
    if authed.via_api_key {
        (Actor::Agent(format!("service-account:{id}")), None)
    } else {
        (Actor::Human(id), Some(id))
    }
}

fn write_provenance(authed: &crate::auth::AuthedUser) -> instant::ProvenanceContext {
    if authed.via_api_key {
        instant::ProvenanceContext {
            actor_kind: Some("agent"),
            ..Default::default()
        }
    } else {
        instant::ProvenanceContext::default()
    }
}

fn export_event_payload(row: &PayrollRunRow) -> Value {
    serde_json::to_value(events::PayrollExportChanged {
        run_id: row.id,
        connection_id: row.connection_id,
        provider_key: row.provider_key.clone(),
        status: row.status.clone(),
        run_version: row.run_version,
        total_minutes: row.total_minutes,
        error_code: row.error_code.clone(),
        retry_of_run_id: row.retry_of_run_id,
    })
    .unwrap_or_else(|_| json!({}))
}

// --- connection handlers -------------------------------------------------------

/// GET /api/v1/org/payroll/providers — providers available in this process.
#[utoipa::path(operation_id = "payroll_providers_list", get, path = "/api/org/payroll/providers", tag = "payroll", security(("bearer" = [])),
    responses((status = 200, body = ProviderCatalogResponse), (status = 403)))]
pub async fn list_providers(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<ProviderCatalogResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let descriptors = payroll_plugin::provider_catalog(&state, &mut tx.tx, org_id).await?;
    tx.commit().await?;
    let providers = descriptors.into_iter().map(provider_view).collect();
    Ok(Json(ProviderCatalogResponse { providers }))
}

/// GET /api/v1/org/payroll/connections — org connections with credential
/// presence only (never values).
#[utoipa::path(operation_id = "payroll_connections_list", get, path = "/api/org/payroll/connections", tag = "payroll", security(("bearer" = [])),
    responses((status = 200, body = [PayrollConnectionView]), (status = 403)))]
pub async fn list_connections(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Vec<PayrollConnectionView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let rows = core_db::payroll::list_connections(&mut tx.tx, org_id).await?;
    let mut views = Vec::with_capacity(rows.len());
    for row in &rows {
        views.push(connection_view(&state, &mut tx.tx, org_id, row).await?);
    }
    tx.commit().await?;
    Ok(Json(views))
}

/// POST /api/v1/org/payroll/connections — create the org's connection for
/// one provider. Credentials are write-only and sealed.
#[utoipa::path(operation_id = "payroll_connections_create", post, path = "/api/org/payroll/connections", tag = "payroll", security(("bearer" = [])),
    request_body = PayrollCreateConnectionRequest,
    responses(
        (status = 200, body = PayrollConnectionView),
        (status = 403),
        (status = 409, description = "a connection for this provider already exists"),
        (status = 422, description = "invalid provider, label, URL, settings or credential shape")
    ))]
pub async fn create_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<PayrollCreateConnectionRequest>,
) -> ApiResult<Json<PayrollConnectionView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);

    let provider_key = req.provider_key.trim().to_lowercase();
    let label = validate_label(&req.label)?;
    let base_url = validate_base_url(req.base_url.as_deref())?;
    let settings = req.settings.unwrap_or_else(|| json!({}));
    validate_settings(&settings)?;
    let secrets = req.secrets.unwrap_or_default();
    let connection_id = Uuid::now_v7();

    let id_str = connection_id.to_string();
    let state_ref = &state;
    let view = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let descriptor =
            match payroll_plugin::find_descriptor(state_ref, &mut ctx.tx, org_id, &provider_key)
                .await?
            {
                Some(descriptor) => descriptor,
                None => {
                    let available: Vec<String> =
                        payroll_plugin::provider_catalog(state_ref, &mut ctx.tx, org_id)
                            .await?
                            .into_iter()
                            .map(|d| d.key)
                            .collect();
                    return Err(ApiError::Validation(format!(
                        "unknown or unavailable payroll provider {provider_key:?}; available: {}",
                        available.join(", ")
                    )));
                }
            };
        let settings = payroll_plugin::validate_provider_settings(&descriptor, &settings)?;
        validate_secret_fields_for_descriptor(&descriptor, &secrets)?;
        // Bundled Core plugins are provisioned per provider on first connection.
        // One provider's bundled install stays independent of every other's.
        if descriptor.bundled && descriptor.plugin_entry_key.is_some() {
            let bundled = payroll_plugin::bundled_plugin_for_provider_key(&descriptor.key)
                .ok_or_else(|| {
                    ApiError::Conflict(format!(
                        "bundled payroll provider {:?} has no Core plugin pin",
                        descriptor.key
                    ))
                })?;
            payroll_plugin::ensure_bundled_provider_install(
                state_ref, &mut ctx, org_id, &actor, staff_id, bundled,
            )
            .await?;
        }
        let provider_entry_key = descriptor.plugin_entry_key.clone();
        let aad = connection_aad(org_id, connection_id, &provider_key);
        let sealed = seal_secrets_map(&state_ref.config.secret_key, &aad, &secrets)?;
        let row = core_db::payroll::create_connection(
            &mut ctx.tx,
            &NewPayrollConnection {
                id: connection_id,
                org_id,
                provider_key: &provider_key,
                provider_entry_key: provider_entry_key.as_deref(),
                label: &label,
                base_url: base_url.as_deref(),
                settings: &settings,
                sealed_secrets: sealed.as_deref(),
                created_by: staff_id,
            },
        )
        .await
        .map_err(ApiError::from)?;
        let view = connection_view(state_ref, &mut ctx.tx, org_id, &row).await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.connection_created",
                ENTITY_CONNECTION,
                &id_str,
                json!({
                    "connection_id": connection_id,
                    "provider_key": provider_key,
                    "secrets_configured": !secrets.is_empty(),
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_CONNECTION_CREATED,
            ENTITY_CONNECTION,
            Some(id_str.as_str()),
            &serde_json::to_value(events::PayrollConnectionChanged {
                connection_id,
                provider_key: provider_key.clone(),
                secrets_configured: !secrets.is_empty(),
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        Ok((ctx, view))
    })
    .await?;
    Ok(Json(view))
}

/// PATCH /api/v1/org/payroll/connections/{id} — update label/base URL/
/// settings; optionally replace or clear the sealed credentials.
#[utoipa::path(operation_id = "payroll_connections_update", patch, path = "/api/org/payroll/connections/{id}", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = PayrollUpdateConnectionRequest,
    responses(
        (status = 200, body = PayrollConnectionView),
        (status = 403),
        (status = 404),
        (status = 422)
    ))]
pub async fn update_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<PayrollUpdateConnectionRequest>,
) -> ApiResult<Json<PayrollConnectionView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _staff_id) = acting_identity(&authed);

    if req.clear_secrets && req.secrets.is_some() {
        return Err(ApiError::Validation(
            "send either `secrets` to replace credentials or `clear_secrets` to remove them, not both"
                .into(),
        ));
    }
    if req.secrets.as_ref().is_some_and(|map| map.is_empty()) {
        return Err(ApiError::Validation(
            "`secrets` must name at least one credential field; send `clear_secrets` to remove stored credentials"
                .into(),
        ));
    }
    let label = match req.label.as_deref() {
        Some(raw) => Some(validate_label(raw)?),
        None => None,
    };
    let base_url_present = req.base_url.is_some();
    let base_url = validate_base_url(req.base_url.as_deref())?;
    if let Some(settings) = req.settings.as_ref() {
        validate_settings(settings)?;
    }
    let replace_secrets = req.secrets.is_some();
    let clear_secrets = req.clear_secrets;
    let id_str = id.to_string();
    let state_ref = &state;

    let view = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let existing = core_db::payroll::get_connection(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let descriptor = payroll_plugin::find_descriptor_for_connection(
            state_ref,
            &mut ctx.tx,
            org_id,
            &existing.provider_key,
            existing.provider_entry_key.as_deref(),
        )
        .await?;
        let validated_settings = match req.settings.as_ref() {
            Some(settings) => {
                let Some(descriptor) = descriptor.as_ref() else {
                    return Err(ApiError::Conflict(format!(
                        "payroll provider {:?} is not available; check its plugin install is enabled and granted",
                        existing.provider_key
                    )));
                };
                Some(payroll_plugin::validate_provider_settings(descriptor, settings)?)
            }
            None => None,
        };
        let sealed = if let Some(map) = req.secrets.as_ref() {
            if let Some(descriptor) = descriptor.as_ref() {
                validate_secret_fields_for_descriptor(descriptor, map)?;
            }
            let aad = connection_aad(org_id, id, &existing.provider_key);
            seal_secrets_map(&state_ref.config.secret_key, &aad, map)?
        } else {
            None
        };
        let row = core_db::payroll::update_connection(
            &mut ctx.tx,
            org_id,
            id,
            &PayrollConnectionUpdate {
                label: label.as_deref(),
                base_url: if base_url_present {
                    Some(base_url.as_deref())
                } else {
                    None
                },
                settings: validated_settings.as_ref(),
                sealed_secrets: sealed.as_deref(),
                clear_secrets,
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let view = connection_view(state_ref, &mut ctx.tx, org_id, &row).await?;
        let secrets_configured = !view.secrets_set.is_empty();
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.connection_updated",
                ENTITY_CONNECTION,
                &id_str,
                json!({
                    "connection_id": id,
                    "provider_key": existing.provider_key,
                    "secrets_configured": secrets_configured,
                    "secrets_replaced": replace_secrets,
                    "secrets_cleared": clear_secrets,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_CONNECTION_UPDATED,
            ENTITY_CONNECTION,
            Some(id_str.as_str()),
            &serde_json::to_value(events::PayrollConnectionChanged {
                connection_id: id,
                provider_key: existing.provider_key.clone(),
                secrets_configured,
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        Ok((ctx, view))
    })
    .await?;
    Ok(Json(view))
}

/// DELETE /api/v1/org/payroll/connections/{id} — remove a connection that
/// has no export history. A connection with runs is refused, so history
/// cannot be erased by deleting its connection.
#[utoipa::path(operation_id = "payroll_connections_delete", delete, path = "/api/org/payroll/connections/{id}", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 403), (status = 404), (status = 409, description = "connection has export history")))]
pub async fn delete_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _staff_id) = acting_identity(&authed);
    let id_str = id.to_string();
    org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let existing = core_db::payroll::get_connection(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::payroll::delete_connection(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.connection_deleted",
                ENTITY_CONNECTION,
                &id_str,
                json!({ "connection_id": id, "provider_key": existing.provider_key }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_CONNECTION_DELETED,
            ENTITY_CONNECTION,
            Some(id_str.as_str()),
            &serde_json::to_value(events::PayrollConnectionChanged {
                connection_id: id,
                provider_key: existing.provider_key,
                secrets_configured: false,
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn provider_context(state: &AppState, row: &PayrollConnectionRow) -> ApiResult<ProviderContext> {
    let aad = connection_aad(row.org_id, row.id, &row.provider_key);
    let map = open_secrets_map(
        &state.config.secret_key,
        &aad,
        row.sealed_secrets.as_deref(),
    )
    .map_err(|_| {
        ApiError::Conflict(
            "the stored payroll credential cannot be opened with this server's key — \
                 re-enter the credential fields to replace it"
                .into(),
        )
    })?;
    Ok(ProviderContext {
        connection_id: row.id,
        provider_key: row.provider_key.clone(),
        base_url: row.base_url.clone(),
        settings: row.settings.clone(),
        credentials: ProviderContextCreds::new(map),
    })
}

/// POST /api/v1/org/payroll/connections/{id}/test — verify the
/// configuration/credential against the adapter. Records status + a
/// non-secret detail; credentials never appear in the response or log.
#[utoipa::path(operation_id = "payroll_connections_test", post, path = "/api/org/payroll/connections/{id}/test", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = PayrollTestConnectionResponse),
        (status = 403),
        (status = 404),
        (status = 409, description = "stored credential cannot be opened")
    ))]
pub async fn test_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<PayrollTestConnectionResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _staff_id) = acting_identity(&authed);

    let (row, provider) = {
        let mut tx = org_tx::begin(&state, org_id, user_id).await?;
        let row = core_db::payroll::get_connection(&mut tx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let resolved = resolve_provider(
            &state,
            &mut tx.tx,
            org_id,
            &row.provider_key,
            row.provider_entry_key.as_deref(),
        )
        .await?
            .ok_or_else(|| {
                ApiError::Conflict(format!(
                    "payroll provider {:?} is not available; check its plugin install is enabled and granted",
                    row.provider_key
                ))
            })?;
        tx.commit().await?;
        (row, resolved.provider)
    };
    let ctx = provider_context(&state, &row)?;
    let (ok, detail, account): (bool, String, Option<String>) =
        match provider.test_connection(&ctx).await {
            Ok(CoreConnectionTestResult {
                ok,
                detail,
                account,
            }) => (ok, detail, account),
            Err(e) => (
                false,
                format!(
                    "{}: {}",
                    e.code(),
                    e.detail()
                        .unwrap_or_else(|| "connection test failed".into())
                ),
                None,
            ),
        };
    let bound_detail: String = detail.chars().take(2000).collect();
    let tested_at = Utc::now();
    let status = if ok { "connected" } else { "error" };
    let id_str = id.to_string();
    let bound_detail_tx = bound_detail.clone();
    org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        core_db::payroll::update_connection_status(
            &mut ctx.tx,
            org_id,
            id,
            status,
            Some(bound_detail_tx.as_str()),
            tested_at,
        )
        .await
        .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.connection_tested",
                ENTITY_CONNECTION,
                &id_str,
                json!({ "connection_id": id, "ok": ok, "status": status }),
            ),
        )
        .await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(Json(PayrollTestConnectionResponse {
        ok,
        detail: bound_detail,
        account,
        status: status.to_string(),
        tested_at,
    }))
}

// --- mapping handlers ----------------------------------------------------------

/// GET /api/v1/org/payroll/connections/{id}/worker-mappings?search=
#[utoipa::path(operation_id = "payroll_worker_mappings_list", get, path = "/api/org/payroll/connections/{id}/worker-mappings", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path), WorkerMappingQuery),
    responses((status = 200, body = WorkerMappingListResponse), (status = 403), (status = 404)))]
pub async fn list_worker_mappings(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Query(q): Query<WorkerMappingQuery>,
) -> ApiResult<Json<WorkerMappingListResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let conn =
        core_db::payroll::lock_connection_for_mapping_snapshot(&mut tx.tx, org_id, id).await?;
    let rows =
        core_db::payroll::list_worker_mappings(&mut tx.tx, org_id, id, q.search.as_deref()).await?;
    tx.commit().await?;
    Ok(Json(WorkerMappingListResponse {
        mapping_version: conn.mapping_version,
        mappings: rows.iter().map(worker_view).collect(),
    }))
}

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct WorkerMappingQuery {
    /// Filter by worker name, email or provider worker id.
    pub search: Option<String>,
}

/// PUT /api/v1/org/payroll/connections/{id}/worker-mappings/{user_id}
#[utoipa::path(operation_id = "payroll_worker_mappings_put", put, path = "/api/org/payroll/connections/{id}/worker-mappings/{user_id}", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("user_id" = Uuid, Path)),
    request_body = UpsertWorkerMappingRequest,
    responses(
        (status = 200, body = WorkerMappingMutation),
        (status = 403),
        (status = 404, description = "connection or worker not found in scope"),
        (status = 422)
    ))]
pub async fn put_worker_mapping(
    State(state): State<AppState>,
    extensions: Extensions,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpsertWorkerMappingRequest>,
) -> ApiResult<Json<WorkerMappingMutation>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id_actor = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);

    let provider_worker_id = req.provider_worker_id.trim().to_string();
    if provider_worker_id.is_empty() || provider_worker_id.chars().count() > MAX_PROVIDER_WORKER_ID
    {
        return Err(ApiError::Validation(format!(
            "provider_worker_id must be 1-{MAX_PROVIDER_WORKER_ID} characters"
        )));
    }
    let provider_display_name = normalize_opt(
        req.provider_display_name.as_deref(),
        200,
        "provider_display_name",
    )?;
    let provider_status = normalize_opt(req.provider_status.as_deref(), 60, "provider_status")?;

    let key_str = user_id.to_string();
    let state_ref = &state;
    let mutation = org_tx::with_org_tx(&state, org_id, user_id_actor, |mut ctx| async move {
        let conn = core_db::payroll::get_connection(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let descriptor = payroll_plugin::find_descriptor_for_connection(
            state_ref,
            &mut ctx.tx,
            org_id,
            &conn.provider_key,
            conn.provider_entry_key.as_deref(),
        )
        .await?
        .ok_or_else(|| {
            ApiError::Conflict(format!(
                "payroll provider {:?} is not available; check its plugin install is enabled and granted",
                conn.provider_key
            ))
        })?;
        payroll_plugin::validate_worker_id(&descriptor, &provider_worker_id)
            .map_err(ApiError::Validation)?;
        // Membership, not active login: a deactivated worker with approved
        // time in a final period still needs a mapping to export it.
        if !core_db::payroll::user_in_org(&mut ctx.tx, org_id, user_id).await? {
            return Err(ApiError::Validation(format!(
                "user {user_id} is not a member of this workspace"
            )));
        }
        let mapping_version = core_db::payroll::bump_mapping_version(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let row = core_db::payroll::upsert_worker_mapping(
            &mut ctx.tx,
            &WorkerMappingUpsert {
                id: Uuid::now_v7(),
                org_id,
                connection_id: id,
                user_id,
                provider_worker_id: &provider_worker_id,
                provider_display_name: provider_display_name.as_deref(),
                provider_status: provider_status.as_deref(),
                mapping_version,
                created_by: staff_id,
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.mapping_updated",
                ENTITY_MAPPING,
                &key_str,
                json!({
                    "connection_id": id,
                    "mapping_kind": "worker",
                    "user_id": user_id,
                    "mapping_version": mapping_version,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_MAPPING_CHANGED,
            ENTITY_MAPPING,
            Some(key_str.as_str()),
            &serde_json::to_value(events::PayrollMappingChanged {
                connection_id: id,
                mapping_kind: "worker".into(),
                mapping_key: user_id.to_string(),
                mapping_version: mapping_version as i64,
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        Ok((
            ctx,
            WorkerMappingMutation {
                mapping_version,
                mapping: worker_view(&row),
            },
        ))
    })
    .await?;
    Ok(Json(mutation))
}

/// DELETE /api/v1/org/payroll/connections/{id}/worker-mappings/{user_id}
#[utoipa::path(operation_id = "payroll_worker_mappings_delete", delete, path = "/api/org/payroll/connections/{id}/worker-mappings/{user_id}", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("user_id" = Uuid, Path)),
    responses((status = 204), (status = 403), (status = 404)))]
pub async fn delete_worker_mapping(
    State(state): State<AppState>,
    extensions: Extensions,
    Path((id, user_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let actor_id = authed.principal.user.id;
    let (actor, _staff_id) = acting_identity(&authed);
    let key_str = user_id.to_string();
    org_tx::with_org_tx(&state, org_id, actor_id, |mut ctx| async move {
        core_db::payroll::get_connection(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let mapping_version = core_db::payroll::bump_mapping_version(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::payroll::delete_worker_mapping(&mut ctx.tx, org_id, id, user_id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.mapping_removed",
                ENTITY_MAPPING,
                &key_str,
                json!({
                    "connection_id": id,
                    "mapping_kind": "worker",
                    "user_id": user_id,
                    "mapping_version": mapping_version,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_MAPPING_REMOVED,
            ENTITY_MAPPING,
            Some(key_str.as_str()),
            &serde_json::to_value(events::PayrollMappingChanged {
                connection_id: id,
                mapping_kind: "worker".into(),
                mapping_key: user_id.to_string(),
                mapping_version: mapping_version as i64,
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/v1/org/payroll/connections/{id}/pay-code-mappings
#[utoipa::path(operation_id = "payroll_pay_code_mappings_list", get, path = "/api/org/payroll/connections/{id}/pay-code-mappings", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = PayCodeMappingListResponse), (status = 403), (status = 404)))]
pub async fn list_pay_code_mappings(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<PayCodeMappingListResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let conn =
        core_db::payroll::lock_connection_for_mapping_snapshot(&mut tx.tx, org_id, id).await?;
    let rows = core_db::payroll::list_pay_code_mappings(&mut tx.tx, org_id, id).await?;
    tx.commit().await?;
    Ok(Json(PayCodeMappingListResponse {
        mapping_version: conn.mapping_version,
        mappings: rows.iter().map(pay_code_view).collect(),
    }))
}

fn normalize_source_key(raw: &str) -> ApiResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_SOURCE_KEY
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(ApiError::Validation(format!(
            "pay code source key must be 1-{MAX_SOURCE_KEY} printable characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// PUT /api/v1/org/payroll/connections/{id}/pay-code-mappings/{source_key}
#[utoipa::path(operation_id = "payroll_pay_code_mappings_put", put, path = "/api/org/payroll/connections/{id}/pay-code-mappings/{source_key}", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("source_key" = String, Path)),
    request_body = UpsertPayCodeMappingRequest,
    responses((status = 200, body = PayCodeMappingMutation), (status = 403), (status = 404), (status = 422)))]
pub async fn put_pay_code_mapping(
    State(state): State<AppState>,
    extensions: Extensions,
    Path((id, source_key)): Path<(Uuid, String)>,
    Json(req): Json<UpsertPayCodeMappingRequest>,
) -> ApiResult<Json<PayCodeMappingMutation>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let actor_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);

    let source_key = normalize_source_key(&source_key)?;
    let provider_pay_code = req.provider_pay_code.trim().to_string();
    if provider_pay_code.is_empty() || provider_pay_code.chars().count() > MAX_PROVIDER_PAY_CODE {
        return Err(ApiError::Validation(format!(
            "provider_pay_code must be 1-{MAX_PROVIDER_PAY_CODE} characters"
        )));
    }
    let provider_label = normalize_opt(req.provider_label.as_deref(), 120, "provider_label")?;
    let key_str = format!("{id}:{source_key}");

    let state_ref = &state;
    let mutation = org_tx::with_org_tx(&state, org_id, actor_id, |mut ctx| async move {
        let conn = core_db::payroll::get_connection(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let descriptor = payroll_plugin::find_descriptor_for_connection(
            state_ref,
            &mut ctx.tx,
            org_id,
            &conn.provider_key,
            conn.provider_entry_key.as_deref(),
        )
        .await?
        .ok_or_else(|| {
            ApiError::Conflict(format!(
                "payroll provider {:?} is not available; check its plugin install is enabled and granted",
                conn.provider_key
            ))
        })?;
        payroll_plugin::validate_pay_code(&descriptor, &provider_pay_code)
            .map_err(ApiError::Validation)?;
        let mapping_version = core_db::payroll::bump_mapping_version(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let row = core_db::payroll::upsert_pay_code_mapping(
            &mut ctx.tx,
            &PayCodeMappingUpsert {
                id: Uuid::now_v7(),
                org_id,
                connection_id: id,
                source_key: &source_key,
                provider_pay_code: &provider_pay_code,
                provider_label: provider_label.as_deref(),
                mapping_version,
                created_by: staff_id,
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.mapping_updated",
                ENTITY_MAPPING,
                &key_str,
                json!({
                    "connection_id": id,
                    "mapping_kind": "pay_code",
                    "source_key": source_key,
                    "mapping_version": mapping_version,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_MAPPING_CHANGED,
            ENTITY_MAPPING,
            Some(key_str.as_str()),
            &serde_json::to_value(events::PayrollMappingChanged {
                connection_id: id,
                mapping_kind: "pay_code".into(),
                mapping_key: source_key.clone(),
                mapping_version: mapping_version as i64,
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        Ok((
            ctx,
            PayCodeMappingMutation {
                mapping_version,
                mapping: pay_code_view(&row),
            },
        ))
    })
    .await?;
    Ok(Json(mutation))
}

/// DELETE /api/v1/org/payroll/connections/{id}/pay-code-mappings/{source_key}
#[utoipa::path(operation_id = "payroll_pay_code_mappings_delete", delete, path = "/api/org/payroll/connections/{id}/pay-code-mappings/{source_key}", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("source_key" = String, Path)),
    responses((status = 204), (status = 403), (status = 404)))]
pub async fn delete_pay_code_mapping(
    State(state): State<AppState>,
    extensions: Extensions,
    Path((id, source_key)): Path<(Uuid, String)>,
) -> ApiResult<StatusCode> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let actor_id = authed.principal.user.id;
    let (actor, _staff_id) = acting_identity(&authed);
    let source_key = normalize_source_key(&source_key)?;
    let key_str = format!("{id}:{source_key}");
    org_tx::with_org_tx(&state, org_id, actor_id, |mut ctx| async move {
        core_db::payroll::get_connection(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let mapping_version = core_db::payroll::bump_mapping_version(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::payroll::delete_pay_code_mapping(&mut ctx.tx, org_id, id, &source_key)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.mapping_removed",
                ENTITY_MAPPING,
                &key_str,
                json!({
                    "connection_id": id,
                    "mapping_kind": "pay_code",
                    "source_key": source_key,
                    "mapping_version": mapping_version,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_MAPPING_REMOVED,
            ENTITY_MAPPING,
            Some(key_str.as_str()),
            &serde_json::to_value(events::PayrollMappingChanged {
                connection_id: id,
                mapping_kind: "pay_code".into(),
                mapping_key: source_key.clone(),
                mapping_version: mapping_version as i64,
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /api/v1/org/payroll/connections/{id}/mappings/health — unmapped
/// workers and pay codes on this connection, plus the offered pay-code keys.
#[utoipa::path(operation_id = "payroll_mapping_health", get, path = "/api/org/payroll/connections/{id}/mappings/health", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = MappingHealthResponse), (status = 403), (status = 404)))]
pub async fn mapping_health(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<MappingHealthResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let conn =
        core_db::payroll::lock_connection_for_mapping_snapshot(&mut tx.tx, org_id, id).await?;
    let staff = core_db::payroll::list_mappable_staff(&mut tx.tx, org_id).await?;
    let categories = core_db::payroll::list_time_category_keys(&mut tx.tx, org_id).await?;
    let historical_work_types =
        core_db::payroll::list_approved_work_types(&mut tx.tx, org_id).await?;
    let worker_rows = core_db::payroll::list_worker_mappings(&mut tx.tx, org_id, id, None).await?;
    let code_rows = core_db::payroll::list_pay_code_mappings(&mut tx.tx, org_id, id).await?;
    let provider_descriptor = payroll_plugin::find_descriptor_for_connection(
        &state,
        &mut tx.tx,
        org_id,
        &conn.provider_key,
        conn.provider_entry_key.as_deref(),
    )
    .await?;
    tx.commit().await?;

    let mapped_users: HashSet<Uuid> = worker_rows.iter().map(|r| r.user_id).collect();
    let unmapped_workers = staff
        .iter()
        .filter(|(uid, _, _)| !mapped_users.contains(uid))
        .map(|(uid, name, email)| StaffLiteView {
            user_id: *uid,
            display_name: name.clone(),
            email: email.clone(),
        })
        .collect();

    let mut mapping_keys: Vec<String> = categories
        .iter()
        .filter(|(_, _, retired)| !*retired)
        .map(|(slug, _, _)| slug.clone())
        .collect();
    mapping_keys.extend(historical_work_types);
    let offered_keys = offered_pay_code_keys(&mapping_keys);
    let mapped_codes: HashSet<String> = code_rows.iter().map(|r| r.source_key.clone()).collect();
    let label_for = |key: &str| -> String {
        if let Some((_, label, _)) = categories.iter().find(|(slug, _, _)| slug == key) {
            return label.clone();
        }
        match key {
            "unclassified" => "Unclassified (no work type)".into(),
            "non_billable" => "Non-billable".into(),
            "leave" => "Leave".into(),
            other => other.to_string(),
        }
    };
    let pay_code_options: Vec<PayCodeOptionView> = offered_keys
        .iter()
        .map(|key| PayCodeOptionView {
            key: key.clone(),
            label: label_for(key),
            standard: core_payroll::STANDARD_PAY_CODE_KEYS.contains(&key.as_str()),
        })
        .collect();
    let unmapped_pay_codes = pay_code_options
        .iter()
        .filter(|o| !mapped_codes.contains(&o.key))
        .cloned()
        .collect();
    let provider_key = conn.provider_key.clone();
    let (
        provider_name,
        worker_identifier_label,
        worker_identifier_hint,
        pay_code_hint,
        worker_identifier_format,
        pay_types,
        settings_fields,
    ) = match provider_descriptor {
        Some(descriptor) => (
            descriptor.display_name,
            descriptor.worker_identifier_label,
            descriptor.worker_identifier_hint,
            descriptor.pay_code_hint,
            descriptor.worker_identifier_format.as_str().to_string(),
            descriptor
                .pay_types
                .into_iter()
                .map(|t| PayrollPayTypeView {
                    code: t.code,
                    label: t.label,
                    column: t.column,
                })
                .collect(),
            descriptor
                .settings_fields
                .into_iter()
                .map(|f| PayrollSettingFieldView {
                    key: f.key,
                    label: f.label,
                    hint: f.hint,
                    required: f.required,
                    default: f.default,
                    format: f.format.as_str().to_string(),
                    min_len: f.min_len,
                    max_len: f.max_len,
                    uppercase: f.uppercase,
                })
                .collect(),
        ),
        None => (
            provider_key.clone(),
            String::new(),
            String::new(),
            String::new(),
            "text".to_string(),
            Vec::new(),
            Vec::new(),
        ),
    };
    Ok(Json(MappingHealthResponse {
        mapping_version: conn.mapping_version,
        unmapped_workers,
        unmapped_pay_codes,
        pay_code_options,
        provider_key,
        provider_name,
        worker_identifier_label,
        worker_identifier_hint,
        pay_code_hint,
        worker_identifier_format,
        pay_types,
        settings_fields,
    }))
}

// --- shared resolution helpers --------------------------------------------------

fn normalize_opt(raw: Option<&str>, max: usize, field: &str) -> ApiResult<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max {
        return Err(ApiError::Validation(format!(
            "{field} must be at most {max} characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

async fn resolve_timezone(
    tx: &mut OrgTx<'_>,
    org_id: Uuid,
    requested: Option<&str>,
) -> ApiResult<String> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.chars().count() > 64 {
            return Err(ApiError::Validation(
                "timezone must be at most 64 characters".into(),
            ));
        }
        return Ok(raw.to_string());
    }
    let stored =
        core_db::settings::get_org_value(&mut *tx.tx, org_id, DEFAULT_TIMEZONE_SETTING).await?;
    let tz = stored
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "UTC".to_string());
    Ok(tz)
}

fn load_mapping_snapshot(
    rows_workers: Vec<WorkerMappingRow>,
    rows_codes: Vec<PayCodeMappingRow>,
) -> MappingSnapshot {
    MappingSnapshot {
        workers: rows_workers
            .iter()
            .map(|r| WorkerMapping {
                user_id: r.user_id,
                provider_worker_id: r.provider_worker_id.clone(),
                provider_display_name: r.provider_display_name.clone(),
                provider_status: r.provider_status.clone(),
                mapping_version: r.mapping_version as i64,
                updated_at: Some(r.updated_at),
            })
            .collect(),
        pay_codes: rows_codes
            .iter()
            .map(|r| PayCodeMapping {
                source_key: r.source_key.clone(),
                provider_pay_code: r.provider_pay_code.clone(),
                provider_label: r.provider_label.clone(),
                mapping_version: r.mapping_version as i64,
                updated_at: Some(r.updated_at),
            })
            .collect(),
        worker_profiles: rows_workers
            .iter()
            .map(|r| WorkerProfileSnapshot {
                user_id: r.user_id,
                display_name: r.user_display_name.clone(),
                email: r.user_email.clone(),
            })
            .collect(),
    }
}

// --- preview -------------------------------------------------------------------

/// GET /api/v1/org/payroll/preview — read-only period preview: included
/// approved entries, excluded counts by status, totals, and the itemised
/// unmapped refusal for the connection.
#[utoipa::path(operation_id = "payroll_preview", get, path = "/api/org/payroll/preview", tag = "payroll", security(("bearer" = [])),
    params(PayrollPreviewQuery),
    responses(
        (status = 200, body = PreviewResponse),
        (status = 403),
        (status = 404, description = "connection not found in scope"),
        (status = 422, description = "invalid period or timezone")
    ))]
pub async fn preview(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<PayrollPreviewQuery>,
) -> ApiResult<Json<PreviewResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let conn =
        core_db::payroll::lock_connection_for_mapping_snapshot(&mut tx.tx, org_id, q.connection_id)
            .await
            .map_err(ApiError::from)?;
    let timezone = resolve_timezone(&mut tx, org_id, q.timezone.as_deref()).await?;
    let period = core_payroll::PayPeriod {
        from: q.period_from,
        to: q.period_to,
        timezone,
    };
    let (start, end) = period.bounds_utc().map_err(payroll_validation)?;
    let inputs: Vec<SourceTimeEntry> =
        core_db::payroll::load_entry_inputs(&mut tx.tx, org_id, start, end).await?;
    let dataset = assemble_dataset(&period, inputs).map_err(payroll_validation)?;
    let worker_rows =
        core_db::payroll::list_worker_mappings(&mut tx.tx, org_id, conn.id, None).await?;
    let code_rows = core_db::payroll::list_pay_code_mappings(&mut tx.tx, org_id, conn.id).await?;
    tx.commit().await?;
    let snapshot = load_mapping_snapshot(worker_rows, code_rows);
    let refusal = validate_mappings(&dataset, &snapshot.workers, &snapshot.pay_codes);
    Ok(Json(PreviewResponse {
        connection_id: conn.id,
        provider_key: conn.provider_key,
        mapping_version: conn.mapping_version,
        dataset: dataset_view(&dataset),
        unmapped: refusal_view(&refusal),
    }))
}

fn payroll_validation(e: PayrollError) -> ApiError {
    ApiError::Validation(e.to_string())
}

// --- run creation (shared by create and retry) --------------------------------

struct RunBuildInput<'a> {
    connection_id: Uuid,
    period_from: NaiveDate,
    period_to: NaiveDate,
    timezone: Option<&'a str>,
}

struct RetrySource {
    run_id: Uuid,
    version: Option<i64>,
}

struct RunSnapshot {
    conn: PayrollConnectionRow,
    provider: Arc<dyn PayrollProvider>,
    /// Pinned plugin install revision for a plugin provider, rechecked in the
    /// final write so validation and generation cannot mix plugin versions.
    plugin_revision: Option<String>,
    dataset: PayrollDataset,
    mapping: MappingSnapshot,
    refusal: MappingRefusal,
}

struct ComputedRun {
    status: String,
    error_code: Option<String>,
    error_detail: Option<String>,
    refusal_json: Option<Value>,
    artifact: Option<GeneratedArtifact>,
}

struct RunWriteInput<'a> {
    key: Option<&'a str>,
    fingerprint: &'a Value,
    version: Option<i64>,
    op: &'static str,
    provenance: instant::ProvenanceContext,
    retry_source: Option<RetrySource>,
}

impl RunWriteInput<'_> {
    fn retry_of_run_id(&self) -> Option<Uuid> {
        self.retry_source.as_ref().map(|source| source.run_id)
    }
}

const MAX_PROVIDER_ISSUE_DETAIL_CHARS: usize = 32_000;

fn provider_issue_detail(issues: &[String]) -> String {
    let joined = issues.join("; ");
    if joined.chars().count() <= MAX_PROVIDER_ISSUE_DETAIL_CHARS {
        return joined;
    }
    let truncated: String = joined
        .chars()
        .take(MAX_PROVIDER_ISSUE_DETAIL_CHARS)
        .collect();
    format!(
        "{truncated}; ... provider issue detail truncated after {MAX_PROVIDER_ISSUE_DETAIL_CHARS} characters"
    )
}

fn connection_snapshot_unchanged(
    snapshot: &PayrollConnectionRow,
    fresh: &PayrollConnectionRow,
) -> bool {
    snapshot.mapping_version == fresh.mapping_version
        && snapshot.provider_key == fresh.provider_key
        && snapshot.provider_entry_key == fresh.provider_entry_key
        && snapshot.base_url == fresh.base_url
        && snapshot.settings == fresh.settings
        && snapshot.sealed_secrets == fresh.sealed_secrets
        && snapshot.secret_version == fresh.secret_version
}

async fn check_retry_source(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    id: Uuid,
    version: Option<i64>,
) -> ApiResult<()> {
    let source = core_db::payroll::get_run(&mut ctx.tx, org_id, id)
        .await
        .map_err(|e| instant::mutation_scope_err(e.into()))?;
    if source.status != "held" && source.status != "failed" {
        return Err(ApiError::Conflict(format!(
            "only a held or failed payroll export can be retried; this run is {}",
            source.status
        )));
    }
    if source.submission_uncertain
        || core_db::payroll::run_has_unresolved_submission_attempt(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?
    {
        return Err(ApiError::Conflict(
            "this payroll export has an unresolved submission attempt; resubmit the same run instead of retrying"
                .into(),
        ));
    }
    instant::check_version(ctx, ENTITY_RUN, source.id, version).await
}

async fn precheck_run_replay(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    key: Option<&str>,
    fingerprint: &Value,
) -> ApiResult<Option<MutationOutcome<RunMutationResponse>>> {
    let Some(key) = key else {
        return Ok(None);
    };
    let mut ctx = org_tx::begin(state, org_id, user_id).await?;
    if let InstantClaim::Replay(stored) = instant::claim(
        &mut ctx,
        instant::ClaimSpec {
            entity: ENTITY_RUN,
            entity_id: None,
            key: Some(key),
            fingerprint,
        },
    )
    .await?
    {
        return Ok(Some(MutationOutcome::Replayed(stored)));
    }
    // Drop without commit: a fresh probe claim rolls back.
    Ok(None)
}

async fn snapshot_run(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    input: RunBuildInput<'_>,
    retry_source: Option<RetrySource>,
) -> ApiResult<RunSnapshot> {
    org_tx::with_org_tx(state, org_id, user_id, |mut ctx| async move {
        if let Some(source) = retry_source {
            check_retry_source(&mut ctx, org_id, source.run_id, source.version).await?;
        }
        let conn = core_db::payroll::lock_connection_for_mapping_snapshot(
            &mut ctx.tx,
            org_id,
            input.connection_id,
        )
        .await
        .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let resolved = resolve_provider(
            state,
            &mut ctx.tx,
            org_id,
            &conn.provider_key,
            conn.provider_entry_key.as_deref(),
        )
        .await?
        .ok_or_else(|| {
            ApiError::Conflict(format!(
                "payroll provider {:?} is not available; check its plugin install is enabled and granted",
                conn.provider_key
            ))
        })?;
        let plugin_revision = match conn.provider_entry_key.as_deref() {
            Some(entry_key) => {
                payroll_plugin::plugin_provider_revision(&mut ctx.tx, org_id, entry_key).await?
            }
            None => None,
        };
        let timezone = resolve_timezone(&mut ctx, org_id, input.timezone).await?;
        let period = core_payroll::PayPeriod {
            from: input.period_from,
            to: input.period_to,
            timezone,
        };
        let (start, end) = period.bounds_utc().map_err(payroll_validation)?;
        let inputs = core_db::payroll::load_entry_inputs(&mut ctx.tx, org_id, start, end).await?;
        let dataset = assemble_dataset(&period, inputs).map_err(payroll_validation)?;
        let worker_rows =
            core_db::payroll::list_worker_mappings(&mut ctx.tx, org_id, conn.id, None).await?;
        let code_rows =
            core_db::payroll::list_pay_code_mappings(&mut ctx.tx, org_id, conn.id).await?;
        let mapping = load_mapping_snapshot(worker_rows, code_rows);
        let refusal = validate_mappings(&dataset, &mapping.workers, &mapping.pay_codes);
        Ok((
            ctx,
            RunSnapshot {
                conn,
                provider: resolved.provider,
                plugin_revision,
                dataset,
                mapping,
                refusal,
            },
        ))
    })
    .await
}

async fn compute_run(state: &AppState, snapshot: &RunSnapshot) -> ApiResult<ComputedRun> {
    let mut computed = ComputedRun {
        status: "ready".into(),
        error_code: None,
        error_detail: None,
        refusal_json: None,
        artifact: None,
    };
    if !snapshot.refusal.is_clean() {
        computed.status = "held".into();
        computed.error_code = Some("mapping_incomplete".into());
        computed.error_detail = Some(snapshot.refusal.summary());
        computed.refusal_json =
            Some(serde_json::to_value(&snapshot.refusal).unwrap_or(Value::Null));
        return Ok(computed);
    }
    // Provider validation and artifact generation run outside every database
    // transaction. The final write rechecks the connection snapshot, mapping
    // version and pinned plugin revision before persisting a run.
    let pctx = provider_context(state, &snapshot.conn)?;
    let validation_request = core_payroll::MappingValidationRequest {
        workers: snapshot.mapping.workers.clone(),
        pay_codes: snapshot.mapping.pay_codes.clone(),
    };
    match snapshot
        .provider
        .validate_mappings(&pctx, &validation_request)
        .await
    {
        Ok(result) if !result.ok => {
            computed.status = "held".into();
            computed.error_code = Some("provider_mapping_rejected".into());
            computed.error_detail = Some(provider_issue_detail(&result.issues));
        }
        Err(e) => {
            computed.status = "failed".into();
            computed.error_code = Some(e.code().to_string());
            computed.error_detail = e.detail();
        }
        Ok(_) => {
            let artifact_request = ArtifactRequest {
                dataset: &snapshot.dataset,
                workers: &snapshot.mapping.workers,
                pay_codes: &snapshot.mapping.pay_codes,
            };
            match snapshot
                .provider
                .generate_artifact(&pctx, &artifact_request)
                .await
            {
                Ok(generated) => computed.artifact = Some(generated),
                Err(e) => {
                    computed.status = "failed".into();
                    computed.error_code = Some(e.code().to_string());
                    computed.error_detail = e.detail();
                }
            }
        }
    }
    Ok(computed)
}

#[allow(clippy::too_many_arguments)]
async fn write_run(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    staff_id: Option<Uuid>,
    actor: &Actor,
    snapshot: &RunSnapshot,
    computed: &ComputedRun,
    write: RunWriteInput<'_>,
) -> ApiResult<MutationOutcome<RunMutationResponse>> {
    org_tx::with_org_tx(state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: ENTITY_RUN,
                entity_id: None,
                key: write.key,
                fingerprint: write.fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        if let Some(source) = write.retry_source.as_ref() {
            check_retry_source(&mut ctx, org_id, source.run_id, source.version).await?;
        }
        let fresh = core_db::payroll::lock_connection_for_mapping_snapshot(
            &mut ctx.tx,
            org_id,
            snapshot.conn.id,
        )
        .await
        .map_err(|e| instant::mutation_scope_err(e.into()))?;
        if !connection_snapshot_unchanged(&snapshot.conn, &fresh) {
            let key = write.key;
            if let Some(key) = key {
                instant::release_claim(&mut ctx, key).await?;
            }
            return Err(ApiError::Conflict(
                "the connection or its mappings changed while the provider was validating; create the run again"
                    .into(),
            ));
        }
        let current_plugin_revision = match fresh.provider_entry_key.as_deref() {
            Some(entry_key) => {
                payroll_plugin::plugin_provider_revision(&mut ctx.tx, org_id, entry_key).await?
            }
            None => None,
        };
        if current_plugin_revision != snapshot.plugin_revision {
            let key = write.key;
            if let Some(key) = key {
                instant::release_claim(&mut ctx, key).await?;
            }
            return Err(ApiError::Conflict(
                "the payroll provider plugin changed while it was validating; create the run again"
                    .into(),
            ));
        }
        let previous = core_db::payroll::latest_run_for_period(
            &mut ctx.tx,
            org_id,
            fresh.id,
            snapshot.dataset.period.from,
            snapshot.dataset.period.to,
            &snapshot.dataset.period.timezone,
        )
        .await?;
        let previous_run_id = previous.as_ref().map(|r| r.id);
        let run_version = previous.as_ref().map(|r| r.run_version + 1).unwrap_or(1);
        let diff_json = match previous.as_ref() {
            Some(prev) => {
                let prev_dataset: PayrollDataset =
                    serde_json::from_value(prev.dataset_snapshot.clone()).map_err(|e| {
                        ApiError::Internal(anyhow::anyhow!(
                            "corrupt previous payroll run dataset snapshot: {e}"
                        ))
                    })?;
                let diff = dataset_diff(&prev_dataset, &snapshot.dataset);
                Some(serde_json::to_value(diff).map_err(|e| {
                    ApiError::Internal(anyhow::anyhow!("payroll diff serialize: {e}"))
                })?)
            }
            None => None,
        };
        let dataset_json = serde_json::to_value(&snapshot.dataset)
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("dataset serialize: {e}")))?;
        let mapping_json = serde_json::to_value(&snapshot.mapping)
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("mapping serialize: {e}")))?;
        let run_id = Uuid::now_v7();
        let artifact_filename = computed
            .artifact
            .as_ref()
            .map(|artifact| artifact.filename.as_str());
        let content_hash = computed
            .artifact
            .as_ref()
            .map(|artifact| artifact.sha256.as_str());
        let row = core_db::payroll::insert_run(
            &mut ctx.tx,
            &NewPayrollRun {
                id: run_id,
                org_id,
                connection_id: fresh.id,
                provider_key: &fresh.provider_key,
                period_from: snapshot.dataset.period.from,
                period_to: snapshot.dataset.period.to,
                timezone: &snapshot.dataset.period.timezone,
                status: &computed.status,
                run_version,
                retry_of_run_id: write.retry_of_run_id(),
                previous_run_id,
                dataset_snapshot: &dataset_json,
                mapping_snapshot: &mapping_json,
                mapping_version: fresh.mapping_version,
                total_minutes: snapshot.dataset.total_minutes,
                total_entries: snapshot.dataset.total_entries as i32,
                total_workers: snapshot.dataset.worker_totals.len() as i32,
                content_hash,
                artifact_filename,
                refusal: computed.refusal_json.as_ref(),
                diff: diff_json.as_ref(),
                error_code: computed.error_code.as_deref(),
                error_detail: computed.error_detail.as_deref(),
                created_by: staff_id,
            },
        )
        .await?;
        if let Some(generated) = computed.artifact.as_ref() {
            core_db::payroll::insert_artifact(
                &mut ctx.tx,
                org_id,
                row.id,
                &generated.filename,
                &generated.content_type,
                &generated.bytes,
                &generated.sha256,
            )
            .await?;
        }
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor.clone(),
                "payroll.export_created",
                ENTITY_RUN,
                &row.id.to_string(),
                json!({
                    "run_id": row.id,
                    "connection_id": row.connection_id,
                    "provider_key": row.provider_key,
                    "status": row.status,
                    "run_version": row.run_version,
                    "total_minutes": row.total_minutes,
                    "total_entries": row.total_entries,
                    "content_hash": row.content_hash,
                    "retry_of_run_id": row.retry_of_run_id,
                    "previous_run_id": row.previous_run_id,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_EXPORT_CREATED,
            ENTITY_RUN,
            Some(row.id.to_string().as_str()),
            &export_event_payload(&row),
        )
        .await?;
        let view = run_detail(&row, computed.artifact.is_some())?;
        let seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: ENTITY_RUN,
                entity_id: row.id,
                version: write.version,
            },
        )
        .await?;
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY_RUN,
                entity_id: row.id,
                op: write.op,
                seq,
                before: None,
                after: run_payload_value(&view),
                updated_at: row.updated_at,
                key: write.key,
                payload: &view,
                provenance: write.provenance,
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(RunMutationResponse { run: view, mutation }),
        ))
    })
    .await
}

fn run_payload_value(view: &PayrollRunDetailView) -> Value {
    serde_json::to_value(view).unwrap_or(Value::Null)
}

// --- run handlers ---------------------------------------------------------------

/// POST /api/v1/org/payroll/runs — create an export run from approved time
/// in the period. Read-only preview is separate; this writes the snapshot
/// and a deterministic artifact (or holds the run itemised when mappings are
/// incomplete). Idempotency-keyed.
#[utoipa::path(operation_id = "payroll_runs_create", post, path = "/api/org/payroll/runs", tag = "payroll", security(("bearer" = [])),
    request_body = CreateRunRequest,
    responses(
        (status = 200, body = RunMutationResponse),
        (status = 403),
        (status = 404, description = "connection not found in scope"),
        (status = 409, description = "idempotency key reused or version conflict"),
        (status = 422, description = "invalid period or timezone")
    ))]
pub async fn create_run(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<CreateRunRequest>,
) -> ApiResult<Json<RunMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    let provenance = write_provenance(&authed);

    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();
    let version = req.instant.version;

    if let Some(replay) =
        precheck_run_replay(&state, org_id, user_id, key.as_deref(), &fingerprint).await?
    {
        return Ok(Json(replay.into_response()?));
    }
    let snapshot = snapshot_run(
        &state,
        org_id,
        user_id,
        RunBuildInput {
            connection_id: req.connection_id,
            period_from: req.period_from,
            period_to: req.period_to,
            timezone: req.timezone.as_deref(),
        },
        None,
    )
    .await?;
    let computed = compute_run(&state, &snapshot).await?;
    let outcome = write_run(
        &state,
        org_id,
        user_id,
        staff_id,
        &actor,
        &snapshot,
        &computed,
        RunWriteInput {
            key: key.as_deref(),
            fingerprint: &fingerprint,
            version,
            op: "create",
            provenance,
            retry_source: None,
        },
    )
    .await?;
    Ok(Json(outcome.into_response()?))
}

/// POST /api/v1/org/payroll/runs/{id}/retry — re-check a held run or retry a
/// failed one as a NEW immutable run (never overwrites the prior run).
#[utoipa::path(operation_id = "payroll_runs_retry", post, path = "/api/org/payroll/runs/{id}/retry", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = SubmitRunRequest,
    responses(
        (status = 200, body = RunMutationResponse),
        (status = 403),
        (status = 404),
        (status = 409, description = "only held or failed runs can be retried"),
        (status = 422)
    ))]
pub async fn retry_run(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<SubmitRunRequest>,
) -> ApiResult<Json<RunMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    let provenance = write_provenance(&authed);
    let fingerprint =
        json!({ "action": "retry", "run_id": id, "key": req.instant.idempotency_key });
    let key = req.instant.idempotency_key.clone();
    let version = req.instant.version;

    if let Some(replay) =
        precheck_run_replay(&state, org_id, user_id, key.as_deref(), &fingerprint).await?
    {
        return Ok(Json(replay.into_response()?));
    }
    let source = {
        let mut tx = org_tx::begin(&state, org_id, user_id).await?;
        let row = core_db::payroll::get_run(&mut tx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        tx.commit().await?;
        row
    };
    let retry_source = RetrySource {
        run_id: id,
        version,
    };
    let snapshot = snapshot_run(
        &state,
        org_id,
        user_id,
        RunBuildInput {
            connection_id: source.connection_id,
            period_from: source.period_from,
            period_to: source.period_to,
            timezone: Some(source.timezone.as_str()),
        },
        Some(retry_source),
    )
    .await?;
    let computed = compute_run(&state, &snapshot).await?;
    let outcome = write_run(
        &state,
        org_id,
        user_id,
        staff_id,
        &actor,
        &snapshot,
        &computed,
        RunWriteInput {
            key: key.as_deref(),
            fingerprint: &fingerprint,
            version: None,
            op: "retry",
            provenance,
            retry_source: Some(RetrySource {
                run_id: id,
                version,
            }),
        },
    )
    .await?;
    Ok(Json(outcome.into_response()?))
}

/// POST /api/v1/org/payroll/runs/{id}/submit — explicit staff action to
/// submit a ready API-mode run to its provider. A succeeded run is never
/// submitted again; a retry re-sends with the run id as the provider
/// idempotency key so a crash/replay cannot double-submit.
#[utoipa::path(operation_id = "payroll_runs_submit", post, path = "/api/org/payroll/runs/{id}/submit", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = SubmitRunRequest,
    responses(
        (status = 200, body = RunMutationResponse),
        (status = 403),
        (status = 404),
        (status = 409, description = "run is not submittable (held, failed, file-only provider)"),
        (status = 422)
    ))]
pub async fn submit_run(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<SubmitRunRequest>,
) -> ApiResult<Json<RunMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    let provenance = write_provenance(&authed);
    let key = req.instant.idempotency_key.clone();
    let version = req.instant.version;
    let fingerprint = json!({
        "action": "submit",
        "run_id": id,
        "key": req.instant.idempotency_key,
        "version": req.instant.version,
    });

    // A replay of the same key returns the stored response before any state
    // gate or provider call. A fresh claim here is rolled back by dropping
    // the transaction; the real claim happens in phase 2.
    if key.is_some() {
        let mut ctx = org_tx::begin(&state, org_id, user_id).await?;
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: ENTITY_RUN,
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            let replayed: RunMutationResponse =
                MutationOutcome::<RunMutationResponse>::Replayed(stored).into_response()?;
            return Ok(Json(replayed));
        }
        // Dropped without commit: the probe claim (if any) rolls back.
    }

    // Read-only precheck: decide whether a provider call is needed.
    let pre = {
        let mut tx = org_tx::begin(&state, org_id, user_id).await?;
        let run = core_db::payroll::get_run(&mut tx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let artifact = optional_artifact(&mut tx.tx, org_id, id).await?;
        tx.commit().await?;
        (run, artifact)
    };
    let (pre_run, pre_artifact) = pre;

    if pre_run.status == "held" {
        return Err(ApiError::Conflict(
            "this export is held: resolve the unmapped workers or pay codes and retry it".into(),
        ));
    }
    if pre_run.status == "failed" {
        return Err(ApiError::Conflict(
            "this export failed; retry creates a new run instead of resubmitting this one".into(),
        ));
    }
    if pre_run.status == "draft" {
        return Err(ApiError::Conflict(
            "a draft payroll export cannot be submitted".into(),
        ));
    }

    // A succeeded run is returned unchanged — never submitted twice.
    if pre_run.status == "succeeded" {
        let outcome = record_existing_run(
            &state,
            org_id,
            user_id,
            id,
            key.as_deref(),
            version,
            &fingerprint,
            provenance.clone(),
        )
        .await?;
        return Ok(Json(outcome));
    }

    let (provider, conn_row) = {
        let mut tx = org_tx::begin(&state, org_id, user_id).await?;
        let row = core_db::payroll::get_connection(&mut tx.tx, org_id, pre_run.connection_id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let resolved = resolve_provider(
            &state,
            &mut tx.tx,
            org_id,
            &pre_run.provider_key,
            row.provider_entry_key.as_deref(),
        )
        .await?
        .ok_or_else(|| {
            ApiError::Conflict(format!(
                "payroll provider {:?} is not available; check its plugin install is enabled and granted",
                pre_run.provider_key
            ))
        })?;
        tx.commit().await?;
        (resolved.provider, row)
    };
    let caps = provider.capabilities();
    if caps.handoff == HandoffMode::FileArtifact {
        return Err(ApiError::Conflict(
            "this provider generates a downloadable file; download the artifact instead of submitting"
                .into(),
        ));
    }
    let pctx = provider_context(&state, &conn_row)?;

    // Reconcile a previously submitted run that carries a provider
    // reference before deciding to call submit again.
    let mut reconciled: Option<
        Result<core_payroll::SubmissionReceipt, core_payroll::ProviderError>,
    > = None;
    if pre_run.status == "submitted" {
        if let Some(reference) = pre_run.provider_reference.clone() {
            match provider.fetch_status(&pctx, &reference).await {
                Ok(status) if status.state == ProviderStatusState::Succeeded => {
                    reconciled = Some(Ok(core_payroll::SubmissionReceipt {
                        provider_reference: reference,
                        status: "succeeded".into(),
                        detail: status.detail,
                    }));
                }
                Ok(status) if status.state == ProviderStatusState::Failed => {
                    reconciled = Some(Err(core_payroll::ProviderError::Rejected {
                        detail: status.detail,
                    }));
                }
                Ok(_) => {
                    // Still submitted/unknown: return the current row without
                    // calling submit again.
                    let outcome = record_existing_run(
                        &state,
                        org_id,
                        user_id,
                        id,
                        key.as_deref(),
                        version,
                        &fingerprint,
                        provenance.clone(),
                    )
                    .await?;
                    return Ok(Json(outcome));
                }
                Err(error) => {
                    // A reconciliation failure is not "still submitted": say
                    // the provider could not be reached so the operator can
                    // retry rather than assuming the run is healthy.
                    return Err(ApiError::Unavailable(format!(
                        "could not reconcile payroll submission ({}): {}",
                        error.code(),
                        error
                            .detail()
                            .unwrap_or_else(|| "provider did not answer".into())
                    )));
                }
            }
        }
    }

    // Phase 1: claim/resume the request-key reservation, validate or reuse its
    // version seq, mark the attempt submitted, and commit BEFORE the provider
    // call, so a rejected version never starts an export and a crash leaves an
    // honest state; the provider idempotency key (the run id) makes replay safe.
    let request_hash = instant::request_hash(ENTITY_RUN, &fingerprint);
    let (reserved_seq, attempt_id) = {
        let mut ctx = org_tx::begin(&state, org_id, user_id).await?;
        // Lock the run before touching attempts so a concurrent phase-two
        // failure check and a new reservation serialize on the same row.
        core_db::payroll::lock_run(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let new_attempt_id = Uuid::now_v7();
        let (attempt, inserted) = core_db::payroll::reserve_or_resume_submission_attempt(
            &mut ctx.tx,
            org_id,
            id,
            new_attempt_id,
            key.as_deref(),
            &request_hash,
        )
        .await
        .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let (seq, attempt_id) = if inserted {
            let seq = match instant::entity_seq(
                &mut ctx,
                instant::SeqSpec {
                    entity: ENTITY_RUN,
                    entity_id: id,
                    version,
                },
            )
            .await
            {
                Ok(seq) => seq,
                Err(error) => {
                    if matches!(error, ApiError::VersionConflict { .. }) {
                        let current = core_db::payroll::get_run(&mut ctx.tx, org_id, id)
                            .await
                            .map_err(|e| instant::mutation_scope_err(e.into()))?;
                        if current.status == "succeeded" {
                            let _ = ctx.tx.rollback().await;
                            // A racing submit already succeeded; do not
                            // revalidate the version this request carried.
                            let outcome = record_existing_run(
                                &state,
                                org_id,
                                user_id,
                                id,
                                key.as_deref(),
                                None,
                                &fingerprint,
                                provenance.clone(),
                            )
                            .await?;
                            return Ok(Json(outcome));
                        }
                    }
                    return Err(error);
                }
            };
            core_db::payroll::set_submission_attempt_reserved_seq(
                &mut ctx.tx,
                org_id,
                attempt.id,
                seq,
            )
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
            (seq, attempt.id)
        } else {
            if attempt.run_id != id || attempt.request_hash != request_hash {
                return Err(ApiError::IdempotencyKeyReused);
            }
            if attempt.state == "pending" && attempt.lease_active {
                return Err(ApiError::Conflict(
                    "a payroll submission with this request key is already in flight; wait for it to finish"
                        .into(),
                ));
            }
            match attempt.state.as_str() {
                "pending" | "uncertain" | "failed" => {
                    if attempt.state == "pending" {
                        // The lease expired while this attempt was pending, so
                        // an earlier provider call may have been accepted
                        // without its result being recorded. Keep the run
                        // uncertain until this call settles so a rejection
                        // cannot make it retryable under a new provider key.
                        core_db::payroll::mark_run_submission_outcome_unknown(
                            &mut ctx.tx,
                            org_id,
                            id,
                            "network_failed",
                            Some("previous submission attempt lease expired before recording an outcome"),
                        )
                        .await
                        .map_err(|e| instant::mutation_scope_err(e.into()))?;
                    }
                    // Renew the in-flight lease before calling the provider. A
                    // rejection that could not fail the run while another
                    // attempt was unresolved also leaves the key resumable.
                    core_db::payroll::set_submission_attempt_state(
                        &mut ctx.tx,
                        org_id,
                        attempt.id,
                        "pending",
                        None,
                        None,
                    )
                    .await
                    .map_err(|e| instant::mutation_scope_err(e.into()))?;
                }
                "succeeded" => {
                    // The first request committed its response after our
                    // replay probe; roll back and replay that completed
                    // response instead of returning a conflict.
                    let _ = ctx.tx.rollback().await;
                    let outcome = record_existing_run(
                        &state,
                        org_id,
                        user_id,
                        id,
                        key.as_deref(),
                        version,
                        &fingerprint,
                        provenance.clone(),
                    )
                    .await?;
                    return Ok(Json(outcome));
                }
                other => {
                    return Err(ApiError::Conflict(format!(
                        "idempotency key is already committing a {other} submission"
                    )));
                }
            }
            let reserved = attempt.reserved_seq.ok_or_else(|| {
                ApiError::Conflict("submission reservation is incomplete; retry".into())
            })?;
            let current = instant::current_seq(&mut ctx, ENTITY_RUN, id).await?;
            if current != reserved {
                return Err(ApiError::VersionConflict {
                    expected: current,
                    provided: version.unwrap_or(reserved),
                });
            }
            if let Some(provided) = version {
                if provided != reserved - 1 {
                    return Err(ApiError::VersionConflict {
                        expected: reserved - 1,
                        provided,
                    });
                }
            }
            (reserved, attempt.id)
        };
        let phase1_actor = actor.clone();
        let row =
            match core_db::payroll::mark_run_submitted(&mut ctx.tx, org_id, id, staff_id).await {
                Ok(row) => row,
                Err(core_db::DbError::Conflict(_)) => {
                    let current = core_db::payroll::get_run(&mut ctx.tx, org_id, id)
                        .await
                        .map_err(|e| instant::mutation_scope_err(e.into()))?;
                    if current.status == "succeeded" {
                        let _ = ctx.tx.rollback().await;
                        // A racing submit already succeeded; do not
                        // revalidate the version this request carried.
                        let outcome = record_existing_run(
                            &state,
                            org_id,
                            user_id,
                            id,
                            key.as_deref(),
                            None,
                            &fingerprint,
                            provenance.clone(),
                        )
                        .await?;
                        return Ok(Json(outcome));
                    }
                    return Err(instant::mutation_scope_err(
                        core_db::DbError::Conflict(
                            "only a ready payroll export can be submitted".into(),
                        )
                        .into(),
                    ));
                }
                Err(error) => return Err(instant::mutation_scope_err(error.into())),
            };
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                phase1_actor,
                "payroll.export_submitted",
                ENTITY_RUN,
                &id.to_string(),
                json!({ "run_id": id, "connection_id": row.connection_id }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_EXPORT_STATE_CHANGED,
            ENTITY_RUN,
            Some(id.to_string().as_str()),
            &export_event_payload(&row),
        )
        .await?;
        ctx.commit().await?;
        (seq, attempt_id)
    };

    let provider_result = match reconciled {
        Some(result) => result,
        None => {
            let dataset: PayrollDataset = serde_json::from_value(pre_run.dataset_snapshot.clone())
                .map_err(|e| {
                    ApiError::Internal(anyhow::anyhow!("corrupt payroll run dataset snapshot: {e}"))
                })?;
            let mapping: MappingSnapshot = serde_json::from_value(pre_run.mapping_snapshot.clone())
                .map_err(|e| {
                    ApiError::Internal(anyhow::anyhow!("corrupt payroll run mapping snapshot: {e}"))
                })?;
            let artifact_for_submit: Option<GeneratedArtifact> =
                pre_artifact.as_ref().map(|a| GeneratedArtifact {
                    filename: a.filename.clone(),
                    content_type: a.content_type.clone(),
                    bytes: a.bytes.clone(),
                    sha256: a.sha256.clone(),
                });
            let idempotency_key = id.to_string();
            provider
                .submit(
                    &pctx,
                    &SubmissionRequest {
                        dataset: &dataset,
                        workers: &mapping.workers,
                        pay_codes: &mapping.pay_codes,
                        artifact: artifact_for_submit.as_ref(),
                        idempotency_key: &idempotency_key,
                    },
                )
                .await
        }
    };

    // A timeout, dropped connection or provider-unavailable response leaves
    // acceptance unknown. Keep the run `submitted` with the error recorded and
    // DO NOT store a response under the request key, so an explicit resend
    // uses the same run id (the provider idempotency key) without a new key.
    if let Err(error) = &provider_result {
        if error.acceptance_unknown() {
            let error_code = error.code();
            let error_detail = error.detail();
            let uncertain_actor = actor.clone();
            let uncertain_detail = error_detail.clone();
            let raced_key = key.clone();
            let raced_fingerprint = fingerprint.clone();
            let raced_provenance = provenance.clone();
            let raced_has_artifact = pre_artifact.is_some();
            let raced_success =
                org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
                    if let InstantClaim::Replay(stored) = instant::claim(
                        &mut ctx,
                        instant::ClaimSpec {
                            entity: ENTITY_RUN,
                            entity_id: Some(id),
                            key: raced_key.as_deref(),
                            fingerprint: &raced_fingerprint,
                        },
                    )
                    .await?
                    {
                        return Ok((ctx, Some(MutationOutcome::Replayed(stored))));
                    }
                    let before = core_db::payroll::lock_run(&mut ctx.tx, org_id, id)
                        .await
                        .map_err(|e| instant::mutation_scope_err(e.into()))?;
                    if before.status == "succeeded" {
                        core_db::payroll::set_submission_attempt_state(
                            &mut ctx.tx,
                            org_id,
                            attempt_id,
                            "succeeded",
                            None,
                            None,
                        )
                        .await
                        .map_err(|e| instant::mutation_scope_err(e.into()))?;
                        let view = run_detail(
                            &before,
                            raced_has_artifact || before.content_hash.is_some(),
                        )?;
                        let mutation = instant::record(
                            &mut ctx,
                            instant::RecordSpec {
                                entity: ENTITY_RUN,
                                entity_id: id,
                                op: "submit",
                                seq: reserved_seq,
                                before: None,
                                after: run_payload_value(&view),
                                updated_at: before.updated_at,
                                key: raced_key.as_deref(),
                                payload: &view,
                                provenance: raced_provenance,
                            },
                        )
                        .await?;
                        return Ok((
                            ctx,
                            Some(MutationOutcome::Applied(RunMutationResponse {
                                run: view,
                                mutation,
                            })),
                        ));
                    }
                    // No terminal response will be stored for this request,
                    // so release the fresh idempotency claim before committing
                    // the uncertain outcome.
                    if let Some(request_key) = raced_key.as_deref() {
                        instant::release_claim(&mut ctx, request_key).await?;
                    }
                    let row = core_db::payroll::mark_run_submission_uncertain(
                        &mut ctx.tx,
                        org_id,
                        id,
                        error_code,
                        uncertain_detail.as_deref(),
                    )
                    .await
                    .map_err(|e| instant::mutation_scope_err(e.into()))?;
                    core_db::payroll::set_submission_attempt_state(
                        &mut ctx.tx,
                        org_id,
                        attempt_id,
                        "uncertain",
                        Some(error_code),
                        uncertain_detail.as_deref(),
                    )
                    .await
                    .map_err(|e| instant::mutation_scope_err(e.into()))?;
                    core_db::audit::insert(
                        &mut *ctx.tx,
                        &audit_event(
                            org_id,
                            uncertain_actor,
                            "payroll.export_submission_uncertain",
                            ENTITY_RUN,
                            &id.to_string(),
                            json!({
                                "run_id": id,
                                "connection_id": row.connection_id,
                                "error_code": error_code,
                            }),
                        ),
                    )
                    .await?;
                    ctx.emit(
                        types::PAYROLL_EXPORT_STATE_CHANGED,
                        ENTITY_RUN,
                        Some(id.to_string().as_str()),
                        &export_event_payload(&row),
                    )
                    .await?;
                    Ok((ctx, None))
                })
                .await?;
            if let Some(outcome) = raced_success {
                return Ok(Json(outcome.into_response()?));
            }
            return Err(ApiError::Unavailable(format!(
                "payroll submission outcome is unknown ({error_code}): {}; the run stays submitted and can be submitted again",
                error_detail.as_deref().unwrap_or("provider did not answer")
            )));
        }
    }

    // Phase 2: persist the terminal state under the idempotency envelope. If
    // a definitive rejection arrives while another attempt on this run is
    // still unresolved, leave the run submitted (preserving the uncertain
    // error) and release the request key so recovery can resend the run.
    let phase2_actor = actor;
    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: ENTITY_RUN,
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        let before = core_db::payroll::lock_run(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let mut non_terminal = false;
        let (row, store_key) = match provider_result {
            Ok(receipt) => {
                let row = if before.status == "succeeded" {
                    before
                } else {
                    let row = core_db::payroll::mark_run_succeeded(
                        &mut ctx.tx,
                        org_id,
                        id,
                        &receipt.provider_reference,
                    )
                    .await
                    .map_err(|e| instant::mutation_scope_err(e.into()))?;
                    core_db::audit::insert(
                        &mut *ctx.tx,
                        &audit_event(
                            org_id,
                            phase2_actor.clone(),
                            "payroll.export_succeeded",
                            ENTITY_RUN,
                            &id.to_string(),
                            json!({
                                "run_id": id,
                                "connection_id": row.connection_id,
                                "provider_reference": receipt.provider_reference,
                            }),
                        ),
                    )
                    .await?;
                    ctx.emit(
                        types::PAYROLL_EXPORT_STATE_CHANGED,
                        ENTITY_RUN,
                        Some(id.to_string().as_str()),
                        &export_event_payload(&row),
                    )
                    .await?;
                    row
                };
                core_db::payroll::set_submission_attempt_state(
                    &mut ctx.tx,
                    org_id,
                    attempt_id,
                    "succeeded",
                    None,
                    None,
                )
                .await
                .map_err(|e| instant::mutation_scope_err(e.into()))?;
                (row, key.as_deref())
            }
            Err(e) => {
                let detail = e.detail();
                core_db::payroll::set_submission_attempt_state(
                    &mut ctx.tx,
                    org_id,
                    attempt_id,
                    "failed",
                    Some(e.code()),
                    detail.as_deref(),
                )
                .await
                .map_err(|e| instant::mutation_scope_err(e.into()))?;
                if before.status == "succeeded" {
                    // A racing submit already landed the success; keep it.
                    (before, key.as_deref())
                } else {
                    let other_unresolved =
                        core_db::payroll::run_has_other_unresolved_submission_attempt(
                            &mut ctx.tx,
                            org_id,
                            id,
                            attempt_id,
                        )
                        .await
                        .map_err(|e| instant::mutation_scope_err(e.into()))?;
                    if before.submission_uncertain || other_unresolved {
                        if let Some(request_key) = key.as_deref() {
                            instant::release_claim(&mut ctx, request_key).await?;
                        }
                        non_terminal = true;
                        (before, None)
                    } else {
                        let row = core_db::payroll::mark_run_failed(
                            &mut ctx.tx,
                            org_id,
                            id,
                            e.code(),
                            detail.as_deref(),
                        )
                        .await
                        .map_err(|e| instant::mutation_scope_err(e.into()))?;
                        core_db::audit::insert(
                            &mut *ctx.tx,
                            &audit_event(
                                org_id,
                                phase2_actor.clone(),
                                "payroll.export_failed",
                                ENTITY_RUN,
                                &id.to_string(),
                                json!({
                                    "run_id": id,
                                    "connection_id": row.connection_id,
                                    "error_code": e.code(),
                                }),
                            ),
                        )
                        .await?;
                        ctx.emit(
                            types::PAYROLL_EXPORT_STATE_CHANGED,
                            ENTITY_RUN,
                            Some(id.to_string().as_str()),
                            &export_event_payload(&row),
                        )
                        .await?;
                        (row, key.as_deref())
                    }
                }
            }
        };
        let view = run_detail(&row, pre_artifact.is_some() || row.content_hash.is_some())?;
        if non_terminal {
            // Keep the reserved sequence available for the eventual terminal
            // result: this response is not stored under the request key and
            // must not consume an entity_writes row.
            let mutation = instant::MutationMeta {
                seq: reserved_seq.saturating_sub(1),
                version: reserved_seq.saturating_sub(1),
                updated_at: row.updated_at,
                before: None,
                after: run_payload_value(&view),
                idempotency_key: None,
            };
            return Ok((
                ctx,
                MutationOutcome::Applied(RunMutationResponse {
                    run: view,
                    mutation,
                }),
            ));
        }
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY_RUN,
                entity_id: id,
                op: "submit",
                seq: reserved_seq,
                before: None,
                after: run_payload_value(&view),
                updated_at: row.updated_at,
                key: store_key,
                payload: &view,
                provenance,
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(RunMutationResponse {
                run: view,
                mutation,
            }),
        ))
    })
    .await?;
    Ok(Json(outcome.into_response()?))
}

#[allow(clippy::too_many_arguments)]
async fn record_existing_run(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    id: Uuid,
    key: Option<&str>,
    version: Option<i64>,
    fingerprint: &Value,
    provenance: instant::ProvenanceContext,
) -> ApiResult<RunMutationResponse> {
    let key_owned = key.map(str::to_string);
    let fingerprint = fingerprint.clone();
    let response = org_tx::with_org_tx(state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: ENTITY_RUN,
                entity_id: Some(id),
                key: key_owned.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            let replayed: RunMutationResponse =
                MutationOutcome::<RunMutationResponse>::Replayed(stored).into_response()?;
            return Ok((ctx, replayed));
        }
        let row = core_db::payroll::get_run(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(e.into()))?;
        let artifact = optional_artifact(&mut ctx.tx, org_id, id).await?;
        let view = run_detail(&row, artifact.is_some())?;
        let seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: ENTITY_RUN,
                entity_id: id,
                version,
            },
        )
        .await?;
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY_RUN,
                entity_id: id,
                op: "submit_noop",
                seq,
                before: None,
                after: run_payload_value(&view),
                updated_at: row.updated_at,
                key: key_owned.as_deref(),
                payload: &view,
                provenance,
            },
        )
        .await?;
        Ok((
            ctx,
            RunMutationResponse {
                run: view,
                mutation,
            },
        ))
    })
    .await?;
    Ok(response)
}

/// GET /api/v1/org/payroll/runs — paged, filterable export history.
#[utoipa::path(operation_id = "payroll_runs_list", get, path = "/api/org/payroll/runs", tag = "payroll", security(("bearer" = [])),
    params(PayrollRunListQuery),
    responses((status = 200, body = PayrollRunListResponse), (status = 403), (status = 422, description = "invalid filter")))]
pub async fn list_runs(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<PayrollRunListQuery>,
) -> ApiResult<Json<PayrollRunListResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let status_filter = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(raw) => {
            if !matches!(
                raw,
                "draft" | "ready" | "submitted" | "succeeded" | "held" | "failed"
            ) {
                return Err(ApiError::Validation(format!(
                    "invalid status {raw:?}; expected draft, ready, submitted, succeeded, held or failed"
                )));
            }
            Some(raw.to_string())
        }
    };
    let limit = q.limit.unwrap_or(50).clamp(1, MAX_RUNS);
    let offset = q.offset.unwrap_or(0).max(0);
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let (rows, total) = core_db::payroll::list_runs(
        &mut tx.tx,
        org_id,
        &RunFilters {
            connection_id: q.connection_id,
            status: status_filter,
            period_from: q.period_from,
            period_to: q.period_to,
            limit,
            offset,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(Json(PayrollRunListResponse {
        runs: rows.iter().map(run_summary).collect(),
        total,
        limit,
        offset,
    }))
}

/// GET /api/v1/org/payroll/runs/{id} — one run with its immutable dataset,
/// mapping snapshot, refusal and diff.
#[utoipa::path(operation_id = "payroll_runs_get", get, path = "/api/org/payroll/runs/{id}", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = PayrollRunDetailView), (status = 403), (status = 404)))]
pub async fn get_run(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<PayrollRunDetailView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let row = core_db::payroll::get_run(&mut tx.tx, org_id, id)
        .await
        .map_err(ApiError::from)?;
    let has_artifact = optional_artifact(&mut tx.tx, org_id, id).await?.is_some();
    tx.commit().await?;
    Ok(Json(run_detail(&row, has_artifact)?))
}

/// GET /api/v1/org/payroll/runs/{id}/artifact — authenticated download of
/// the deterministic file bytes. Requires `payroll:manage` (the same
/// permission as creating/sending the export), never a bare signed link,
/// and writes an audit row + domain event in the same transaction.
#[utoipa::path(operation_id = "payroll_runs_artifact", get, path = "/api/org/payroll/runs/{id}/artifact", tag = "payroll", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, description = "the deterministic artifact bytes", content_type = "text/csv"),
        (status = 403),
        (status = 404, description = "run or artifact not found in scope")
    ))]
pub async fn download_artifact(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Response> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _staff_id) = acting_identity(&authed);
    let artifact = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let run = core_db::payroll::get_run(&mut ctx.tx, org_id, id)
            .await
            .map_err(ApiError::from)?;
        let artifact = core_db::payroll::get_artifact(&mut ctx.tx, org_id, id)
            .await
            .map_err(ApiError::from)?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "payroll.export_downloaded",
                ENTITY_RUN,
                &id.to_string(),
                json!({
                    "run_id": id,
                    "connection_id": run.connection_id,
                    "sha256": artifact.sha256,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::PAYROLL_EXPORT_DOWNLOADED,
            ENTITY_RUN,
            Some(id.to_string().as_str()),
            &serde_json::to_value(events::PayrollExportDownloaded {
                run_id: id,
                connection_id: run.connection_id,
                content_sha256: artifact.sha256.clone(),
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        Ok((ctx, artifact))
    })
    .await?;
    let mut filename: String = artifact
        .filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if filename.is_empty() {
        filename = format!("payroll-{id}.csv");
    }
    let content_type = if artifact.content_type.chars().any(|c| c.is_control()) {
        "application/octet-stream"
    } else {
        artifact.content_type.as_str()
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header("x-content-sha256", artifact.sha256.as_str())
        .body(Body::from(artifact.bytes))
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("artifact response build: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection_row() -> PayrollConnectionRow {
        let now = Utc::now();
        PayrollConnectionRow {
            id: Uuid::now_v7(),
            org_id: Uuid::now_v7(),
            provider_key: "deel".into(),
            provider_entry_key: None,
            label: "Deel".into(),
            base_url: None,
            settings: json!({}),
            sealed_secrets: None,
            secret_version: 1,
            mapping_version: 2,
            status: "unconfigured".into(),
            status_detail: None,
            last_tested_at: None,
            created_by: None,
            created_at: now,
            updated_at: now,
            worker_mapping_count: 0,
            pay_code_mapping_count: 0,
            run_count: 0,
        }
    }

    #[test]
    fn connection_snapshot_match_detects_mapping_and_connection_changes() {
        let snapshot = connection_row();
        let fresh = snapshot.clone();
        assert!(connection_snapshot_unchanged(&snapshot, &fresh));

        let mut mapping_changed = snapshot.clone();
        mapping_changed.mapping_version += 1;
        assert!(!connection_snapshot_unchanged(&snapshot, &mapping_changed));

        let mut settings_changed = snapshot.clone();
        settings_changed.settings = json!({ "company_code": "AB1" });
        assert!(!connection_snapshot_unchanged(&snapshot, &settings_changed));

        let mut secret_changed = snapshot.clone();
        secret_changed.sealed_secrets = Some(vec![1, 2, 3]);
        assert!(!connection_snapshot_unchanged(&snapshot, &secret_changed));
    }

    #[test]
    fn provider_issue_detail_keeps_short_lists_and_marks_truncation() {
        let short = vec!["issue one".to_string(), "issue two".to_string()];
        assert_eq!(provider_issue_detail(&short), "issue one; issue two");

        let long = vec!["x".repeat(MAX_PROVIDER_ISSUE_DETAIL_CHARS + 20)];
        let detail = provider_issue_detail(&long);
        assert!(detail.contains("truncated"));
        assert!(detail.chars().count() > MAX_PROVIDER_ISSUE_DETAIL_CHARS);
    }
}
