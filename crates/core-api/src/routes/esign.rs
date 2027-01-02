//! E-signature provider surface (issue #406).
//!
//! Purpose: the HTTP surface over `core-esign` and the e-signature ledger.
//! Provider catalogue, admin connections (sealed write-only credentials,
//! connection test gate, enable/disable, webhook token rotation), scanned PDF
//! uploads, signature requests (snapshot, recipients, send job, status,
//! timeline, void/resend/sync) and authenticated file downloads.
//!
//! Security posture:
//!   * every handler checks its own `esign:read` or `esign:manage` permission;
//!     sending a record-linked request also requires the linked record's edit
//!     permission. No API-key scope grants either key;
//!   * credentials are write-only, sealed with the MRSE1 envelope AAD-bound to
//!     `(org_id, connection_id, provider_key)`, and fail closed when unreadable.
//!     Responses carry presence only;
//!   * the public webhook is authenticated by the unguessable URL token plus
//!     the provider's constant-time signature check, bounded in size and rate;
//!   * signed copies are stored through the scan gate on the shared attachment
//!     key space and downloaded only through authenticated streaming (no
//!     presigned links);
//!   * provider callbacks never mutate quote or contract status, and never
//!     touch ticket `sign_offs`.
//!
//! Non-purpose: no in-app signature pad, no automatic quote/contract accept,
//! no bare signed download links.
//!
//! # Query style
//!
//! All SQL in this module uses compile-time checked SQLx macros with the
//! offline cache in `.sqlx/`.

pub use super::esign_bridge::connection_aad;
use super::esign_bridge::{self, PluginEsignProvider};
use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::org_tx::{self, OrgTx};
use crate::routes::ApiGeneration;
use crate::state::AppState;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, Extensions, HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use core_db::esign::{
    self, EsignConnectionRow, EsignEventRow, EsignFileRow, EsignRecipientRow, EsignRequestRow,
    RequestFilter,
};
use core_db::plugin_surface;
use core_domain::entities::{Actor, AuditEvent};
use core_domain::events::{self, types};
use core_domain::policy::{Action, Module, Permission};
use core_esign::{
    ConnectionTestResult, CreateEnvelopeRequest, EsignProvider, ProviderError, RecipientInput,
    RecipientRole,
};
use futures_util::StreamExt;
use rand::TryRng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use utoipa::ToSchema;
use uuid::Uuid;

const ENTITY_CONNECTION: &str = "esign_connection";
const ENTITY_REQUEST: &str = "esign_request";

const MAX_LABEL: usize = 120;
const MAX_BASE_URL: usize = 2048;
const MAX_SETTINGS_BYTES: usize = 16 * 1024;
const MAX_SECRET_VALUE_LEN: usize = 4096;
const MAX_WEBHOOK_BODY_BYTES: usize = 200 * 1024;
const MAX_WEBHOOK_PER_MINUTE: i64 = 120;
const TEMP_UPLOAD_TTL_MINUTES: i64 = 60;

fn read_perm() -> Permission {
    Permission::ViewEsign
}
fn manage_perm() -> Permission {
    Permission::ManageEsign
}
fn documents(action: Action) -> Permission {
    Permission::Matrix {
        module: Module::Documents,
        action,
    }
}
fn commercial(action: Action) -> Permission {
    Permission::Matrix {
        module: Module::Commercial,
        action,
    }
}
// --- routes --------------------------------------------------------------------

pub fn routes(gen: ApiGeneration) -> Router<AppState> {
    let base = gen.base();
    Router::new()
        .route(&format!("{base}/esign/providers"), get(list_providers))
        .route(
            &format!("{base}/esign/connections"),
            get(list_connections).post(create_connection),
        )
        .route(
            &format!("{base}/esign/connections/{{id}}"),
            axum::routing::patch(update_connection).delete(delete_connection),
        )
        .route(
            &format!("{base}/esign/connections/{{id}}/test"),
            post(test_connection),
        )
        .route(
            &format!("{base}/esign/connections/{{id}}/enable"),
            post(enable_connection),
        )
        .route(
            &format!("{base}/esign/connections/{{id}}/disable"),
            post(disable_connection),
        )
        .route(
            &format!("{base}/esign/connections/{{id}}/rotate-webhook-token"),
            post(rotate_webhook_token),
        )
        .route(
            &format!("{base}/esign/export-settings"),
            get(get_export_setting).put(update_export_setting),
        )
        // Raw-body PDF upload needs the per-route limit override because
        // axum's default caps bodies at 2 MiB; the handler still applies the
        // configured max_upload_bytes and the 16 MiB snapshot cap.
        .route(
            &format!("{base}/esign/uploads"),
            post(upload_temp_pdf).layer(axum::extract::DefaultBodyLimit::max(
                core_esign::MAX_SNAPSHOT_BYTES,
            )),
        )
        .route(
            &format!("{base}/esign/requests"),
            get(list_requests).post(create_request),
        )
        .route(&format!("{base}/esign/requests/{{id}}"), get(get_request))
        .route(
            &format!("{base}/esign/requests/{{id}}/void"),
            post(void_request),
        )
        .route(
            &format!("{base}/esign/requests/{{id}}/resend"),
            post(resend_request),
        )
        .route(
            &format!("{base}/esign/requests/{{id}}/sync"),
            post(sync_request),
        )
        .route(
            &format!("{base}/esign/requests/{{id}}/files/{{kind}}"),
            get(download_file),
        )
}

/// Public webhook endpoint: mounted unauthenticated on both API generations
/// (`/api/v1/webhooks/esign/{token}` canonical, plus the legacy alias).
pub fn public_routes(gen: ApiGeneration) -> Router<AppState> {
    let base = gen.base();
    Router::new().route(
        &format!("{base}/webhooks/esign/{{token}}"),
        post(esign_webhook),
    )
}

// --- wire types ----------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignProviderCatalogResponse {
    pub providers: Vec<EsignProviderView>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignSecretFieldView {
    pub name: String,
    pub label: String,
    pub required: bool,
    pub profile: String,
    /// `raw` | `bearer` | `basic`; None for a verify-only field.
    pub injection: Option<String>,
    pub header_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignProviderView {
    pub key: String,
    pub display_name: String,
    pub description: String,
    pub setup_guidance: String,
    pub provider_boundary: String,
    pub secret_fields: Vec<EsignSecretFieldView>,
    pub supports_connection_test: bool,
    pub supports_webhook: bool,
    pub webhook_secret_field: Option<String>,
    pub bundled: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignConnectionView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub provider_key: String,
    pub provider_name: String,
    pub provider_entry_key: String,
    pub label: String,
    pub base_url: Option<String>,
    pub settings: Value,
    /// Names only — credential values are write-only.
    pub secrets_set: Vec<String>,
    pub secrets_configured: bool,
    /// True when a sealed document exists but cannot be opened under the
    /// active key (fail closed).
    pub secrets_unreadable: bool,
    pub status: String,
    pub status_detail: Option<String>,
    pub config_version: i32,
    pub tested_config_version: Option<i32>,
    /// True until the current config version has passed a connection test.
    pub retest_required: bool,
    pub enabled: bool,
    pub webhook_token_configured: bool,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub webhook_token_rotated_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub last_tested_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub created_by: Option<Uuid>,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String, format = "date-time")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignConnectionTestResultView {
    pub ok: bool,
    pub account_label: Option<String>,
    pub detail: Option<String>,
    pub error_code: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignConnectionTestResponse {
    pub connection: EsignConnectionView,
    pub result: EsignConnectionTestResultView,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignWebhookTokenResponse {
    #[schema(value_type = uuid::Uuid)]
    pub connection_id: Uuid,
    /// Public webhook path relative to the API origin. Shown once with the
    /// token; the database stores only its SHA-256 hash.
    pub webhook_path: String,
    /// The token, returned once at rotation time.
    pub token: String,
    #[schema(value_type = String, format = "date-time")]
    pub rotated_at: DateTime<Utc>,
}

/// The multipart form body Dropbox Sign posts to the public webhook: a single
/// form field named `json` carrying the event JSON.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EsignWebhookForm {
    /// JSON event payload carried in the multipart `json` field.
    pub json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct EsignSecretFieldInput {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EsignCreateConnectionRequest {
    pub provider_key: String,
    pub label: String,
    pub base_url: Option<String>,
    pub settings: Option<Value>,
    /// Field name -> value. Write-only.
    pub secrets: Option<Vec<EsignSecretFieldInput>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EsignUpdateConnectionRequest {
    pub label: Option<String>,
    pub base_url: Option<String>,
    pub settings: Option<Value>,
    /// Replace the whole credential map. `Some(vec![])` clears it.
    pub secrets: Option<Vec<EsignSecretFieldInput>>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignTempUploadView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub filename: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub scan_status: String,
    #[schema(value_type = String, format = "date-time")]
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignRecipientInput {
    pub name: String,
    pub email: String,
    /// `signer` | `cc`.
    pub role: String,
    #[serde(default)]
    pub routing_order: i32,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EsignSourceInput {
    /// `document_attachment` | `temp_upload`.
    pub kind: String,
    pub document_id: Option<Uuid>,
    pub attachment_id: Option<Uuid>,
    pub temp_upload_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EsignCreateRequest {
    #[schema(value_type = uuid::Uuid)]
    pub connection_id: Uuid,
    pub source: EsignSourceInput,
    pub subject: String,
    #[serde(default)]
    pub message: String,
    pub recipients: Vec<EsignRecipientInput>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub client_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub quote_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub contract_id: Option<Uuid>,
    pub idempotency_key: Option<String>,
    /// Default true: enqueue the worker send immediately after creation.
    #[serde(default = "default_true")]
    pub send_now: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignRecipientView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub role: String,
    pub routing_order: i32,
    pub status: String,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub sent_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub viewed_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub signed_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub declined_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignFileView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub kind: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignEventView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub event_type: String,
    pub source: String,
    pub status: Option<String>,
    pub conflict: bool,
    pub detail: Value,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub actor_user_id: Option<Uuid>,
    #[schema(value_type = String, format = "date-time")]
    pub occurred_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignRequestSummary {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub connection_id: Uuid,
    pub provider_key: String,
    pub status: String,
    pub subject: String,
    pub snapshot_filename: String,
    pub snapshot_sha256: String,
    pub snapshot_size_bytes: i64,
    pub source_kind: String,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub source_document_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub source_document_attachment_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub client_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub quote_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub contract_id: Option<Uuid>,
    pub provider_envelope_id: Option<String>,
    pub signed_copy_available: bool,
    pub certificate_available: bool,
    pub error_code: Option<String>,
    pub error_detail: Option<String>,
    pub void_reason: Option<String>,
    pub resend_count: i32,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub sent_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub viewed_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub signed_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub declined_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub voided_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub expired_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub error_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<String>, format = "date-time")]
    pub submission_uncertain_at: Option<DateTime<Utc>>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub created_by: Option<Uuid>,
    #[schema(value_type = String, format = "date-time")]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String, format = "date-time")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignRequestDetail {
    #[serde(flatten)]
    pub request: EsignRequestSummary,
    pub message: String,
    pub recipients: Vec<EsignRecipientView>,
    pub files: Vec<EsignFileView>,
    pub events: Vec<EsignEventView>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignRequestList {
    pub requests: Vec<EsignRequestSummary>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EsignListRequestsQuery {
    pub document_id: Option<Uuid>,
    pub quote_id: Option<Uuid>,
    pub contract_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EsignVoidRequest {
    pub reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct EsignExportSettingView {
    /// Stored setting key (`esign.export_signed_copies`).
    pub key: String,
    /// Whether org exports include signed-copy metadata and sha256 refs.
    pub enabled: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct EsignExportSettingUpdate {
    pub enabled: bool,
}

// --- helpers -------------------------------------------------------------------

fn acting_identity(authed: &crate::auth::AuthedUser) -> (Actor, Option<Uuid>) {
    let user_id = authed.principal.user.id;
    if authed.via_api_key {
        (Actor::Agent(format!("service-account:{user_id}")), None)
    } else {
        (Actor::Human(user_id), Some(user_id))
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
        occurred_at: Utc::now(),
    }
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
    if trimmed.len() > MAX_BASE_URL || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ApiError::Validation(
            "base_url must be an https URL of at most 2048 characters".into(),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        ApiError::Validation("base_url must be a valid https URL with a host".into())
    })?;
    let valid = parsed.scheme() == "https"
        && parsed.host_str().is_some_and(|host| !host.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none();
    if !valid {
        return Err(ApiError::Validation(
            "base_url must be an https URL with a host and no credentials, query or fragment"
                .into(),
        ));
    }
    Ok(Some(trimmed.trim_end_matches('/').to_string()))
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

fn secrets_map(input: Option<Vec<EsignSecretFieldInput>>) -> ApiResult<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for field in input.unwrap_or_default() {
        let name = field.name.trim();
        if name.is_empty()
            || name.len() > 64
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(ApiError::Validation(
                "credential field name must be 1-64 ASCII letters, digits, `_` or `-`".into(),
            ));
        }
        if field.value.len() > MAX_SECRET_VALUE_LEN {
            return Err(ApiError::Validation(format!(
                "credential field {name:?} is too long (max {MAX_SECRET_VALUE_LEN} characters)"
            )));
        }
        if field.value.trim().is_empty() || field.value.chars().any(char::is_control) {
            return Err(ApiError::Validation(format!(
                "credential field {name:?} must be a non-empty printable value"
            )));
        }
        if map.insert(name.to_string(), field.value).is_some() {
            return Err(ApiError::Validation(format!(
                "credential field {name:?} is supplied twice"
            )));
        }
    }
    Ok(map)
}

fn validate_secrets_against_descriptor(
    descriptor: &esign_bridge::EsignProviderDescriptor,
    map: &BTreeMap<String, String>,
) -> ApiResult<()> {
    for name in map.keys() {
        if !descriptor.secret_fields.iter().any(|f| &f.name == name) {
            return Err(ApiError::Validation(format!(
                "credential field {name:?} is not accepted by {}",
                descriptor.display_name
            )));
        }
    }
    for field in &descriptor.secret_fields {
        if field.required && !map.contains_key(&field.name) {
            return Err(ApiError::Validation(format!(
                "credential field {:?} ({}) is required for {}",
                field.name, field.label, descriptor.display_name
            )));
        }
    }
    Ok(())
}

fn seal_connection_secrets(
    state: &AppState,
    org_id: Uuid,
    connection_id: Uuid,
    provider_key: &str,
    map: &BTreeMap<String, String>,
) -> ApiResult<Option<Vec<u8>>> {
    if map.is_empty() {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(map).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("sealing e-sign credentials failed: {e}"))
    })?;
    let aad = connection_aad(org_id, connection_id, provider_key);
    crate::crypto::seal_with_aad(&state.config.secret_key, &bytes, &aad)
        .map(Some)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("sealing e-sign credentials failed: {e}")))
}

fn open_connection_secrets(
    state: &AppState,
    connection: &EsignConnectionRow,
) -> Result<BTreeMap<String, String>, ()> {
    let Some(sealed) = connection.sealed_secrets.as_deref() else {
        return Ok(BTreeMap::new());
    };
    let aad = connection_aad(connection.org_id, connection.id, &connection.provider_key);
    let plain =
        crate::crypto::open_with_aad(&state.config.secret_key, sealed, &aad).map_err(|_| ())?;
    serde_json::from_slice::<BTreeMap<String, String>>(&plain).map_err(|_| ())
}

fn provider_view(descriptor: esign_bridge::EsignProviderDescriptor) -> EsignProviderView {
    EsignProviderView {
        key: descriptor.key,
        display_name: descriptor.display_name,
        description: descriptor.description,
        setup_guidance: descriptor.setup_guidance,
        provider_boundary: descriptor.provider_boundary,
        secret_fields: descriptor
            .secret_fields
            .into_iter()
            .map(|field| EsignSecretFieldView {
                name: field.name,
                label: field.label,
                required: field.required,
                profile: field.profile,
                injection: field.injection.map(|i| i.as_str().to_string()),
                header_name: field.header_name,
            })
            .collect(),
        supports_connection_test: descriptor.supports_connection_test,
        supports_webhook: descriptor.supports_webhook,
        webhook_secret_field: descriptor.webhook_secret_field,
        bundled: descriptor.bundled,
    }
}

fn connection_view(
    state: &AppState,
    connection: &EsignConnectionRow,
    provider_name: &str,
) -> EsignConnectionView {
    let (secrets_set, secrets_unreadable) = match open_connection_secrets(state, connection) {
        Ok(map) => (map.keys().cloned().collect::<Vec<_>>(), false),
        Err(()) => (Vec::new(), connection.sealed_secrets.is_some()),
    };
    let secrets_configured = connection.sealed_secrets.is_some();
    let retest_required = connection.status != "connected"
        || connection.tested_config_version != Some(connection.config_version);
    EsignConnectionView {
        id: connection.id,
        provider_key: connection.provider_key.clone(),
        provider_name: provider_name.to_string(),
        provider_entry_key: connection.provider_entry_key.clone(),
        label: connection.display_label.clone(),
        base_url: connection.base_url.clone(),
        settings: connection.settings.clone(),
        secrets_set,
        secrets_configured,
        secrets_unreadable,
        status: connection.status.clone(),
        status_detail: connection.status_detail.clone(),
        config_version: connection.config_version,
        tested_config_version: connection.tested_config_version,
        retest_required,
        enabled: connection.enabled,
        webhook_token_configured: connection.webhook_token_hash.is_some(),
        webhook_token_rotated_at: connection.webhook_token_rotated_at,
        last_tested_at: connection.last_tested_at,
        created_by: connection.created_by,
        created_at: connection.created_at,
        updated_at: connection.updated_at,
    }
}

fn recipient_view(row: EsignRecipientRow) -> EsignRecipientView {
    EsignRecipientView {
        id: row.id,
        name: row.name,
        email: row.email,
        role: row.role,
        routing_order: row.routing_order,
        status: row.status,
        sent_at: row.sent_at,
        viewed_at: row.viewed_at,
        signed_at: row.signed_at,
        declined_at: row.declined_at,
    }
}

fn file_view(row: EsignFileRow) -> EsignFileView {
    EsignFileView {
        id: row.id,
        kind: row.kind,
        filename: row.filename,
        content_type: row.content_type,
        size_bytes: row.size_bytes,
        sha256: row.sha256,
        created_at: row.created_at,
    }
}

fn event_view(row: EsignEventRow) -> EsignEventView {
    EsignEventView {
        id: row.id,
        event_type: row.event_type,
        source: row.source,
        status: row.status,
        conflict: row.conflict,
        detail: row.detail,
        actor_user_id: row.actor_user_id,
        occurred_at: row.occurred_at,
    }
}

fn kind_available(files: &[EsignFileRow], kind: &str) -> bool {
    files.iter().any(|file| file.kind == kind)
}

fn request_summary(row: &EsignRequestRow, files: &[EsignFileRow]) -> EsignRequestSummary {
    EsignRequestSummary {
        id: row.id,
        connection_id: row.connection_id,
        provider_key: row.provider_key.clone(),
        status: row.status.clone(),
        subject: row.subject.clone(),
        snapshot_filename: row.snapshot_filename.clone(),
        snapshot_sha256: row.snapshot_sha256.clone(),
        snapshot_size_bytes: row.snapshot_size_bytes,
        source_kind: row.source_kind.clone(),
        source_document_id: row.source_document_id,
        source_document_attachment_id: row.source_document_attachment_id,
        client_id: row.client_id,
        quote_id: row.quote_id,
        contract_id: row.contract_id,
        provider_envelope_id: row.provider_envelope_id.clone(),
        signed_copy_available: kind_available(files, "signed_pdf"),
        certificate_available: kind_available(files, "certificate"),
        error_code: row.error_code.clone(),
        error_detail: row.error_detail.clone(),
        void_reason: row.void_reason.clone(),
        resend_count: row.resend_count,
        sent_at: row.sent_at,
        viewed_at: row.viewed_at,
        signed_at: row.signed_at,
        declined_at: row.declined_at,
        voided_at: row.voided_at,
        expired_at: row.expired_at,
        error_at: row.error_at,
        submission_uncertain_at: row.submission_uncertain_at,
        created_by: row.created_by,
        created_at: row.created_at,
        updated_at: row.updated_at,
    }
}

async fn request_detail(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    row: &EsignRequestRow,
) -> ApiResult<EsignRequestDetail> {
    let recipients = esign::list_recipients(&mut *conn, org_id, row.id).await?;
    let files = esign::list_files(&mut *conn, org_id, row.id).await?;
    let events = esign::list_events(conn, org_id, row.id).await?;
    Ok(EsignRequestDetail {
        request: request_summary(row, &files),
        message: row.message.clone(),
        recipients: recipients.into_iter().map(recipient_view).collect(),
        files: files.into_iter().map(file_view).collect(),
        events: events.into_iter().map(event_view).collect(),
    })
}

fn validate_request_inputs(
    recipients: &[EsignRecipientInput],
    subject: &str,
    message: &str,
) -> ApiResult<Vec<RecipientInput>> {
    let mut converted = Vec::with_capacity(recipients.len());
    for recipient in recipients {
        let role = RecipientRole::parse(recipient.role.trim()).ok_or_else(|| {
            ApiError::Validation(format!(
                "recipient role {:?} must be signer or cc",
                recipient.role
            ))
        })?;
        converted.push(RecipientInput {
            name: recipient.name.clone(),
            email: recipient.email.clone(),
            role,
            routing_order: recipient.routing_order,
        });
    }
    core_esign::validate_recipients(&converted).map_err(|e| ApiError::Validation(e.0))?;
    core_esign::validate_subject(subject).map_err(|e| ApiError::Validation(e.0))?;
    core_esign::validate_message(message).map_err(|e| ApiError::Validation(e.0))?;
    for recipient in &mut converted {
        recipient.email = recipient.email.trim().to_string();
        recipient.name = recipient.name.trim().to_string();
    }
    Ok(converted)
}

async fn read_store_bytes(state: &AppState, key: &str) -> ApiResult<Vec<u8>> {
    read_snapshot_for_send(state, key)
        .await
        .map_err(|failure| match failure {
            SnapshotLoadFailure::Definitive(detail) | SnapshotLoadFailure::Transient(detail) => {
                ApiError::Internal(anyhow::anyhow!(detail))
            }
        })
}

enum SnapshotLoadFailure {
    /// The snapshot is missing, its key is invalid, or it exceeds the limit:
    /// no retry can make it valid.
    Definitive(String),
    /// The object store could not serve the bytes right now; retrying the
    /// send job may succeed without touching the provider.
    Transient(String),
}

async fn read_snapshot_for_send(
    state: &AppState,
    key: &str,
) -> Result<Vec<u8>, SnapshotLoadFailure> {
    let stored = state.store.get(key).await.map_err(|error| match error {
        core_store::StoreError::NotFound(_) | core_store::StoreError::InvalidKey(_) => {
            SnapshotLoadFailure::Definitive(error.to_string())
        }
        other => SnapshotLoadFailure::Transient(other.to_string()),
    })?;
    let mut bytes = Vec::new();
    let mut stream = stored.stream;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| SnapshotLoadFailure::Transient(error.to_string()))?;
        bytes.extend_from_slice(&chunk);
        if bytes.len() > core_esign::MAX_SNAPSHOT_BYTES {
            return Err(SnapshotLoadFailure::Definitive(format!(
                "snapshot exceeds the {} byte limit",
                core_esign::MAX_SNAPSHOT_BYTES
            )));
        }
    }
    Ok(bytes)
}

/// Provider-facing idempotency key: deterministic per organization, request
/// and stored request key, so two organizations using one provider account do
/// not collide and retries of one request present the same key.
fn provider_idempotency_key(org_id: Uuid, request_id: Uuid, stored_key: &str) -> String {
    sha256_hex(format!("marula-esign:{org_id}:{request_id}:{stored_key}").as_bytes())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

async fn timeline_event(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    request_id: Uuid,
    event_type: &str,
    source: &str,
    status: Option<&str>,
    conflict: bool,
    detail: Value,
    actor_user_id: Option<Uuid>,
) -> ApiResult<()> {
    esign::insert_event(
        &mut ctx.tx,
        esign::NewEsignEvent {
            org_id,
            request_id,
            event_type,
            source,
            provider_event_id: detail.get("provider_event_id").and_then(Value::as_str),
            status,
            conflict,
            detail: &detail,
            actor_user_id,
        },
    )
    .await?;
    Ok(())
}

fn request_changed_event(row: &EsignRequestRow, status: &str) -> Value {
    serde_json::to_value(events::EsignRequestChanged {
        request_id: row.id,
        connection_id: row.connection_id,
        provider_key: row.provider_key.clone(),
        status: status.to_string(),
        source_kind: row.source_kind.clone(),
        document_id: row.source_document_id,
        quote_id: row.quote_id,
        contract_id: row.contract_id,
        client_id: row.client_id,
    })
    .unwrap_or(Value::Null)
}

// --- provider catalogue & connection administration ----------------------------

#[utoipa::path(operation_id = "esign_providers_list", get, path = "/api/v1/esign/providers", tag = "esign", security(("bearer" = [])),
    responses((status = 200, body = EsignProviderCatalogResponse)))]
pub async fn list_providers(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<EsignProviderCatalogResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let descriptors = esign_bridge::provider_catalog(&state, &mut tx, org_id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(EsignProviderCatalogResponse {
        providers: descriptors.into_iter().map(provider_view).collect(),
    }))
}

#[utoipa::path(operation_id = "esign_connections_list", get, path = "/api/v1/esign/connections", tag = "esign", security(("bearer" = [])),
    responses((status = 200, body = [EsignConnectionView])))]
pub async fn list_connections(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Vec<EsignConnectionView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let rows = esign::list_connections(&mut tx, org_id).await?;
    let descriptors = esign_bridge::provider_catalog(&state, &mut tx, org_id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let name = descriptors
            .iter()
            .find(|d| d.key == row.provider_key)
            .map(|d| d.display_name.clone())
            .unwrap_or_else(|| row.provider_key.clone());
        out.push(connection_view(&state, row, &name));
    }
    Ok(Json(out))
}

#[utoipa::path(operation_id = "esign_connections_create", post, path = "/api/v1/esign/connections", tag = "esign", security(("bearer" = [])),
    request_body = EsignCreateConnectionRequest,
    responses((status = 200, body = EsignConnectionView), (status = 403), (status = 409), (status = 422)))]
pub async fn create_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<EsignCreateConnectionRequest>,
) -> ApiResult<Json<EsignConnectionView>> {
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
    let secrets = secrets_map(req.secrets)?;
    let connection_id = Uuid::now_v7();
    let id_str = connection_id.to_string();
    let state_ref = &state;
    let view = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let descriptor =
            match esign_bridge::find_descriptor(state_ref, &mut ctx.tx, org_id, &provider_key)
                .await?
            {
                Some(descriptor) => descriptor,
                None => {
                    let available: Vec<String> =
                        esign_bridge::provider_catalog(state_ref, &mut ctx.tx, org_id)
                            .await?
                            .into_iter()
                            .map(|d| d.key)
                            .collect();
                    return Err(ApiError::Validation(format!(
                    "unknown or unavailable e-signature provider {provider_key:?}; available: {}",
                    available.join(", ")
                )));
                }
            };
        validate_secrets_against_descriptor(&descriptor, &secrets)?;
        if descriptor.bundled {
            esign_bridge::ensure_bundled_dropbox_install(
                state_ref, &mut ctx, org_id, &actor, staff_id,
            )
            .await?;
        }
        let sealed =
            seal_connection_secrets(state_ref, org_id, connection_id, &descriptor.key, &secrets)?;
        let row = esign::create_connection(
            &mut ctx.tx,
            esign::NewEsignConnection {
                id: connection_id,
                org_id,
                provider_key: &descriptor.key,
                provider_entry_key: &descriptor.plugin_entry_key,
                display_label: &label,
                base_url: base_url.as_deref(),
                settings: &settings,
                sealed_secrets: sealed.as_deref(),
                created_by: staff_id,
            },
        )
        .await?;
        let view = connection_view(state_ref, &row, &descriptor.display_name);
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.connection_created",
                ENTITY_CONNECTION,
                &id_str,
                json!({
                    "connection_id": connection_id,
                    "provider_key": descriptor.key,
                    "secrets_configured": !secrets.is_empty(),
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_CONNECTION_CREATED,
            ENTITY_CONNECTION,
            Some(id_str.as_str()),
            &serde_json::to_value(events::EsignConnectionChanged {
                connection_id,
                provider_key: descriptor.key.clone(),
                secrets_configured: !secrets.is_empty(),
                enabled: false,
            })
            .unwrap_or(Value::Null),
        )
        .await?;
        Ok((ctx, view))
    })
    .await?;
    Ok(Json(view))
}

#[utoipa::path(operation_id = "esign_connections_update", patch, path = "/api/v1/esign/connections/{id}", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = EsignUpdateConnectionRequest,
    responses((status = 200, body = EsignConnectionView), (status = 404), (status = 422)))]
pub async fn update_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<EsignUpdateConnectionRequest>,
) -> ApiResult<Json<EsignConnectionView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _staff_id) = acting_identity(&authed);
    let state_ref = &state;
    let view = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        // Lock the row before merging omitted fields: concurrent patches of
        // different fields must not overwrite each other with stale values.
        let existing = esign::get_connection_for_update(&mut ctx.tx, org_id, id).await?;
        let descriptor = esign_bridge::descriptor_for_connection(&mut ctx.tx, org_id, &existing)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(
                    "the e-signature provider plugin pinned to this connection is unavailable"
                        .into(),
                )
            })?;
        let label = match req.label.as_deref() {
            Some(label) => validate_label(label)?,
            None => existing.display_label.clone(),
        };
        let base_url = match req.base_url.as_deref() {
            Some(raw) => validate_base_url(Some(raw))?,
            None => existing.base_url.clone(),
        };
        let settings = match req.settings {
            Some(settings) => {
                validate_settings(&settings)?;
                settings
            }
            None => existing.settings.clone(),
        };
        let sealed_update: Option<Option<Vec<u8>>> = match req.secrets {
            Some(input) => {
                let map = secrets_map(Some(input))?;
                // An explicit empty replacement clears stored credentials; a
                // non-empty replacement must still satisfy the descriptor.
                if !map.is_empty() {
                    validate_secrets_against_descriptor(&descriptor, &map)?;
                }
                let sealed =
                    seal_connection_secrets(state_ref, org_id, id, &existing.provider_key, &map)?;
                Some(sealed)
            }
            None => None,
        };
        let row = esign::update_connection_config(
            &mut ctx.tx,
            org_id,
            id,
            &label,
            base_url.as_deref(),
            Some(&settings),
            sealed_update.as_ref().map(|sealed| sealed.as_deref()),
        )
        .await?;
        let view = connection_view(state_ref, &row, &descriptor.display_name);
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.connection_updated",
                ENTITY_CONNECTION,
                &id.to_string(),
                json!({
                    "connection_id": id,
                    "provider_key": existing.provider_key,
                    "secrets_replaced": sealed_update.is_some(),
                    "retest_required": view.retest_required,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_CONNECTION_UPDATED,
            ENTITY_CONNECTION,
            Some(id.to_string().as_str()),
            &serde_json::to_value(events::EsignConnectionChanged {
                connection_id: id,
                provider_key: existing.provider_key.clone(),
                secrets_configured: row.sealed_secrets.is_some(),
                enabled: row.enabled,
            })
            .unwrap_or(Value::Null),
        )
        .await?;
        Ok((ctx, view))
    })
    .await?;
    Ok(Json(view))
}

#[utoipa::path(operation_id = "esign_connections_delete", delete, path = "/api/v1/esign/connections/{id}", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "deleted"), (status = 404), (status = 409)))]
pub async fn delete_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _) = acting_identity(&authed);
    org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let existing = esign::get_connection(&mut ctx.tx, org_id, id).await?;
        if esign::connection_has_requests(&mut ctx.tx, org_id, id).await? {
            return Err(ApiError::Conflict(
                "this connection has signature request history and cannot be deleted; disable it instead"
                    .into(),
            ));
        }
        esign::delete_connection(&mut ctx.tx, org_id, id).await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.connection_deleted",
                ENTITY_CONNECTION,
                &id.to_string(),
                json!({ "connection_id": id, "provider_key": existing.provider_key }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_CONNECTION_DELETED,
            ENTITY_CONNECTION,
            Some(id.to_string().as_str()),
            &serde_json::to_value(events::EsignConnectionChanged {
                connection_id: id,
                provider_key: existing.provider_key.clone(),
                secrets_configured: false,
                enabled: false,
            })
            .unwrap_or(Value::Null),
        )
        .await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(Json(json!({ "deleted": true })))
}

#[utoipa::path(operation_id = "esign_connections_test", post, path = "/api/v1/esign/connections/{id}/test", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = EsignConnectionTestResponse), (status = 404)))]
pub async fn test_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<EsignConnectionTestResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _) = acting_identity(&authed);
    let loaded = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let connection = esign::get_connection(&mut ctx.tx, org_id, id).await?;
        let descriptor = esign_bridge::descriptor_for_connection(&mut ctx.tx, org_id, &connection)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(
                    "the e-signature provider plugin pinned to this connection is unavailable"
                        .into(),
                )
            })?;
        Ok((ctx, (connection, descriptor)))
    })
    .await?;
    let (connection, descriptor) = loaded;
    if connection.sealed_secrets.is_none() {
        return Err(ApiError::Validation(
            "store the provider credentials before testing the connection".into(),
        ));
    }
    let tested_config_version = connection.config_version;
    let provider = PluginEsignProvider::new(
        state.clone(),
        org_id,
        connection.clone(),
        descriptor.clone(),
    );
    let outcome: Result<ConnectionTestResult, ProviderError> = provider.test_connection().await;
    let state_for_tx = state.clone();
    let (result_view, connection_view_value) =
        org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
            let current = esign::get_connection(&mut ctx.tx, org_id, id).await?;
            let (ok, account_label, detail, error_code, status_detail) = match &outcome {
                Ok(result) => (
                    result.ok,
                    result.account_label.clone(),
                    result.detail.clone(),
                    None,
                    result.detail.clone(),
                ),
                Err(error) => (
                    false,
                    None,
                    Some(format!("{}: {}", error.code(), error_detail(error))),
                    Some(error.code().to_string()),
                    Some(format!("{}: {}", error.code(), error_detail(error))),
                ),
            };
            // Stamp the version this test actually exercised; a concurrent config
            // change leaves tested_config_version behind config_version.
            let row = esign::record_connection_test(
                &mut ctx.tx,
                org_id,
                id,
                tested_config_version,
                ok,
                status_detail.as_deref(),
            )
            .await
            .map_err(|error| match error {
                core_db::DbError::NotFound => ApiError::Conflict(
                    "the connection configuration changed during the test; run it again".into(),
                ),
                other => other.into(),
            })?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &audit_event(
                    org_id,
                    actor,
                    "esign.connection_tested",
                    ENTITY_CONNECTION,
                    &id.to_string(),
                    json!({
                        "connection_id": id,
                        "provider_key": current.provider_key,
                        "ok": ok,
                        "config_version": tested_config_version,
                        "error_code": error_code,
                    }),
                ),
            )
            .await?;
            ctx.emit(
                types::ESIGN_CONNECTION_TESTED,
                ENTITY_CONNECTION,
                Some(id.to_string().as_str()),
                &serde_json::to_value(events::EsignConnectionTested {
                    connection_id: id,
                    provider_key: current.provider_key.clone(),
                    ok,
                    config_version: tested_config_version,
                })
                .unwrap_or(Value::Null),
            )
            .await?;
            let result = EsignConnectionTestResultView {
                ok,
                account_label,
                detail,
                error_code,
            };
            let view = connection_view(&state_for_tx, &row, &descriptor.display_name);
            Ok((ctx, (result, view)))
        })
        .await?;
    Ok(Json(EsignConnectionTestResponse {
        connection: connection_view_value,
        result: result_view,
    }))
}

fn error_detail(error: &ProviderError) -> String {
    match error {
        ProviderError::Configuration { detail }
        | ProviderError::Authentication { detail }
        | ProviderError::DocumentRejected { detail }
        | ProviderError::RecipientRejected { detail }
        | ProviderError::Unavailable { detail }
        | ProviderError::Timeout { detail, .. }
        | ProviderError::Network { detail, .. }
        | ProviderError::InvalidResponse { detail }
        | ProviderError::WebhookMalformed { detail }
        | ProviderError::SecretsUnreadable { detail } => detail.clone(),
        ProviderError::RateLimited { .. } => "rate limited by the provider".into(),
        ProviderError::WebhookSignatureInvalid => "webhook signature is invalid".into(),
        ProviderError::Unsupported { operation } => {
            format!("provider does not support {operation}")
        }
    }
}

#[utoipa::path(operation_id = "esign_connections_enable", post, path = "/api/v1/esign/connections/{id}/enable", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = EsignConnectionView), (status = 404), (status = 409)))]
pub async fn enable_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<EsignConnectionView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _) = acting_identity(&authed);
    let state_ref = &state;
    let view = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let existing = esign::get_connection(&mut ctx.tx, org_id, id).await?;
        if existing.status != "connected"
            || existing.tested_config_version != Some(existing.config_version)
        {
            return Err(ApiError::Conflict(
                "test the connection successfully before enabling it; configuration changes require a fresh test"
                    .into(),
            ));
        }
        if existing.sealed_secrets.is_none() || open_connection_secrets(state_ref, &existing).is_err() {
            return Err(ApiError::Conflict(
                "stored credentials cannot be opened; re-enter them and test again".into(),
            ));
        }
        let descriptor = esign_bridge::descriptor_for_connection(&mut ctx.tx, org_id, &existing)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(
                    "the e-signature provider plugin pinned to this connection is unavailable"
                        .into(),
                )
            })?;
        let row = esign::set_connection_enabled(&mut ctx.tx, org_id, id, true).await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.connection_enabled",
                ENTITY_CONNECTION,
                &id.to_string(),
                json!({ "connection_id": id, "provider_key": exists_key(&existing) }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_CONNECTION_UPDATED,
            ENTITY_CONNECTION,
            Some(id.to_string().as_str()),
            &serde_json::to_value(events::EsignConnectionChanged {
                connection_id: id,
                provider_key: existing.provider_key.clone(),
                secrets_configured: true,
                enabled: true,
            })
            .unwrap_or(Value::Null),
        )
        .await?;
        let view = connection_view(state_ref, &row, &descriptor.display_name);
        Ok((ctx, view))
    })
    .await?;
    Ok(Json(view))
}

fn exists_key(row: &EsignConnectionRow) -> &str {
    &row.provider_key
}

#[utoipa::path(operation_id = "esign_connections_disable", post, path = "/api/v1/esign/connections/{id}/disable", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = EsignConnectionView), (status = 404)))]
pub async fn disable_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<EsignConnectionView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _) = acting_identity(&authed);
    let state_ref = &state;
    let view = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let existing = esign::get_connection(&mut ctx.tx, org_id, id).await?;
        let descriptor = esign_bridge::descriptor_for_connection(&mut ctx.tx, org_id, &existing)
            .await?
            .map(|d| d.display_name)
            .unwrap_or_else(|| existing.provider_key.clone());
        let row = esign::set_connection_enabled(&mut ctx.tx, org_id, id, false).await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.connection_disabled",
                ENTITY_CONNECTION,
                &id.to_string(),
                json!({ "connection_id": id, "provider_key": existing.provider_key }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_CONNECTION_UPDATED,
            ENTITY_CONNECTION,
            Some(id.to_string().as_str()),
            &serde_json::to_value(events::EsignConnectionChanged {
                connection_id: id,
                provider_key: existing.provider_key.clone(),
                secrets_configured: row.sealed_secrets.is_some(),
                enabled: false,
            })
            .unwrap_or(Value::Null),
        )
        .await?;
        Ok((ctx, connection_view(state_ref, &row, &descriptor)))
    })
    .await?;
    Ok(Json(view))
}

#[utoipa::path(operation_id = "esign_connections_rotate_webhook_token", post, path = "/api/v1/esign/connections/{id}/rotate-webhook-token", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = EsignWebhookTokenResponse), (status = 404), (status = 409)))]
pub async fn rotate_webhook_token(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<EsignWebhookTokenResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, _) = acting_identity(&authed);
    let mut bytes = [0u8; 32];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("webhook token entropy: {e}")))?;
    let token = hex::encode(bytes);
    let token_hash = sha256_hex(token.as_bytes());
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let existing = esign::get_connection(&mut ctx.tx, org_id, id).await?;
        let descriptor = esign_bridge::descriptor_for_connection(&mut ctx.tx, org_id, &existing)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(
                    "the e-signature provider plugin pinned to this connection is unavailable"
                        .into(),
                )
            })?;
        if descriptor.webhook_secret().is_none() {
            return Err(ApiError::Conflict(
                "this provider does not declare a webhook signing secret".into(),
            ));
        }
        let row = esign::set_webhook_token_hash(&mut ctx.tx, org_id, id, &token_hash).await?;
        let rotated_at = row.webhook_token_rotated_at.unwrap_or_else(Utc::now);
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.webhook_token_rotated",
                ENTITY_CONNECTION,
                &id.to_string(),
                json!({ "connection_id": id, "provider_key": existing.provider_key }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_WEBHOOK_TOKEN_ROTATED,
            ENTITY_CONNECTION,
            Some(id.to_string().as_str()),
            &json!({
                "connection_id": id,
                "provider_key": existing.provider_key,
            }),
        )
        .await?;
        Ok((
            ctx,
            EsignWebhookTokenResponse {
                connection_id: id,
                webhook_path: format!("/api/v1/webhooks/esign/{token}"),
                token: token.clone(),
                rotated_at,
            },
        ))
    })
    .await?;
    Ok(Json(response))
}

// --- export bundle policy -----------------------------------------------------

/// GET /api/v1/esign/export-settings — whether the org export bundle includes
/// signature-request metadata and sha256 file references (default off).
#[utoipa::path(operation_id = "esign_export_setting_get", get,
    path = "/api/v1/esign/export-settings", tag = "esign",
    security(("bearer" = [])),
    responses((status = 200, body = EsignExportSettingView)))]
pub async fn get_export_setting(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<EsignExportSettingView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let enabled = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let enabled = esign::signed_copy_export_enabled(&mut *ctx.tx, org_id).await?;
        Ok((ctx, enabled))
    })
    .await?;
    Ok(Json(EsignExportSettingView {
        key: esign::EXPORT_SIGNED_COPIES_SETTING.to_string(),
        enabled,
    }))
}

/// PUT /api/v1/esign/export-settings — owner/admin (esign:manage) opts the
/// org in or out of signed-copy metadata in export bundles. Audited; the
/// bundle only ever carries metadata and sha256 references, never secrets
/// or PDF bytes.
#[utoipa::path(operation_id = "esign_export_setting_update", put,
    path = "/api/v1/esign/export-settings", tag = "esign",
    security(("bearer" = [])),
    request_body = EsignExportSettingUpdate,
    responses((status = 200, body = EsignExportSettingView)))]
pub async fn update_export_setting(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<EsignExportSettingUpdate>,
) -> ApiResult<Json<EsignExportSettingView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        // Serialize concurrent updates to the same org's policy so the audit
        // record carries the true previous value.
        sqlx::query_scalar!(r#"SELECT id FROM orgs WHERE id = $1 FOR UPDATE"#, org_id,)
            .fetch_one(&mut *ctx.tx)
            .await?;
        let before = esign::signed_copy_export_enabled(&mut *ctx.tx, org_id).await?;
        core_db::settings::upsert_org_setting_by(
            &mut ctx.tx,
            org_id,
            esign::EXPORT_SIGNED_COPIES_SETTING,
            &json!(req.enabled),
            staff_id,
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.export_setting_changed",
                ENTITY_CONNECTION,
                &org_id.to_string(),
                json!({
                    "key": esign::EXPORT_SIGNED_COPIES_SETTING,
                    "before": before,
                    "after": req.enabled,
                }),
            ),
        )
        .await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(Json(EsignExportSettingView {
        key: esign::EXPORT_SIGNED_COPIES_SETTING.to_string(),
        enabled: req.enabled,
    }))
}

// --- scanned temp PDF upload ---------------------------------------------------

#[utoipa::path(operation_id = "esign_temp_upload", post, path = "/api/v1/esign/uploads", tag = "esign", security(("bearer" = [])),
    summary = "Upload a scanned PDF (raw application/pdf body with x-filename header)",
    params(("x-filename" = String, Header, description = "Filename for the uploaded PDF")),
    request_body(content = Vec<u8>, content_type = "application/pdf"),
    responses((status = 200, body = EsignTempUploadView), (status = 422)))]
pub async fn upload_temp_pdf(
    State(state): State<AppState>,
    extensions: Extensions,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult<Json<EsignTempUploadView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    let max_bytes = state
        .config
        .max_upload_bytes
        .min(core_esign::MAX_SNAPSHOT_BYTES as i64);
    if body.len() as i64 > max_bytes {
        return Err(ApiError::Validation(format!(
            "PDF upload exceeds size cap ({} > {max_bytes} bytes)",
            body.len()
        )));
    }
    let raw_filename = headers
        .get("x-filename")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if raw_filename.trim().is_empty() {
        return Err(ApiError::Validation("x-filename header is required".into()));
    }
    let declared = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let head_len = body.len().min(core_domain::attachments::MAGIC_HEAD_LEN);
    let (filename, content_type) = core_domain::attachments::validate_upload(
        raw_filename,
        declared,
        &body[..head_len],
        body.len() as i64,
        max_bytes,
    )?;
    core_esign::validate_snapshot_filename(&filename).map_err(|e| ApiError::Validation(e.0))?;
    core_esign::validate_snapshot_content_type(&content_type)
        .map_err(|e| ApiError::Validation(e.0))?;
    core_esign::validate_snapshot_bytes(&body).map_err(|e| ApiError::Validation(e.0))?;
    let sha = sha256_hex(&body);
    let verdict = crate::scan_gate::gate(&state, &body).await?;
    let status = verdict.status;
    let scanner_name = verdict.scanner;
    let detail = verdict.detail.clone();
    let storage_key = core_store::attachment_key(org_id, &sha);
    let store = std::sync::Arc::clone(&state.store);
    let upload_id = Uuid::now_v7();
    let expires_at = Utc::now() + chrono::Duration::minutes(TEMP_UPLOAD_TTL_MINUTES);
    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if status == core_domain::entities::ScanStatus::Infected {
            let held = crate::scan_gate::quarantine(
                &mut ctx,
                store.as_ref(),
                crate::scan_gate::Rejection {
                    org_id,
                    sha256: &sha,
                    filename: &filename,
                    content_type: &content_type,
                    size_bytes: body.len() as i64,
                    bytes: body.clone(),
                    ticket_id: None,
                    uploaded_by_user_id: staff_id,
                    verdict: &verdict,
                },
            )
            .await?;
            return Ok((ctx, Err(held.refusal())));
        }
        store
            .put(&storage_key, &content_type, body.clone())
            .await
            .map_err(crate::routes::attachments::store_error)?;
        if let core_db::attachment_scans::Admission::RefusedInfected(scan) =
            core_db::attachment_scans::admit(
                &mut ctx.tx,
                core_db::attachment_scans::NewScan {
                    org_id,
                    sha256: &sha,
                    status,
                    detail: detail.as_deref(),
                    scanner: scanner_name,
                    size_bytes: body.len() as i64,
                    content_type: &content_type,
                    filename: &filename,
                    storage_key: &storage_key,
                    ticket_id: None,
                    uploaded_by_user_id: staff_id,
                    uploaded_by_portal_user_id: None,
                },
            )
            .await?
        {
            return Ok((
                ctx,
                Err(ApiError::UploadQuarantined {
                    sha256: scan.sha256,
                    filename: scan.filename,
                    scanner: scan.scanner,
                    detail: scan.detail,
                }),
            ));
        }
        let row = esign::insert_temp_upload(
            &mut ctx.tx,
            esign::NewEsignTempUpload {
                id: upload_id,
                org_id,
                uploaded_by: staff_id,
                filename: &filename,
                size_bytes: body.len() as i64,
                sha256: &sha,
                storage_key: &storage_key,
                scan_status: match status {
                    core_domain::entities::ScanStatus::Clean => "clean",
                    _ => "skipped",
                },
                expires_at,
            },
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.temp_upload_created",
                ENTITY_REQUEST,
                &upload_id.to_string(),
                json!({
                    "upload_id": upload_id,
                    "filename": row.filename,
                    "size_bytes": row.size_bytes,
                    "sha256": row.sha256,
                    "scan_status": row.scan_status,
                    "expires_at": row.expires_at,
                }),
            ),
        )
        .await?;
        Ok((
            ctx,
            Ok(EsignTempUploadView {
                id: row.id,
                filename: row.filename,
                size_bytes: row.size_bytes,
                sha256: row.sha256,
                scan_status: row.scan_status,
                expires_at: row.expires_at,
            }),
        ))
    })
    .await?;
    let view = outcome?;
    Ok(Json(view))
}

// --- signature requests --------------------------------------------------------

#[utoipa::path(operation_id = "esign_requests_create", post, path = "/api/v1/esign/requests", tag = "esign", security(("bearer" = [])),
    request_body = EsignCreateRequest,
    responses((status = 200, body = EsignRequestDetail), (status = 403), (status = 404), (status = 409), (status = 422)))]
pub async fn create_request(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<EsignCreateRequest>,
) -> ApiResult<Json<EsignRequestDetail>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    let state_ref = &state;

    let recipients = validate_request_inputs(&req.recipients, &req.subject, &req.message)?;
    let source_kind = req.source.kind.trim();
    if source_kind != "document_attachment" && source_kind != "temp_upload" {
        return Err(ApiError::Validation(
            "source.kind must be document_attachment or temp_upload".into(),
        ));
    }
    if source_kind == "document_attachment" && req.source.temp_upload_id.is_some() {
        return Err(ApiError::Validation(
            "source.temp_upload_id is not used with document_attachment".into(),
        ));
    }
    if source_kind == "temp_upload" && req.source.attachment_id.is_some() {
        return Err(ApiError::Validation(
            "source.attachment_id is not used with temp_upload".into(),
        ));
    }
    // Record-level edit authority for the source/related records (issue #406).
    if source_kind == "document_attachment"
        || (source_kind == "temp_upload" && req.source.document_id.is_some())
    {
        require_permission(&authed.principal, documents(Action::Edit))?;
    }
    if req.quote_id.is_some() || req.contract_id.is_some() {
        require_permission(&authed.principal, commercial(Action::Edit))?;
    }
    if req.client_id.is_some() {
        require_permission(
            &authed.principal,
            Permission::Matrix {
                module: Module::Clients,
                action: Action::Edit,
            },
        )?;
    }

    let idempotency_input = match req.idempotency_key.as_deref() {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > 120 || trimmed.chars().any(char::is_control) {
                return Err(ApiError::Validation(
                    "idempotency_key must be 1-120 printable characters".into(),
                ));
            }
            Some(trimmed.to_string())
        }
        None => None,
    };
    let new_id = Uuid::now_v7();
    let idempotency_key = idempotency_input
        .clone()
        .unwrap_or_else(|| format!("request-{new_id}"));
    let subject = req.subject.trim().to_string();
    let message = req.message.clone();
    let detail = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        // Idempotent create: an existing request with the same key and the
        // same input wins; reusing the key for a different request is a
        // typed conflict rather than silently returning the first one.
        if let Some(existing) =
            esign::find_request_by_idempotency(&mut ctx.tx, org_id, &idempotency_key).await?
        {
            let stored_recipients = esign::list_recipients(&mut ctx.tx, org_id, existing.id).await?;
            let stored_map: BTreeMap<(String, &str), (&str, i32)> = stored_recipients
                .iter()
                .map(|r| {
                    (
                        (r.email.to_ascii_lowercase(), r.role.as_str()),
                        (r.name.as_str(), r.routing_order),
                    )
                })
                .collect();
            let wanted_map: BTreeMap<(String, &str), (String, i32)> = recipients
                .iter()
                .map(|r| {
                    (
                        (
                            r.email.trim().to_ascii_lowercase(),
                            r.role.as_str(),
                        ),
                        (r.name.trim().to_string(), r.routing_order),
                    )
                })
                .collect();
            let same = existing.connection_id == req.connection_id
                && existing.subject == subject
                && existing.message == message
                && existing.source_kind == source_kind
                && existing.source_document_id == req.source.document_id
                && existing.source_document_attachment_id == req.source.attachment_id
                && existing.source_temp_upload_id == req.source.temp_upload_id
                && existing.quote_id == req.quote_id
                && existing.contract_id == req.contract_id
                && existing.send_now_requested == req.send_now
                && (req.client_id.is_none() || req.client_id == existing.client_id)
                && stored_map.len() == wanted_map.len()
                && wanted_map.iter().all(|(key, (name, order))| {
                    stored_map
                        .get(key)
                        .is_some_and(|(stored_name, stored_order)| *stored_name == name.as_str() && *stored_order == *order)
                });
            if !same {
                return Err(ApiError::IdempotencyKeyReused);
            }
            let detail = request_detail(&mut ctx.tx, org_id, &existing).await?;
            return Ok((ctx, detail));
        }
        let connection = esign::get_connection(&mut ctx.tx, org_id, req.connection_id).await?;
        if !connection_is_ready(&connection) {
            return Err(ApiError::Conflict(
                "the e-signature connection is disabled or needs a successful connection test before sending"
                    .into(),
            ));
        }
        let descriptor = esign_bridge::descriptor_for_connection(&mut ctx.tx, org_id, &connection)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(
                    "the e-signature provider plugin pinned to this connection is unavailable"
                        .into(),
                )
            })?;
        let certificate_expected = descriptor.supports_certificate;

        // Related record existence + client derivation.
        let mut client_id = req.client_id;
        if let Some(quote_id) = req.quote_id {
            let quote_client: Option<Uuid> = sqlx::query_scalar!(
                r#"SELECT client_id FROM quotes WHERE org_id = $1 AND id = $2"#,
                org_id,
                quote_id,
            )
    .fetch_optional(&mut *ctx.tx)
            .await?;
            let Some(quote_client) = quote_client else {
                return Err(ApiError::NotFound);
            };
            if let Some(explicit) = client_id {
                if explicit != quote_client {
                    return Err(ApiError::Validation(
                        "client_id does not match the quote's client".into(),
                    ));
                }
            } else {
                client_id = Some(quote_client);
            }
        }
        if let Some(contract_id) = req.contract_id {
            let contract_client: Option<Uuid> = sqlx::query_scalar!(
                r#"SELECT client_id FROM contracts WHERE org_id = $1 AND id = $2"#,
                org_id,
                contract_id,
            )
    .fetch_optional(&mut *ctx.tx)
            .await?;
            let Some(contract_client) = contract_client else {
                return Err(ApiError::NotFound);
            };
            if let Some(explicit) = client_id {
                if explicit != contract_client {
                    return Err(ApiError::Validation(
                        "client_id does not match the contract's client".into(),
                    ));
                }
            } else {
                client_id = Some(contract_client);
            }
        }
        if let Some(client_id) = client_id {
            require_permission(
                &authed.principal,
                Permission::Matrix {
                    module: Module::Clients,
                    action: Action::Edit,
                },
            )?;
            let exists: bool = sqlx::query_scalar!(
                r#"SELECT EXISTS(SELECT 1 FROM clients WHERE org_id = $1 AND id = $2) AS "exists!""#,
                org_id,
                client_id,
            )
    .fetch_one(&mut *ctx.tx)
            .await?;
            if !exists {
                return Err(ApiError::NotFound);
            }
        }

        // A temp upload started from a document record keeps that document
        // association so the document's status panel lists the request.
        if source_kind == "temp_upload" {
            if let Some(document_id) = req.source.document_id {
                core_db::documents::get_document(&mut *ctx.tx, org_id, document_id).await?;
            }
        }

        // Resolve the immutable snapshot from the admitted source.
        let (snapshot_filename, snapshot_sha256, snapshot_size_bytes, snapshot_storage_key,
             source_document_id, source_document_attachment_id, source_temp_upload_id) =
            match source_kind {
                "document_attachment" => {
                    let document_id = req.source.document_id.ok_or_else(|| {
                        ApiError::Validation("source.document_id is required".into())
                    })?;
                    let attachment_id = req.source.attachment_id.ok_or_else(|| {
                        ApiError::Validation("source.attachment_id is required".into())
                    })?;
                    let attachment = core_db::document_attachments::get(
                        &mut ctx.tx,
                        org_id,
                        document_id,
                        attachment_id,
                    )
                    .await?;
                    if !attachment.content_type.eq_ignore_ascii_case("application/pdf") {
                        return Err(ApiError::Validation(
                            "only a PDF document attachment can be sent for signature".into(),
                        ));
                    }
                    core_esign::validate_snapshot_filename(&attachment.filename)
                        .map_err(|e| ApiError::Validation(e.0))?;
                    let admission = crate::routes::attachments::verdict_for(
                        &mut ctx.tx,
                        org_id,
                        &attachment.sha256,
                    )
                    .await?;
                    crate::routes::attachments::check_admission(
                        admission,
                        crate::routes::attachments::scanner_installed(state_ref),
                    )?;
                    let bytes = read_store_bytes(state_ref, &attachment.storage_key).await?;
                    if sha256_hex(&bytes) != attachment.sha256 {
                        return Err(ApiError::Conflict(
                            "the stored document attachment does not match its recorded digest"
                                .into(),
                        ));
                    }
                    core_esign::validate_snapshot_bytes(&bytes)
                        .map_err(|e| ApiError::Validation(e.0))?;
                    (
                        attachment.filename,
                        attachment.sha256,
                        attachment.size_bytes,
                        attachment.storage_key,
                        Some(document_id),
                        Some(attachment_id),
                        None,
                    )
                }
                _ => {
                    let source_document_id = match req.source.document_id {
                        Some(document_id) => Some(document_id),
                        None => None,
                    };
                    let upload_id = req.source.temp_upload_id.ok_or_else(|| {
                        ApiError::Validation("source.temp_upload_id is required".into())
                    })?;
                    // Lock the upload row until commit: cleanup must not delete
                    // it while its bytes are becoming the snapshot owner.
                    let upload = esign::get_temp_upload_for_update(&mut ctx.tx, org_id, upload_id)
                        .await?
                        .ok_or(ApiError::NotFound)?;
                    if upload.expires_at <= Utc::now() {
                        return Err(ApiError::Validation(
                            "the temporary PDF upload has expired; upload it again".into(),
                        ));
                    }
                    if upload.scan_status != "clean" && upload.scan_status != "skipped" {
                        return Err(ApiError::Conflict(
                            "the temporary PDF upload did not pass the scan gate".into(),
                        ));
                    }
                    let admission = crate::routes::attachments::verdict_for(
                        &mut ctx.tx,
                        org_id,
                        &upload.sha256,
                    )
                    .await?;
                    crate::routes::attachments::check_admission(
                        admission,
                        crate::routes::attachments::scanner_installed(state_ref),
                    )?;
                    let bytes = read_store_bytes(state_ref, &upload.storage_key).await?;
                    if sha256_hex(&bytes) != upload.sha256 {
                        return Err(ApiError::Conflict(
                            "the temporary upload bytes do not match their recorded digest"
                                .into(),
                        ));
                    }
                    core_esign::validate_snapshot_bytes(&bytes)
                        .map_err(|e| ApiError::Validation(e.0))?;
                    (
                        upload.filename,
                        upload.sha256,
                        upload.size_bytes,
                        upload.storage_key,
                        source_document_id,
                        None,
                        Some(upload_id),
                    )
                }
            };

        let row = esign::create_request(
            &mut ctx.tx,
            esign::NewEsignRequest {
                id: new_id,
                org_id,
                connection_id: connection.id,
                provider_key: &connection.provider_key,
                provider_entry_key: &connection.provider_entry_key,
                idempotency_key: &idempotency_key,
                snapshot_filename: &snapshot_filename,
                snapshot_sha256: &snapshot_sha256,
                snapshot_size_bytes,
                snapshot_storage_key: &snapshot_storage_key,
                source_kind,
                source_document_id,
                source_document_attachment_id,
                source_temp_upload_id,
                client_id,
                quote_id: req.quote_id,
                contract_id: req.contract_id,
                subject: &subject,
                message: &message,
                created_by: staff_id,
                certificate_expected,
                send_now_requested: req.send_now,
                send_connection_config_version: Some(connection.config_version),
            },
        )
        .await
        .map_err(map_esign_conflict)?;

        for recipient in &recipients {
            esign::insert_recipient(
                &mut ctx.tx,
                org_id,
                new_id,
                recipient.name.trim(),
                &recipient.email.trim().to_ascii_lowercase(),
                recipient.role.as_str(),
                recipient.routing_order,
            )
            .await
            .map_err(map_esign_conflict)?;
        }
        esign::insert_file(
            &mut ctx.tx,
            esign::NewEsignFile {
                id: Uuid::now_v7(),
                org_id,
                request_id: new_id,
                kind: "snapshot",
                filename: &snapshot_filename,
                content_type: "application/pdf",
                size_bytes: snapshot_size_bytes,
                sha256: &snapshot_sha256,
                storage_key: &snapshot_storage_key,
                uploaded_by: staff_id,
            },
        )
        .await?;
        if let Some(temp_upload_id) = source_temp_upload_id {
            // The snapshot file row now owns the object; drop the temp row.
            esign::delete_temp_upload(&mut ctx.tx, org_id, temp_upload_id).await?;
        }
        // Additively link the source document to the quote/contract record.
        if let Some(document_id) = source_document_id {
            if let Some(quote_id) = req.quote_id {
                core_db::document_links::ensure_link(
                    &mut *ctx.tx,
                    org_id,
                    Uuid::now_v7(),
                    core_domain::entities::LinkKind::Document,
                    document_id,
                    core_domain::entities::LinkKind::Quote,
                    quote_id,
                    user_id,
                )
                .await?;
            }
            if let Some(contract_id) = req.contract_id {
                core_db::document_links::ensure_link(
                    &mut *ctx.tx,
                    org_id,
                    Uuid::now_v7(),
                    core_domain::entities::LinkKind::Document,
                    document_id,
                    core_domain::entities::LinkKind::Contract,
                    contract_id,
                    user_id,
                )
                .await?;
            }
        }
        timeline_event(
            &mut ctx,
            org_id,
            new_id,
            "created",
            "staff",
            Some("created"),
            false,
            json!({
                "source_kind": source_kind,
                "provider_key": connection.provider_key,
                "snapshot_sha256": snapshot_sha256,
                "recipient_count": recipients.len(),
            }),
            staff_id,
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.request_created",
                ENTITY_REQUEST,
                &new_id.to_string(),
                json!({
                    "request_id": new_id,
                    "connection_id": connection.id,
                    "provider_key": connection.provider_key,
                    "status": "created",
                    "source_kind": source_kind,
                    "snapshot_sha256": snapshot_sha256,
                    "recipient_count": recipients.len(),
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_REQUEST_CREATED,
            ENTITY_REQUEST,
            Some(new_id.to_string().as_str()),
            &request_changed_event(&row, "created"),
        )
        .await?;
        if req.send_now {
            core_db::queue::enqueue(
                &mut *ctx.tx,
                &core_db::queue::NewJob {
                    org_id,
                    kind: "esign.send".into(),
                    payload: json!({ "org_id": org_id, "request_id": new_id }),
                    max_attempts: 5,
                },
            )
            .await?;
        }
        let detail = request_detail(&mut ctx.tx, org_id, &row).await?;
        Ok((ctx, detail))
    })
    .await?;
    Ok(Json(detail))
}

fn map_esign_conflict(error: core_db::DbError) -> ApiError {
    match error {
        core_db::DbError::Conflict(detail) => {
            if detail.contains("uq_esign_requests_idempotency") {
                ApiError::IdempotencyKeyReused
            } else if detail.contains("uq_esign_requests_provider_envelope") {
                ApiError::Conflict("this provider envelope is already linked to a request".into())
            } else if detail.contains("uq_esign_provider_connections_org_provider") {
                ApiError::Conflict(
                    "a connection for this provider already exists in this workspace".into(),
                )
            } else {
                ApiError::Conflict("this e-signature record conflicts with an existing one".into())
            }
        }
        other => other.into(),
    }
}

#[utoipa::path(operation_id = "esign_requests_list", get, path = "/api/v1/esign/requests", tag = "esign", security(("bearer" = [])),
    params(("document_id" = Option<Uuid>, Query), ("quote_id" = Option<Uuid>, Query), ("contract_id" = Option<Uuid>, Query), ("client_id" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = EsignRequestList)))]
pub async fn list_requests(
    State(state): State<AppState>,
    extensions: Extensions,
    axum::extract::Query(query): axum::extract::Query<EsignListRequestsQuery>,
) -> ApiResult<Json<EsignRequestList>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let rows = esign::list_requests(
        &mut tx,
        org_id,
        RequestFilter {
            document_id: query.document_id,
            quote_id: query.quote_id,
            contract_id: query.contract_id,
            client_id: query.client_id,
        },
        query.limit.unwrap_or(100),
    )
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let files = esign::list_files_for_requests(&mut tx, org_id, &ids).await?;
    tx.commit().await.map_err(ApiError::from)?;
    let mut by_request: BTreeMap<Uuid, Vec<EsignFileRow>> = BTreeMap::new();
    for file in files {
        by_request.entry(file.request_id).or_default().push(file);
    }
    let requests = rows
        .iter()
        .map(|row| {
            let files = by_request.get(&row.id).map(Vec::as_slice).unwrap_or(&[]);
            request_summary(row, files)
        })
        .collect();
    Ok(Json(EsignRequestList { requests }))
}

#[utoipa::path(operation_id = "esign_requests_get", get, path = "/api/v1/esign/requests/{id}", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = EsignRequestDetail), (status = 404)))]
pub async fn get_request(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<EsignRequestDetail>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let row = esign::get_request(&mut tx, org_id, id).await?;
    let detail = request_detail(&mut tx, org_id, &row).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(detail))
}

// --- state transitions: shared application helpers ------------------------------

enum AppliedOutcome {
    Applied(core_esign::EsignRequestStatus),
    Conflict,
    Stale,
    Unchanged,
    Unmatched,
}

/// Applies one provider status observation to a request inside an org-bound
/// transaction. Lock is held only for this short transaction. Returns the
/// outcome and whether the request became fully signed.
async fn apply_provider_observation(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    request: &EsignRequestRow,
    incoming_status: core_esign::EsignRequestStatus,
    recipient_updates: &[core_esign::RecipientUpdate],
    source: &str,
    provider_event_id: Option<&str>,
    provider_detail: Option<&str>,
    actor_user_id: Option<Uuid>,
) -> ApiResult<AppliedOutcome> {
    let current = core_esign::EsignRequestStatus::parse(&request.status)
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("unknown esign request status")))?;
    let decision = core_esign::apply_status(current, incoming_status);
    let detail = json!({
        "provider_event_id": provider_event_id,
        "provider_status": incoming_status.as_str(),
        "previous_status": current.as_str(),
        "provider_detail": provider_detail,
    });
    match decision {
        core_esign::StatusDecision::Unchanged => {
            // The aggregate request status may be unchanged while another
            // signer advances (for example a second signer views an already
            // viewed request); recipient progress is monotonic and independent.
            advance_recipient_statuses(ctx, org_id, request.id, recipient_updates).await?;
            timeline_event(
                ctx,
                org_id,
                request.id,
                "provider_status_duplicate",
                source,
                Some(current.as_str()),
                false,
                detail,
                actor_user_id,
            )
            .await?;
            Ok(AppliedOutcome::Unchanged)
        }
        core_esign::StatusDecision::Stale => {
            timeline_event(
                ctx,
                org_id,
                request.id,
                "provider_status_stale",
                source,
                Some(current.as_str()),
                false,
                detail,
                actor_user_id,
            )
            .await?;
            Ok(AppliedOutcome::Stale)
        }
        core_esign::StatusDecision::Conflict => {
            timeline_event(
                ctx,
                org_id,
                request.id,
                "provider_status_conflict",
                source,
                Some(incoming_status.as_str()),
                true,
                detail,
                actor_user_id,
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &audit_event(
                    org_id,
                    Actor::System,
                    "esign.request_status_conflict",
                    ENTITY_REQUEST,
                    &request.id.to_string(),
                    json!({
                        "request_id": request.id,
                        "current_status": current.as_str(),
                        "incoming_status": incoming_status.as_str(),
                        "provider_event_id": provider_event_id,
                    }),
                ),
            )
            .await?;
            Ok(AppliedOutcome::Conflict)
        }
        core_esign::StatusDecision::Apply(next) => {
            let updated =
                esign::apply_request_status(&mut ctx.tx, org_id, request.id, next.as_str()).await?;
            advance_recipient_statuses(ctx, org_id, request.id, recipient_updates).await?;
            timeline_event(
                ctx,
                org_id,
                request.id,
                &format!("status_{}", next.as_str()),
                source,
                Some(next.as_str()),
                false,
                detail,
                actor_user_id,
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &audit_event(
                    org_id,
                    Actor::System,
                    "esign.request_state_changed",
                    ENTITY_REQUEST,
                    &request.id.to_string(),
                    json!({
                        "request_id": request.id,
                        "connection_id": request.connection_id,
                        "provider_key": request.provider_key,
                        "from": current.as_str(),
                        "to": next.as_str(),
                        "source": source,
                        "provider_event_id": provider_event_id,
                    }),
                ),
            )
            .await?;
            ctx.emit(
                types::ESIGN_REQUEST_STATE_CHANGED,
                ENTITY_REQUEST,
                Some(request.id.to_string().as_str()),
                &request_changed_event(&updated, next.as_str()),
            )
            .await?;
            Ok(AppliedOutcome::Applied(next))
        }
    }
}

async fn advance_recipient_statuses(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    request_id: Uuid,
    updates: &[core_esign::RecipientUpdate],
) -> ApiResult<()> {
    for update in updates {
        esign::advance_recipient_status(
            &mut ctx.tx,
            org_id,
            request_id,
            &update.email,
            update.status.as_str(),
        )
        .await?;
    }
    Ok(())
}

/// Downloads the completed signed PDF (+ optional certificate) through the
/// provider bridge, scans both through the gate, stores them immutably and
/// links them to the request. Runs outside any request row lock. A scan hold
/// or a provider failure leaves the legal `signed` status intact and records a
/// timeline event so the UI can show "copy pending" / "copy held".
pub async fn finalize_signed_copy(
    state: &AppState,
    org_id: Uuid,
    request_id: Uuid,
    source: &str,
) -> ApiResult<bool> {
    let loaded = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
        let request = esign::get_request(&mut ctx.tx, org_id, request_id).await?;
        let files = esign::list_files(&mut ctx.tx, org_id, request_id).await?;
        let has_pdf = files.iter().any(|file| file.kind == "signed_pdf");
        let has_certificate = files.iter().any(|file| file.kind == "certificate");
        if has_pdf && has_certificate {
            return Ok((ctx, None));
        }
        let connection = esign::get_connection(&mut ctx.tx, org_id, request.connection_id).await?;
        let descriptor = esign_bridge::descriptor_for_connection(&mut ctx.tx, org_id, &connection)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(
                    "the e-signature provider plugin pinned to this connection is unavailable"
                        .into(),
                )
            })?;
        let envelope_id = request.provider_envelope_id.clone().ok_or_else(|| {
            ApiError::Conflict("the request has no provider envelope id to download".into())
        })?;
        Ok((
            ctx,
            Some((
                request,
                connection,
                descriptor,
                envelope_id,
                has_pdf,
                has_certificate,
            )),
        ))
    })
    .await?;
    let Some((request, connection, descriptor, envelope_id, has_pdf, has_certificate)) = loaded
    else {
        return Ok(false);
    };
    let provider = PluginEsignProvider::new(state.clone(), org_id, connection, descriptor);
    if has_pdf && !provider.capabilities().certificate {
        return Ok(false);
    }
    let signed_copy = match provider.download_signed_copy(&envelope_id).await {
        Ok(copy) => copy,
        Err(error) => {
            let error_code = error.code().to_string();
            let error_detail_value = error_detail(&error);
            org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                timeline_event(
                    &mut ctx,
                    org_id,
                    request_id,
                    "signed_copy_failed",
                    source,
                    Some("signed"),
                    false,
                    json!({ "error_code": error_code, "detail": error_detail_value }),
                    None,
                )
                .await?;
                Ok((ctx, ()))
            })
            .await?;
            return Err(error_to_api(error));
        }
    };

    let mut files: Vec<(&'static str, String, String, Vec<u8>)> = Vec::new();
    if !has_pdf {
        files.push((
            "signed_pdf",
            signed_copy.pdf_filename.clone(),
            "application/pdf".to_string(),
            signed_copy.pdf.clone(),
        ));
    }
    if !has_certificate {
        if let Some(certificate) = signed_copy.certificate {
            files.push((
                "certificate",
                signed_copy
                    .certificate_filename
                    .unwrap_or_else(|| "certificate.pdf".to_string()),
                "application/pdf".to_string(),
                certificate,
            ));
        }
    }
    let store = std::sync::Arc::clone(&state.store);
    let mut all_stored = true;
    for (kind, filename, content_type, bytes) in files {
        if bytes.is_empty() || !bytes.starts_with(b"%PDF-") {
            all_stored = false;
            org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                timeline_event(
                    &mut ctx,
                    org_id,
                    request_id,
                    "signed_copy_invalid",
                    source,
                    Some("signed"),
                    false,
                    json!({ "kind": kind, "detail": "downloaded file is not a PDF" }),
                    None,
                )
                .await?;
                Ok((ctx, ()))
            })
            .await?;
            continue;
        }
        let verdict = crate::scan_gate::gate(state, &bytes).await?;
        let sha = sha256_hex(&bytes);
        let storage_key = core_store::attachment_key(org_id, &sha);
        let store_for_tx = std::sync::Arc::clone(&store);
        let stored = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
            if verdict.status == core_domain::entities::ScanStatus::Infected {
                crate::scan_gate::quarantine(
                    &mut ctx,
                    store_for_tx.as_ref(),
                    crate::scan_gate::Rejection {
                        org_id,
                        sha256: &sha,
                        filename: &filename,
                        content_type: &content_type,
                        size_bytes: bytes.len() as i64,
                        bytes: bytes::Bytes::from(bytes.clone()),
                        ticket_id: None,
                        uploaded_by_user_id: None,
                        verdict: &verdict,
                    },
                )
                .await?;
                timeline_event(
                    &mut ctx,
                    org_id,
                    request_id,
                    "signed_copy_held",
                    source,
                    Some("signed"),
                    false,
                    json!({
                        "kind": kind,
                        "sha256": sha,
                        "scanner": verdict.scanner,
                        "detail": verdict.detail,
                    }),
                    None,
                )
                .await?;
                return Ok((ctx, false));
            }
            store_for_tx
                .put(
                    &storage_key,
                    &content_type,
                    bytes::Bytes::from(bytes.clone()),
                )
                .await
                .map_err(crate::routes::attachments::store_error)?;
            if let core_db::attachment_scans::Admission::RefusedInfected(scan) =
                core_db::attachment_scans::admit(
                    &mut ctx.tx,
                    core_db::attachment_scans::NewScan {
                        org_id,
                        sha256: &sha,
                        status: verdict.status,
                        detail: verdict.detail.as_deref(),
                        scanner: verdict.scanner,
                        size_bytes: bytes.len() as i64,
                        content_type: &content_type,
                        filename: &filename,
                        storage_key: &storage_key,
                        ticket_id: None,
                        uploaded_by_user_id: None,
                        uploaded_by_portal_user_id: None,
                    },
                )
                .await?
            {
                timeline_event(
                    &mut ctx,
                    org_id,
                    request_id,
                    "signed_copy_held",
                    source,
                    Some("signed"),
                    false,
                    json!({
                        "kind": kind,
                        "sha256": scan.sha256,
                        "scanner": scan.scanner,
                    }),
                    None,
                )
                .await?;
                return Ok((ctx, false));
            }
            let inserted = esign::insert_file(
                &mut ctx.tx,
                esign::NewEsignFile {
                    id: Uuid::now_v7(),
                    org_id,
                    request_id,
                    kind,
                    filename: &filename,
                    content_type: &content_type,
                    size_bytes: bytes.len() as i64,
                    sha256: &sha,
                    storage_key: &storage_key,
                    uploaded_by: None,
                },
            )
            .await?;
            if inserted.is_none() {
                return Ok((ctx, true));
            }
            timeline_event(
                &mut ctx,
                org_id,
                request_id,
                "signed_copy_stored",
                source,
                Some("signed"),
                false,
                json!({ "kind": kind, "sha256": sha, "size_bytes": bytes.len() }),
                None,
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &audit_event(
                    org_id,
                    Actor::System,
                    "esign.signed_copy_stored",
                    ENTITY_REQUEST,
                    &request_id.to_string(),
                    json!({
                        "request_id": request_id,
                        "connection_id": request.connection_id,
                        "kind": kind,
                        "sha256": sha,
                        "size_bytes": bytes.len(),
                    }),
                ),
            )
            .await?;
            ctx.emit(
                types::ESIGN_SIGNED_COPY_STORED,
                ENTITY_REQUEST,
                Some(request_id.to_string().as_str()),
                &serde_json::to_value(events::EsignSignedCopyStored {
                    request_id,
                    connection_id: request.connection_id,
                    kind: kind.to_string(),
                    sha256: sha.clone(),
                    size_bytes: bytes.len() as i64,
                })
                .unwrap_or(Value::Null),
            )
            .await?;
            Ok((ctx, true))
        })
        .await?;
        if !stored {
            all_stored = false;
        }
    }
    Ok(all_stored)
}

fn error_to_api(error: ProviderError) -> ApiError {
    match error {
        ProviderError::Authentication { detail }
        | ProviderError::Configuration { detail }
        | ProviderError::SecretsUnreadable { detail } => {
            ApiError::Conflict(format!("provider unavailable: {detail}"))
        }
        ProviderError::RateLimited { .. } => ApiError::RateLimited {
            retry_after_secs: 30,
        },
        ProviderError::Timeout { detail, .. } | ProviderError::Network { detail, .. } => {
            ApiError::Unavailable(format!("provider unavailable: {detail}"))
        }
        ProviderError::RecipientRejected { detail }
        | ProviderError::DocumentRejected { detail } => {
            ApiError::Validation(format!("provider rejected the request: {detail}"))
        }
        ProviderError::Unavailable { detail } => {
            ApiError::Unavailable(format!("provider unavailable: {detail}"))
        }
        other => ApiError::Conflict(format!("provider error: {}", other.code())),
    }
}

/// The linked record's own edit permission is required to send, retry or
/// resolve a signature request tied to a document, quote or contract.
fn require_request_linked_edit(
    principal: &core_domain::entities::Principal,
    request: &EsignRequestRow,
) -> ApiResult<()> {
    if request.quote_id.is_some() || request.contract_id.is_some() {
        require_permission(principal, commercial(Action::Edit))?;
    }
    if request.source_document_id.is_some() {
        require_permission(principal, documents(Action::Edit))?;
    }
    if request.client_id.is_some() {
        require_permission(
            principal,
            Permission::Matrix {
                module: Module::Clients,
                action: Action::Edit,
            },
        )?;
    }
    Ok(())
}

fn signed_copy_incomplete(detail: &EsignRequestDetail, certificate_expected: bool) -> bool {
    let has_pdf = detail.files.iter().any(|file| file.kind == "signed_pdf");
    let has_certificate = detail.files.iter().any(|file| file.kind == "certificate");
    !has_pdf || (certificate_expected && !has_certificate)
}

fn connection_is_ready(connection: &EsignConnectionRow) -> bool {
    connection.enabled
        && connection.status == "connected"
        && connection.tested_config_version == Some(connection.config_version)
}

async fn load_request(
    state: &AppState,
    org_id: Uuid,
    request_id: Uuid,
) -> ApiResult<EsignRequestRow> {
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, org_id)
        .await
        .map_err(ApiError::from)?;
    let request = esign::get_request(&mut tx, org_id, request_id).await?;
    tx.rollback().await.map_err(ApiError::from)?;
    Ok(request)
}

async fn load_provider_for_request(
    state: &AppState,
    org_id: Uuid,
    request_id: Uuid,
) -> ApiResult<(
    EsignRequestRow,
    EsignConnectionRow,
    std::sync::Arc<PluginEsignProvider>,
)> {
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, org_id)
        .await
        .map_err(ApiError::from)?;
    let request = esign::get_request(&mut tx, org_id, request_id).await?;
    let connection = esign::get_connection(&mut tx, org_id, request.connection_id).await?;
    let descriptor = esign_bridge::descriptor_for_connection(&mut tx, org_id, &connection)
        .await?
        .ok_or_else(|| {
            ApiError::Conflict(
                "the e-signature provider plugin pinned to this connection is unavailable".into(),
            )
        })?;
    tx.rollback().await.map_err(ApiError::from)?;
    let provider = PluginEsignProvider::new(state.clone(), org_id, connection.clone(), descriptor);
    Ok((request, connection, provider))
}

// --- void / resend / sync ------------------------------------------------------

#[utoipa::path(operation_id = "esign_requests_void", post, path = "/api/v1/esign/requests/{id}/void", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = EsignVoidRequest,
    responses((status = 200, body = EsignRequestDetail), (status = 404), (status = 409)))]
pub async fn void_request(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    body: Option<Json<EsignVoidRequest>>,
) -> ApiResult<Json<EsignRequestDetail>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    let reason = body
        .and_then(|Json(req)| req.reason)
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty());
    if reason.as_ref().is_some_and(|r| r.chars().count() > 500) {
        return Err(ApiError::Validation(
            "void reason must be at most 500 characters".into(),
        ));
    }
    let request = load_request(&state, org_id, id).await?;
    require_request_linked_edit(&authed.principal, &request)?;
    let status = request.status.as_str();
    if status == "created" && request.send_claimed_at.is_some() {
        return Err(ApiError::Conflict(
            "a send attempt may have reached the provider; sync the request before voiding".into(),
        ));
    }
    match status {
        "created" => {
            // Nothing reached the provider; void locally without requiring
            // the provider plugin to be loaded.
        }
        "sent" | "viewed" => {
            let envelope_id = request.provider_envelope_id.as_deref().ok_or_else(|| {
                ApiError::Conflict("the request has no provider envelope to cancel".into())
            })?;
            let (_request, _connection, provider) =
                load_provider_for_request(&state, org_id, id).await?;
            provider
                .void_envelope(envelope_id, reason.as_deref())
                .await
                .map_err(error_to_api)?;
        }
        "submission_uncertain" => {
            return Err(ApiError::Conflict(
                "the send outcome is unknown; sync the request with the provider before voiding"
                    .into(),
            ));
        }
        other => {
            return Err(ApiError::Conflict(format!(
                "a {other} signature request cannot be voided"
            )));
        }
    }
    let detail = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let current = esign::lock_request(&mut ctx.tx, org_id, id).await?;
        let current_status = current.status.as_str();
        let allowed = if status == "created" {
            current_status == "created" && current.send_claimed_at.is_none()
        } else {
            current_status == "sent" || current_status == "viewed"
        };
        if !allowed {
            return Err(ApiError::Conflict(
                "the request changed state while voiding; reload and retry".into(),
            ));
        }
        let row = esign::mark_request_voided(&mut ctx.tx, org_id, id, staff_id, reason.as_deref())
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(
                    "the request changed state while voiding; reload and retry".into(),
                )
            })?;
        timeline_event(
            &mut ctx,
            org_id,
            id,
            "voided",
            "staff",
            Some("voided"),
            false,
            json!({ "reason": reason, "previous_status": current_status }),
            staff_id,
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.request_voided",
                ENTITY_REQUEST,
                &id.to_string(),
                json!({
                    "request_id": id,
                    "connection_id": current.connection_id,
                    "provider_key": current.provider_key,
                    "reason": reason,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_REQUEST_VOIDED,
            ENTITY_REQUEST,
            Some(id.to_string().as_str()),
            &serde_json::to_value(events::EsignRequestVoided {
                request_id: id,
                connection_id: current.connection_id,
                reason: reason.clone(),
            })
            .unwrap_or(Value::Null),
        )
        .await?;
        let detail = request_detail(&mut ctx.tx, org_id, &row).await?;
        Ok((ctx, detail))
    })
    .await?;
    Ok(Json(detail))
}

#[utoipa::path(operation_id = "esign_requests_resend", post, path = "/api/v1/esign/requests/{id}/resend", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = EsignRequestDetail), (status = 404), (status = 409)))]
pub async fn resend_request(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<EsignRequestDetail>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    let (request, _connection, provider) = load_provider_for_request(&state, org_id, id).await?;
    require_request_linked_edit(&authed.principal, &request)?;
    if request.status != "sent" && request.status != "viewed" {
        return Err(ApiError::Conflict(format!(
            "only a sent or viewed request can be resent (current status: {})",
            request.status
        )));
    }
    let envelope_id = request.provider_envelope_id.as_deref().ok_or_else(|| {
        ApiError::Conflict("the request has no provider envelope to resend".into())
    })?;
    provider
        .resend_envelope(envelope_id)
        .await
        .map_err(error_to_api)?;
    let detail = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let current = esign::lock_request(&mut ctx.tx, org_id, id).await?;
        if current.status != "sent" && current.status != "viewed" {
            return Err(ApiError::Conflict(
                "the request changed state while resending; reload and retry".into(),
            ));
        }
        let row = esign::record_request_resend(&mut ctx.tx, org_id, id).await?;
        timeline_event(
            &mut ctx,
            org_id,
            id,
            "resent",
            "staff",
            Some(&current.status),
            false,
            json!({ "resend_count": row.resend_count }),
            staff_id,
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                actor,
                "esign.request_resent",
                ENTITY_REQUEST,
                &id.to_string(),
                json!({
                    "request_id": id,
                    "connection_id": current.connection_id,
                    "resend_count": row.resend_count,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_REQUEST_RESENT,
            ENTITY_REQUEST,
            Some(id.to_string().as_str()),
            &serde_json::to_value(events::EsignRequestResent {
                request_id: id,
                connection_id: current.connection_id,
                resend_count: row.resend_count,
            })
            .unwrap_or(Value::Null),
        )
        .await?;
        let detail = request_detail(&mut ctx.tx, org_id, &row).await?;
        Ok((ctx, detail))
    })
    .await?;
    Ok(Json(detail))
}

#[utoipa::path(operation_id = "esign_requests_sync", post, path = "/api/v1/esign/requests/{id}/sync", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = EsignRequestDetail), (status = 404), (status = 409), (status = 503)))]
pub async fn sync_request(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<EsignRequestDetail>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    let (request, connection, provider) = load_provider_for_request(&state, org_id, id).await?;
    // Sync can requeue, resubmit or apply provider state to a linked record;
    // require the same linked-record edit rule as void and resend on every
    // branch, before any provider call.
    require_request_linked_edit(&authed.principal, &request)?;

    if request.status == "created" && request.provider_envelope_id.is_none() {
        // Staff retry for a created request whose send job never completed.
        // An active claim belongs to a running send and is never cleared here.
        let detail = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
            let current = esign::lock_request(&mut ctx.tx, org_id, id).await?;
            if current.status != "created" || current.provider_envelope_id.is_some() {
                return Err(ApiError::Conflict(
                    "the request changed state before it could be queued again; reload and retry"
                        .into(),
                ));
            }
            if current
                .send_claimed_at
                .is_some_and(|at| at > Utc::now() - chrono::Duration::minutes(5))
            {
                return Err(ApiError::Conflict(
                    "a send is already in progress for this request".into(),
                ));
            }
            core_db::queue::enqueue(
                &mut *ctx.tx,
                &core_db::queue::NewJob {
                    org_id,
                    kind: "esign.send".into(),
                    payload: json!({ "org_id": org_id, "request_id": id }),
                    max_attempts: 5,
                },
            )
            .await?;
            timeline_event(
                &mut ctx,
                org_id,
                id,
                "send_requeued",
                "staff",
                Some("created"),
                false,
                json!({}),
                staff_id,
            )
            .await?;
            let request = esign::get_request(&mut ctx.tx, org_id, id).await?;
            let detail = request_detail(&mut ctx.tx, org_id, &request).await?;
            Ok((ctx, detail))
        })
        .await?;
        return Ok(Json(detail));
    }

    if request.status == "submission_uncertain" && request.provider_envelope_id.is_none() {
        if !connection_is_ready(&connection) {
            return Err(ApiError::Conflict(
                "the e-signature connection is disabled or needs a successful connection test before sending"
                    .into(),
            ));
        }
        if let Some(expected_version) = request.send_connection_config_version {
            if connection.config_version != expected_version {
                return Err(ApiError::Conflict(
                    "the connection configuration changed after this send started; check the provider for an existing envelope before sending a new request"
                        .into(),
                ));
            }
        }
        // Dropbox Sign honours an Idempotency-Key for 24 hours. Past that
        // window resubmitting the same key would create a second envelope, so
        // refuse automatic/manual resubmission and send staff to the provider.
        let uncertain_since = request
            .submission_uncertain_at
            .unwrap_or(request.updated_at);
        if Utc::now() - uncertain_since > chrono::Duration::hours(24) {
            return Err(ApiError::Conflict(
                "the provider's 24-hour idempotency window for this send has passed; check the provider for an existing envelope before sending a new request"
                    .into(),
            ));
        }
        // Explicit staff recovery for an ambiguous create with no envelope id:
        // re-submit the same request with the SAME stored idempotency key so a
        // provider that accepted the first attempt returns that envelope
        // instead of creating a second one. Never automatic.
        let recipients = {
            let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
            core_db::set_org(&mut tx, org_id)
                .await
                .map_err(ApiError::from)?;
            let rows = esign::list_recipients(&mut tx, org_id, id).await?;
            tx.rollback().await.map_err(ApiError::from)?;
            rows
        };
        let core_recipients: Vec<RecipientInput> = recipients
            .iter()
            .filter_map(|row| {
                Some(RecipientInput {
                    name: row.name.clone(),
                    email: row.email.clone(),
                    role: RecipientRole::parse(&row.role)?,
                    routing_order: row.routing_order,
                })
            })
            .collect();
        if core_recipients.is_empty() {
            return Err(ApiError::Conflict(
                "the request has no recipients to resolve".into(),
            ));
        }
        let snapshot = read_store_bytes(&state, &request.snapshot_storage_key).await?;
        if sha256_hex(&snapshot) != request.snapshot_sha256 {
            return Err(ApiError::Conflict(
                "the stored snapshot does not match its recorded sha256".into(),
            ));
        }
        // Recovery resubmits bytes, so it passes the same scan admission gate
        // as the initial send; a held snapshot keeps the request uncertain.
        let admission = {
            let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
            core_db::set_org(&mut tx, org_id)
                .await
                .map_err(ApiError::from)?;
            let admission =
                crate::routes::attachments::verdict_for(&mut tx, org_id, &request.snapshot_sha256)
                    .await?;
            tx.rollback().await.map_err(ApiError::from)?;
            admission
        };
        if let Err(refusal) = crate::routes::attachments::check_admission(
            admission,
            crate::routes::attachments::scanner_installed(&state),
        ) {
            return Err(ApiError::Conflict(format!(
                "the stored snapshot is not admitted by the scan gate: {refusal}"
            )));
        }
        let send = CreateEnvelopeRequest {
            request_id: id,
            idempotency_key: provider_idempotency_key(org_id, id, &request.idempotency_key),
            filename: request.snapshot_filename.clone(),
            snapshot,
            recipients: core_recipients,
            subject: request.subject.clone(),
            message: request.message.clone(),
            metadata: BTreeMap::new(),
        };
        let created = provider
            .create_envelope(&send)
            .await
            .map_err(error_to_api)?;
        let target = match created.status {
            core_esign::EsignRequestStatus::Created | core_esign::EsignRequestStatus::Sent => {
                core_esign::EsignRequestStatus::Sent
            }
            other => other,
        };
        let (detail, signed) = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
            let row = esign::attach_uncertain_envelope(
                &mut ctx.tx,
                org_id,
                id,
                &created.envelope_id,
                target.as_str(),
            )
            .await?
            .ok_or_else(|| {
                ApiError::Conflict(
                    "the request was resolved by another operation; reload and retry".into(),
                )
            })?;
            timeline_event(
                &mut ctx,
                org_id,
                id,
                "submission_resolved",
                "reconcile",
                Some(target.as_str()),
                false,
                json!({ "provider_envelope_id": created.envelope_id }),
                staff_id,
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &audit_event(
                    org_id,
                    actor.clone(),
                    "esign.request_state_changed",
                    ENTITY_REQUEST,
                    &id.to_string(),
                    json!({
                        "request_id": id,
                        "connection_id": row.connection_id,
                        "provider_key": row.provider_key,
                        "from": "submission_uncertain",
                        "to": target.as_str(),
                        "provider_envelope_id": created.envelope_id,
                    }),
                ),
            )
            .await?;
            ctx.emit(
                types::ESIGN_REQUEST_STATE_CHANGED,
                ENTITY_REQUEST,
                Some(id.to_string().as_str()),
                &request_changed_event(&row, target.as_str()),
            )
            .await?;
            let detail = request_detail(&mut ctx.tx, org_id, &row).await?;
            Ok((ctx, (detail, row.status == "signed")))
        })
        .await?;
        let mut detail = detail;
        if signed && signed_copy_incomplete(&detail, provider.capabilities().certificate) {
            if let Err(error) = finalize_signed_copy(&state, org_id, id, "reconcile").await {
                tracing::warn!(%error, request_id = %id, "esign signed copy finalize failed after recovery");
            }
            if let Ok(loaded) = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
                let row = esign::get_request(&mut ctx.tx, org_id, id).await?;
                let detail = request_detail(&mut ctx.tx, org_id, &row).await?;
                Ok((ctx, detail))
            })
            .await
            {
                detail = loaded;
            }
        }
        return Ok(Json(detail));
    }

    if request.status == "created" {
        return Err(ApiError::Conflict(
            "the request has not been handed to the provider yet".into(),
        ));
    }
    let envelope_id = request.provider_envelope_id.clone().ok_or_else(|| {
        ApiError::Conflict("the request has no provider envelope to reconcile".into())
    })?;
    let fetched = provider
        .fetch_status(&envelope_id)
        .await
        .map_err(error_to_api)?;
    let (detail, signed) = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let current = esign::lock_request(&mut ctx.tx, org_id, id).await?;
        let _outcome = apply_provider_observation(
            &mut ctx,
            org_id,
            &current,
            fetched.status,
            &fetched.recipients,
            "reconcile",
            fetched.provider_event_id.as_deref(),
            fetched.detail.as_deref(),
            staff_id,
        )
        .await?;
        let row = esign::get_request(&mut ctx.tx, org_id, id).await?;
        let signed = row.status == "signed";
        let detail = request_detail(&mut ctx.tx, org_id, &row).await?;
        Ok((ctx, (detail, signed)))
    })
    .await?;
    let mut detail = detail;
    if signed && signed_copy_incomplete(&detail, provider.capabilities().certificate) {
        if let Err(error) = finalize_signed_copy(&state, org_id, id, "reconcile").await {
            tracing::warn!(%error, request_id = %id, "esign signed copy finalize failed after sync");
        }
        if let Ok(loaded) = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
            let row = esign::get_request(&mut ctx.tx, org_id, id).await?;
            let detail = request_detail(&mut ctx.tx, org_id, &row).await?;
            Ok((ctx, detail))
        })
        .await
        {
            detail = loaded;
        }
    }
    Ok(Json(detail))
}

// --- authenticated file download -----------------------------------------------

fn valid_file_kind(kind: &str) -> bool {
    matches!(kind, "snapshot" | "signed_pdf" | "certificate")
}

async fn stream_request_file(
    state: &AppState,
    org_id: Uuid,
    request_id: Uuid,
    kind: &str,
    actor: Actor,
    actor_user_id: Option<Uuid>,
) -> ApiResult<Response> {
    if !valid_file_kind(kind) {
        return Err(ApiError::NotFound);
    }
    let file = org_tx::with_org_tx(
        state,
        org_id,
        actor_user_id.unwrap_or(org_id),
        |mut ctx| async move {
            let request = esign::get_request(&mut ctx.tx, org_id, request_id).await?;
            let file = esign::get_file(&mut ctx.tx, org_id, request_id, kind)
                .await?
                .ok_or(ApiError::NotFound)?;
            let admission =
                crate::routes::attachments::verdict_for(&mut ctx.tx, org_id, &file.sha256).await?;
            crate::routes::attachments::check_admission(
                admission,
                crate::routes::attachments::scanner_installed(state),
            )?;
            if kind == "signed_pdf" && request.status != "signed" {
                return Err(ApiError::Conflict(
                    "the signed copy is only available after every signer completes".into(),
                ));
            }
            core_db::audit::insert(
                &mut *ctx.tx,
                &audit_event(
                    org_id,
                    actor,
                    "esign.signed_copy_downloaded",
                    ENTITY_REQUEST,
                    &request_id.to_string(),
                    json!({
                        "request_id": request_id,
                        "connection_id": request.connection_id,
                        "kind": kind,
                        "sha256": file.sha256,
                    }),
                ),
            )
            .await?;
            ctx.emit(
                types::ESIGN_SIGNED_COPY_DOWNLOADED,
                ENTITY_REQUEST,
                Some(request_id.to_string().as_str()),
                &serde_json::to_value(events::EsignSignedCopyDownloaded {
                    request_id,
                    kind: kind.to_string(),
                    sha256: file.sha256.clone(),
                })
                .unwrap_or(Value::Null),
            )
            .await?;
            Ok((ctx, file))
        },
    )
    .await?;
    let obj = state
        .store
        .get(&file.storage_key)
        .await
        .map_err(crate::routes::attachments::store_error)?;
    let filename = file.filename.replace(['"', '\\'], "");
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, file.content_type.clone())
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header("x-marula-sha256", file.sha256.clone())
        .header(header::CONTENT_LENGTH, obj.size_bytes)
        .body(Body::from_stream(obj.stream))
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("file response build: {e}")))
}

#[utoipa::path(operation_id = "esign_requests_file_download", get, path = "/api/v1/esign/requests/{id}/files/{kind}", tag = "esign", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("kind" = String, Path)),
    responses((status = 200, content((Vec<u8> = "application/octet-stream"))), (status = 404), (status = 409)))]
pub async fn download_file(
    State(state): State<AppState>,
    extensions: Extensions,
    Path((id, kind)): Path<(Uuid, String)>,
) -> ApiResult<Response> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_perm())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (actor, staff_id) = acting_identity(&authed);
    // The request's record permissions also gate its file downloads.
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, user_id)
        .await
        .map_err(ApiError::from)?;
    let request = esign::get_request(&mut tx, org_id, id).await?;
    tx.rollback().await.map_err(ApiError::from)?;
    if request.source_document_id.is_some() {
        require_permission(&authed.principal, documents(Action::View))?;
    }
    if request.quote_id.is_some() || request.contract_id.is_some() {
        require_permission(&authed.principal, commercial(Action::View))?;
    }
    if request.client_id.is_some() {
        require_permission(
            &authed.principal,
            Permission::Matrix {
                module: Module::Clients,
                action: Action::View,
            },
        )?;
    }
    stream_request_file(&state, org_id, id, &kind, actor, staff_id).await
}

// --- public webhook ------------------------------------------------------------

fn webhook_ack_response(provider_key: &str) -> ApiResult<Response> {
    match esign_bridge::webhook_acknowledgement(provider_key) {
        Some(ack) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(Body::from(ack))
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("webhook acknowledgement build: {e}"))),
        None => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "ok": true }).to_string()))
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("webhook acknowledgement build: {e}"))),
    }
}

#[utoipa::path(operation_id = "esign_webhook", post, path = "/api/v1/webhooks/esign/{token}", tag = "esign",
    summary = "Dropbox Sign webhook (multipart/form-data with a json field)",
    params(("token" = String, Path)),
    request_body(content = EsignWebhookForm, content_type = "multipart/form-data"),
    responses((status = 200, description = "accepted (applied, duplicate, stale, ignored or conflict recorded)"),
              (status = 400, description = "malformed webhook"),
              (status = 401, description = "signature did not verify"),
              (status = 404, description = "unknown token"),
              (status = 422, description = "body too large or malformed"),
              (status = 429, description = "rate limited")))]
pub async fn esign_webhook(
    State(state): State<AppState>,
    Path(token): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult<Response> {
    if token.len() != 64 || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::NotFound);
    }
    if body.len() > MAX_WEBHOOK_BODY_BYTES {
        return Err(ApiError::Validation(format!(
            "webhook body is too large (max {MAX_WEBHOOK_BODY_BYTES} bytes)"
        )));
    }
    let token_hash = sha256_hex(token.to_ascii_lowercase().as_bytes());
    let lookup = esign::lookup_webhook_connection(&state.pool, &token_hash)
        .await?
        .ok_or(ApiError::NotFound)?;
    let provider_key_for_ack = lookup.r_provider_key.clone();
    if !lookup.r_enabled {
        return webhook_ack_response(&provider_key_for_ack);
    }
    let org_id = lookup.r_org_id;
    // Load the connection configuration and its pinned descriptor (fails
    // closed when the install lost its grant). verify_webhook receives the
    // same base URL and settings as authenticated provider calls.
    let (connection_row, descriptor) = {
        let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
        core_db::set_org(&mut tx, org_id)
            .await
            .map_err(ApiError::from)?;
        let connection_row = esign::get_connection(&mut *tx, org_id, lookup.r_id)
            .await
            .map_err(|error| match error {
                core_db::DbError::NotFound => ApiError::NotFound,
                other => ApiError::from(other),
            })?;
        let entry = plugin_surface::get_entry_by_key(
            &mut *tx,
            org_id,
            "esign_provider",
            &lookup.r_provider_entry_key,
        )
        .await?;
        let descriptor = entry
            .as_ref()
            .and_then(esign_bridge::descriptor_from_entry)
            .filter(|descriptor| descriptor.key == lookup.r_provider_key);
        tx.commit().await.map_err(ApiError::from)?;
        (
            connection_row,
            descriptor.ok_or_else(|| {
                ApiError::Conflict(
                    "the e-signature provider plugin pinned to this connection is unavailable"
                        .into(),
                )
            })?,
        )
    };
    // Rate limit before signature verification work. Every delivery counts,
    // including replays of an already-seen event id.
    let over_limit = org_tx::with_org_tx(&state, org_id, org_id, |mut ctx| async move {
        let count = esign::record_webhook_delivery(&mut ctx.tx, org_id, lookup.r_id).await?;
        Ok((ctx, count > MAX_WEBHOOK_PER_MINUTE))
    })
    .await?;
    if over_limit {
        return Err(ApiError::RateLimited {
            retry_after_secs: 30,
        });
    }
    let provider =
        esign_bridge::PluginEsignProvider::new(state.clone(), org_id, connection_row, descriptor);
    let webhook_headers =
        core_esign::WebhookHeaders::new(headers.iter().filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_string(), value.to_string()))
        }));
    let parsed = provider
        .verify_and_parse_webhook(&webhook_headers, &body)
        .await
        .map_err(|error| match error {
            ProviderError::WebhookSignatureInvalid => {
                ApiError::Unauthorized("webhook signature did not verify".into())
            }
            ProviderError::WebhookMalformed { detail } => ApiError::Validation(detail),
            ProviderError::SecretsUnreadable { detail } => ApiError::Conflict(detail),
            other => error_to_api(other),
        })?;
    let core_esign::WebhookParseResult::Accepted(events) = parsed;
    let payload_sha = sha256_hex(&body);
    let mut signed_requests: Vec<Uuid> = Vec::new();
    for event in events {
        let event_id: String = if event.event_id.len() <= 200 {
            event.event_id.clone()
        } else {
            sha256_hex(event.event_id.as_bytes())
        };
        let connection_id = lookup.r_id;
        let provider_key = lookup.r_provider_key.clone();
        let envelope_id_for_tx = event.envelope_id.clone();
        let payload_sha_for_tx = payload_sha.clone();
        let event_for_tx = event.clone();
        let event_id_for_tx = event_id.clone();
        let (outcome, finalize_id) =
            org_tx::with_org_tx(&state, org_id, org_id, |mut ctx| async move {
                let Some(_claimed) = esign::claim_webhook_event(
                    &mut ctx.tx,
                    esign::NewWebhookEvent {
                        org_id,
                        connection_id,
                        provider_event_id: &event_id_for_tx,
                        envelope_id: Some(&envelope_id_for_tx),
                        payload_sha256: &payload_sha_for_tx,
                    },
                )
                .await?
                else {
                    return Ok((ctx, (AppliedOutcome::Unchanged, None)));
                };
                let Some(request) = esign::find_request_by_envelope(
                    &mut ctx.tx,
                    org_id,
                    &provider_key,
                    &envelope_id_for_tx,
                )
                .await?
                else {
                    esign::finalize_webhook_event(
                        &mut ctx.tx,
                        org_id,
                        connection_id,
                        &event_id_for_tx,
                        None,
                        Some(&envelope_id_for_tx),
                        "unmatched",
                        &json!({}),
                    )
                    .await?;
                    return Ok((ctx, (AppliedOutcome::Unmatched, None)));
                };
                let current = esign::lock_request(&mut ctx.tx, org_id, request.id).await?;
                let decision = apply_provider_observation(
                    &mut ctx,
                    org_id,
                    &current,
                    event_for_tx.status,
                    &event_for_tx.recipients,
                    "webhook",
                    Some(&event_id_for_tx),
                    event_for_tx.detail.as_deref(),
                    None,
                )
                .await?;
                let finalize_id = match &decision {
                    AppliedOutcome::Applied(s) if *s == core_esign::EsignRequestStatus::Signed => {
                        Some(request.id)
                    }
                    _ if current.status == "signed" => Some(request.id),
                    _ => None,
                };
                let (outcome_word, outcome) = match &decision {
                    AppliedOutcome::Applied(_) => ("applied", decision),
                    AppliedOutcome::Conflict => ("conflict", decision),
                    AppliedOutcome::Stale => ("stale", decision),
                    AppliedOutcome::Unchanged => ("duplicate", decision),
                    AppliedOutcome::Unmatched => ("unmatched", decision),
                };
                esign::finalize_webhook_event(
                    &mut ctx.tx,
                    org_id,
                    connection_id,
                    &event_id_for_tx,
                    Some(request.id),
                    Some(&envelope_id_for_tx),
                    outcome_word,
                    &json!({
                        "incoming_status": event_for_tx.status.as_str(),
                        "previous_status": current.status,
                        "occurred_at": event_for_tx.occurred_at,
                        "detail": event_for_tx.detail,
                    }),
                )
                .await?;
                Ok((ctx, (outcome, finalize_id)))
            })
            .await?;
        let _ = outcome;
        if let Some(request_id) = finalize_id {
            if !signed_requests.contains(&request_id) {
                signed_requests.push(request_id);
            }
        }
    }
    for request_id in signed_requests {
        if let Err(error) = finalize_signed_copy(&state, org_id, request_id, "webhook").await {
            tracing::warn!(%error, %request_id, "esign signed copy finalize failed after webhook");
        }
    }
    webhook_ack_response(&provider_key_for_ack)
}

// --- internal worker seams -----------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendJobOutcome {
    Done,
    Retry,
}

/// How a provider create failure is treated by the send worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendFailureClass {
    /// The provider may have accepted the envelope: record
    /// `submission_uncertain` and never retry the create automatically.
    Ambiguous,
    /// The provider definitely did not accept it: release the claim and let
    /// the queue retry with the same idempotency key.
    Retryable,
    /// A definitive refusal: mark the request `error`.
    Terminal,
}

fn classify_send_failure(error: &ProviderError) -> SendFailureClass {
    if error.is_ambiguous() {
        SendFailureClass::Ambiguous
    } else if error.is_retryable() {
        SendFailureClass::Retryable
    } else {
        SendFailureClass::Terminal
    }
}

/// Processes one `esign.send` job. No request row lock is held across the
/// provider call: a conditional UPDATE claims the request with a per-attempt
/// claim id, commits, and only the result is applied in a second short
/// transaction. Completion writes require that claim id, so an expired attempt
/// can never clear a newer attempt's claim or overwrite its result. An
/// ambiguous failure moves the request to `submission_uncertain` and never
/// retries create automatically.
pub async fn process_send_job(
    state: &AppState,
    org_id: Uuid,
    request_id: Uuid,
) -> ApiResult<SendJobOutcome> {
    let (claimed, in_flight) = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
        if let Some(request) = esign::claim_request_for_send(&mut ctx.tx, org_id, request_id).await?
        {
            let claim_id = request.send_claim_id.ok_or_else(|| {
                ApiError::Internal(anyhow::anyhow!(
                    "claimed e-signature request has no attempt claim id"
                ))
            })?;
            let connection =
                esign::get_connection(&mut ctx.tx, org_id, request.connection_id).await?;
            if !esign::stamp_send_connection_config(
                &mut ctx.tx,
                org_id,
                request_id,
                claim_id,
                connection.config_version,
            )
            .await?
            {
                return Err(ApiError::Internal(anyhow::anyhow!(
                    "the claimed e-signature request lost its claim before configuration was stamped"
                )));
            }
            let descriptor =
                esign_bridge::descriptor_for_connection(&mut ctx.tx, org_id, &connection).await?;
            let recipients = esign::list_recipients(&mut ctx.tx, org_id, request_id).await?;
            return Ok((
                ctx,
                (
                    Some((request, claim_id, connection, descriptor, recipients)),
                    false,
                ),
            ));
        }
        let current = match esign::get_request(&mut ctx.tx, org_id, request_id).await {
            Ok(row) => row,
            Err(core_db::DbError::NotFound) => return Ok((ctx, (None, false))),
            Err(error) => return Err(error.into()),
        };
        if current.status == "created" && current.provider_envelope_id.is_none() {
            if let Some(claimed_at) = current.send_claimed_at {
                if claimed_at > Utc::now() - chrono::Duration::minutes(5) {
                    // Another attempt owns a live claim: tell the queue to
                    // retry later instead of marking this job done.
                    return Ok((ctx, (None, true)));
                }
                if let Some(row) =
                    esign::expire_stale_send_claim(&mut ctx.tx, org_id, request_id).await?
                {
                    timeline_event(
                        &mut ctx,
                        org_id,
                        request_id,
                        "submission_uncertain",
                        "worker",
                        Some("submission_uncertain"),
                        false,
                        json!({
                            "error_code": "send_attempt_abandoned",
                            "detail": "the send attempt ended before a provider result was recorded",
                        }),
                        None,
                    )
                    .await?;
                    core_db::audit::insert(
                        &mut *ctx.tx,
                        &audit_event(
                            org_id,
                            Actor::System,
                            "esign.request_state_changed",
                            ENTITY_REQUEST,
                            &request_id.to_string(),
                            json!({
                                "request_id": request_id,
                                "connection_id": current.connection_id,
                                "provider_key": current.provider_key,
                                "from": "created",
                                "to": "submission_uncertain",
                                "error_code": "send_attempt_abandoned",
                            }),
                        ),
                    )
                    .await?;
                    ctx.emit(
                        types::ESIGN_REQUEST_STATE_CHANGED,
                        ENTITY_REQUEST,
                        Some(request_id.to_string().as_str()),
                        &request_changed_event(&row, "submission_uncertain"),
                    )
                    .await?;
                }
            }
        }
        Ok((ctx, (None, false)))
    })
    .await?;
    if in_flight {
        return Ok(SendJobOutcome::Retry);
    }
    let Some((request, claim_id, connection, descriptor, recipients)) = claimed else {
        return Ok(SendJobOutcome::Done);
    };

    let Some(descriptor) = descriptor else {
        mark_send_terminal(
            state,
            org_id,
            request_id,
            claim_id,
            "configuration_error",
            "provider plugin unavailable",
        )
        .await?;
        return Ok(SendJobOutcome::Done);
    };
    if !connection_is_ready(&connection) {
        mark_send_terminal(
            state,
            org_id,
            request_id,
            claim_id,
            "connection_not_ready",
            "the connection is disabled or needs a successful test before sending",
        )
        .await?;
        return Ok(SendJobOutcome::Done);
    }
    let snapshot = match read_snapshot_for_send(state, &request.snapshot_storage_key).await {
        Ok(bytes) => bytes,
        Err(SnapshotLoadFailure::Definitive(detail)) => {
            mark_send_terminal(
                state,
                org_id,
                request_id,
                claim_id,
                "snapshot_unavailable",
                &detail,
            )
            .await?;
            return Ok(SendJobOutcome::Done);
        }
        Err(SnapshotLoadFailure::Transient(detail)) => {
            let released = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                let released =
                    esign::release_send_claim(&mut ctx.tx, org_id, request_id, claim_id).await?;
                if released {
                    timeline_event(
                        &mut ctx,
                        org_id,
                        request_id,
                        "send_retryable_failure",
                        "worker",
                        Some("created"),
                        false,
                        json!({ "error_code": "snapshot_unavailable", "detail": detail }),
                        None,
                    )
                    .await?;
                }
                Ok((ctx, released))
            })
            .await?;
            return Ok(if released {
                SendJobOutcome::Retry
            } else {
                SendJobOutcome::Done
            });
        }
    };
    if sha256_hex(&snapshot) != request.snapshot_sha256 {
        mark_send_terminal(
            state,
            org_id,
            request_id,
            claim_id,
            "snapshot_integrity_failed",
            "the stored snapshot does not match its recorded sha256",
        )
        .await?;
        return Ok(SendJobOutcome::Done);
    }
    let admission = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
        let admission =
            crate::routes::attachments::verdict_for(&mut ctx.tx, org_id, &request.snapshot_sha256)
                .await?;
        Ok((ctx, admission))
    })
    .await?;
    if let Err(refusal) = crate::routes::attachments::check_admission(
        admission,
        crate::routes::attachments::scanner_installed(state),
    ) {
        mark_send_terminal(
            state,
            org_id,
            request_id,
            claim_id,
            "snapshot_not_admitted",
            &refusal.to_string(),
        )
        .await?;
        return Ok(SendJobOutcome::Done);
    }
    let core_recipients: Vec<RecipientInput> = recipients
        .iter()
        .filter_map(|r| {
            Some(RecipientInput {
                name: r.name.clone(),
                email: r.email.clone(),
                role: RecipientRole::parse(&r.role)?,
                routing_order: r.routing_order,
            })
        })
        .collect();
    if core_recipients.is_empty() {
        mark_send_terminal(
            state,
            org_id,
            request_id,
            claim_id,
            "recipient_rejected",
            "the request has no recipients",
        )
        .await?;
        return Ok(SendJobOutcome::Done);
    }
    let provider = PluginEsignProvider::new(state.clone(), org_id, connection, descriptor);
    let send = CreateEnvelopeRequest {
        request_id,
        // The provider-facing key namespaces the stored key by org and request
        // id: retries of this request present the same provider key.
        idempotency_key: provider_idempotency_key(org_id, request_id, &request.idempotency_key),
        filename: request.snapshot_filename.clone(),
        snapshot,
        recipients: core_recipients,
        subject: request.subject.clone(),
        message: request.message.clone(),
        metadata: BTreeMap::new(),
    };
    let outcome = provider.create_envelope(&send).await;
    match outcome {
        Ok(created) => {
            let target = match created.status {
                core_esign::EsignRequestStatus::Created | core_esign::EsignRequestStatus::Sent => {
                    core_esign::EsignRequestStatus::Sent
                }
                other => other,
            };
            let persisted = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                let current = esign::lock_request(&mut ctx.tx, org_id, request_id).await?;
                let Some(row) = esign::mark_request_sent(
                    &mut ctx.tx,
                    org_id,
                    request_id,
                    claim_id,
                    &created.envelope_id,
                )
                .await?
                else {
                    return Ok((ctx, ()));
                };
                let row = if target != core_esign::EsignRequestStatus::Sent {
                    esign::apply_request_status(&mut ctx.tx, org_id, request_id, target.as_str())
                        .await?
                } else {
                    row
                };
                let event_type = if target == core_esign::EsignRequestStatus::Sent {
                    "sent".to_string()
                } else {
                    format!("status_{}", target.as_str())
                };
                timeline_event(
                    &mut ctx,
                    org_id,
                    request_id,
                    &event_type,
                    "worker",
                    Some(target.as_str()),
                    false,
                    json!({
                        "provider_envelope_id": created.envelope_id,
                        "send_attempts": current.send_attempts,
                    }),
                    None,
                )
                .await?;
                core_db::audit::insert(
                    &mut *ctx.tx,
                    &audit_event(
                        org_id,
                        Actor::System,
                        "esign.request_state_changed",
                        ENTITY_REQUEST,
                        &request_id.to_string(),
                        json!({
                            "request_id": request_id,
                            "connection_id": current.connection_id,
                            "provider_key": current.provider_key,
                            "from": "created",
                            "to": target.as_str(),
                            "provider_envelope_id": created.envelope_id,
                        }),
                    ),
                )
                .await?;
                ctx.emit(
                    types::ESIGN_REQUEST_STATE_CHANGED,
                    ENTITY_REQUEST,
                    Some(request_id.to_string().as_str()),
                    &request_changed_event(&row, target.as_str()),
                )
                .await?;
                Ok((ctx, ()))
            })
            .await;
            match persisted {
                Ok(_) => Ok(SendJobOutcome::Done),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        %request_id,
                        "esign send result was not persisted; recording submission_uncertain to prevent a duplicate create"
                    );
                    // The provider accepted the envelope, so this request must
                    // not be released for an automatic second create. Mark it
                    // uncertain (keeping the attempt's claim identity) so a
                    // staff Sync resolves it with the same idempotency key.
                    if let Err(mark_error) =
                        org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                            let _ = esign::mark_request_uncertain(
                                &mut ctx.tx,
                                org_id,
                                request_id,
                                claim_id,
                                Some("persistence_error"),
                                Some("the provider response could not be persisted"),
                            )
                            .await?;
                            Ok((ctx, ()))
                        })
                        .await
                    {
                        tracing::warn!(
                            %mark_error,
                            %request_id,
                            "esign uncertain marker after persistence error failed; the claim stays owned for stale-claim expiry"
                        );
                    }
                    Ok(SendJobOutcome::Done)
                }
            }
        }
        Err(error) if classify_send_failure(&error) == SendFailureClass::Ambiguous => {
            let detail = error_detail(&error);
            let persisted = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                let current = esign::lock_request(&mut ctx.tx, org_id, request_id).await?;
                let Some(row) = esign::mark_request_uncertain(
                    &mut ctx.tx,
                    org_id,
                    request_id,
                    claim_id,
                    Some(error.code()),
                    Some(&detail),
                )
                .await?
                else {
                    return Ok((ctx, ()));
                };
                timeline_event(
                    &mut ctx,
                    org_id,
                    request_id,
                    "submission_uncertain",
                    "worker",
                    Some("submission_uncertain"),
                    false,
                    json!({ "error_code": error.code(), "detail": detail }),
                    None,
                )
                .await?;
                core_db::audit::insert(
                    &mut *ctx.tx,
                    &audit_event(
                        org_id,
                        Actor::System,
                        "esign.request_state_changed",
                        ENTITY_REQUEST,
                        &request_id.to_string(),
                        json!({
                            "request_id": request_id,
                            "connection_id": current.connection_id,
                            "provider_key": current.provider_key,
                            "from": "created",
                            "to": "submission_uncertain",
                            "error_code": error.code(),
                        }),
                    ),
                )
                .await?;
                ctx.emit(
                    types::ESIGN_REQUEST_STATE_CHANGED,
                    ENTITY_REQUEST,
                    Some(request_id.to_string().as_str()),
                    &request_changed_event(&row, "submission_uncertain"),
                )
                .await?;
                Ok((ctx, ()))
            })
            .await;
            // Never turn an ambiguous create into an automatic retry: if the
            // uncertain marker could not be persisted, a later explicit Sync
            // resolves it with the same idempotency key.
            if let Err(persist_error) = persisted {
                tracing::warn!(
                    %persist_error,
                    %request_id,
                    "esign ambiguous send outcome could not be persisted"
                );
            }
            Ok(SendJobOutcome::Done)
        }
        Err(error) if classify_send_failure(&error) == SendFailureClass::Retryable => {
            let detail = error_detail(&error);
            let code = error.code();
            let released = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                let released =
                    esign::release_send_claim(&mut ctx.tx, org_id, request_id, claim_id).await?;
                if released {
                    timeline_event(
                        &mut ctx,
                        org_id,
                        request_id,
                        "send_retryable_failure",
                        "worker",
                        Some("created"),
                        false,
                        json!({ "error_code": code, "detail": detail }),
                        None,
                    )
                    .await?;
                }
                Ok((ctx, released))
            })
            .await?;
            if released {
                Ok(SendJobOutcome::Retry)
            } else {
                // Another attempt owns the claim; this attempt must not
                // schedule a duplicate create.
                Ok(SendJobOutcome::Done)
            }
        }
        Err(error) => {
            mark_send_terminal(
                state,
                org_id,
                request_id,
                claim_id,
                error.code(),
                &error_detail(&error),
            )
            .await?;
            Ok(SendJobOutcome::Done)
        }
    }
}

async fn mark_send_terminal(
    state: &AppState,
    org_id: Uuid,
    request_id: Uuid,
    claim_id: Uuid,
    code: &str,
    detail: &str,
) -> ApiResult<()> {
    org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
        let current = esign::lock_request(&mut ctx.tx, org_id, request_id).await?;
        let Some(row) = esign::mark_request_error(
            &mut ctx.tx,
            org_id,
            request_id,
            claim_id,
            code,
            Some(detail),
        )
        .await?
        else {
            return Ok((ctx, ()));
        };
        timeline_event(
            &mut ctx,
            org_id,
            request_id,
            "error",
            "worker",
            Some("error"),
            false,
            json!({ "error_code": code, "detail": detail }),
            None,
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &audit_event(
                org_id,
                Actor::System,
                "esign.request_state_changed",
                ENTITY_REQUEST,
                &request_id.to_string(),
                json!({
                    "request_id": request_id,
                    "connection_id": current.connection_id,
                    "provider_key": current.provider_key,
                    "from": "created",
                    "to": "error",
                    "error_code": code,
                    "detail": detail,
                }),
            ),
        )
        .await?;
        ctx.emit(
            types::ESIGN_REQUEST_STATE_CHANGED,
            ENTITY_REQUEST,
            Some(request_id.to_string().as_str()),
            &request_changed_event(&row, "error"),
        )
        .await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(())
}

/// Internal reconciliation: fetch provider status for one request and apply it
/// monotonically (same rules as the webhook; audited). Downloads the signed
/// copy when the fetch confirms completion.
pub async fn process_reconcile_request(
    state: &AppState,
    org_id: Uuid,
    request_id: Uuid,
) -> ApiResult<bool> {
    // Handle envelope-less requests before loading the provider plugin: a
    // stale send claim becomes submission_uncertain (never an automatic
    // retry), and other envelope-less rows just advance the fair-selection
    // timestamp so they cannot occupy every batch.
    let handled_without_envelope =
        org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
            let current = esign::get_request(&mut ctx.tx, org_id, request_id).await?;
            if current.provider_envelope_id.is_some() {
                return Ok((ctx, false));
            }
            if current.status == "created" {
                if let Some(row) =
                    esign::expire_stale_send_claim(&mut ctx.tx, org_id, request_id).await?
                {
                    timeline_event(
                        &mut ctx,
                        org_id,
                        request_id,
                        "submission_uncertain",
                        "reconcile",
                        Some("submission_uncertain"),
                        false,
                        json!({
                            "error_code": "send_attempt_abandoned",
                            "detail": "the send attempt ended before a provider result was recorded",
                        }),
                        None,
                    )
                    .await?;
                    core_db::audit::insert(
                        &mut *ctx.tx,
                        &audit_event(
                            org_id,
                            Actor::System,
                            "esign.request_state_changed",
                            ENTITY_REQUEST,
                            &request_id.to_string(),
                            json!({
                                "request_id": request_id,
                                "connection_id": current.connection_id,
                                "provider_key": current.provider_key,
                                "from": "created",
                                "to": "submission_uncertain",
                                "error_code": "send_attempt_abandoned",
                            }),
                        ),
                    )
                    .await?;
                    ctx.emit(
                        types::ESIGN_REQUEST_STATE_CHANGED,
                        ENTITY_REQUEST,
                        Some(request_id.to_string().as_str()),
                        &request_changed_event(&row, "submission_uncertain"),
                    )
                    .await?;
                }
            }
            esign::mark_request_reconciled(&mut ctx.tx, org_id, request_id).await?;
            Ok((ctx, true))
        })
        .await?;
    if handled_without_envelope {
        return Ok(false);
    }
    let (request, _connection, provider) =
        match load_provider_for_request(state, org_id, request_id).await {
            Ok(loaded) => loaded,
            Err(error) => {
                // Advance the fair-selection timestamp so one unavailable
                // plugin cannot pin the same batch on every sweep.
                let _ = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                    esign::mark_request_reconciled(&mut ctx.tx, org_id, request_id).await?;
                    Ok((ctx, ()))
                })
                .await;
                return Err(error);
            }
        };
    let Some(envelope_id) = request.provider_envelope_id.clone() else {
        return Ok(false);
    };
    let fetched = match provider.fetch_status(&envelope_id).await {
        Ok(fetched) => fetched,
        Err(error) => {
            let code = error.code().to_string();
            let detail = error_detail(&error);
            org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
                timeline_event(
                    &mut ctx,
                    org_id,
                    request_id,
                    "reconcile_failed",
                    "reconcile",
                    None,
                    false,
                    json!({ "error_code": code, "detail": detail }),
                    None,
                )
                .await?;
                esign::mark_request_reconciled(&mut ctx.tx, org_id, request_id).await?;
                Ok((ctx, ()))
            })
            .await?;
            // Propagate after recording so the caller counts the failure and
            // reports the unavailable outcome instead of a silent success.
            return Err(error_to_api(error));
        }
    };
    let certificate_expected = provider.capabilities().certificate;
    let needs_finalize = org_tx::with_org_tx(state, org_id, org_id, |mut ctx| async move {
        let current = esign::lock_request(&mut ctx.tx, org_id, request_id).await?;
        let _outcome = apply_provider_observation(
            &mut ctx,
            org_id,
            &current,
            fetched.status,
            &fetched.recipients,
            "reconcile",
            fetched.provider_event_id.as_deref(),
            fetched.detail.as_deref(),
            None,
        )
        .await?;
        let row = esign::get_request(&mut ctx.tx, org_id, request_id).await?;
        let files = esign::list_files(&mut ctx.tx, org_id, request_id).await?;
        let has_pdf = files.iter().any(|file| file.kind == "signed_pdf");
        let has_certificate = files.iter().any(|file| file.kind == "certificate");
        let needs_finalize =
            row.status == "signed" && (!has_pdf || (certificate_expected && !has_certificate));
        esign::mark_request_reconciled(&mut ctx.tx, org_id, request_id).await?;
        Ok((ctx, needs_finalize))
    })
    .await?;
    if needs_finalize {
        // Retry missing files even when this observation did not newly change
        // the status to Signed (for example Dropbox Sign returned 409 while the
        // final PDF was still being prepared).
        if let Err(error) = finalize_signed_copy(state, org_id, request_id, "reconcile").await {
            tracing::warn!(%error, %request_id, "esign signed copy finalize failed after reconcile");
        }
    }
    Ok(true)
}

/// Internal cleanup: delete expired temp upload rows (objects are reclaimed by
/// the object GC sweep once no owner references them). Returns the count.
pub async fn process_temp_cleanup(state: &AppState) -> ApiResult<usize> {
    // Catalog-style deployment sweep over orgs (not org-scoped user data),
    // then each org's deletes run inside its own org transaction.
    let org_ids: Vec<Uuid> = sqlx::query_scalar!(r#"SELECT id FROM orgs"#)
        .fetch_all(&state.pool)
        .await
        .map_err(ApiError::from)?;
    let mut removed = 0usize;
    for org_id in org_ids {
        let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
        if let Err(error) = core_db::set_org(&mut tx, org_id).await {
            tracing::warn!(%org_id, %error, "esign temp cleanup scope failed");
            let _ = tx.rollback().await;
            continue;
        }
        match esign::delete_expired_temp_uploads(&mut tx, org_id, 200).await {
            Ok(rows) => {
                tx.commit().await.map_err(ApiError::from)?;
                removed += rows.len();
            }
            Err(error) => {
                tracing::warn!(%org_id, %error, "esign temp cleanup failed for org");
                let _ = tx.rollback().await;
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_must_be_https_and_trimmed() {
        assert_eq!(
            validate_base_url(Some(" https://api.hellosign.com/v3/ ")).unwrap(),
            Some("https://api.hellosign.com/v3".to_string())
        );
        assert!(validate_base_url(Some("http://api.hellosign.com/v3")).is_err());
        assert!(validate_base_url(Some("https://")).is_err());
        assert!(validate_base_url(Some("https://api.example.com/v1?x=1")).is_err());
        assert!(validate_base_url(Some("https://user:pass@api.example.com/v3")).is_err());
        assert!(validate_base_url(Some("https://api.example.com/v3")).is_ok());
        assert_eq!(validate_base_url(Some("  ")).unwrap(), None);
    }

    #[test]
    fn request_inputs_enforce_unicode_limits_and_roles() {
        let recipients = vec![EsignRecipientInput {
            name: "Ana".into(),
            email: "ana@example.com".into(),
            role: "signer".into(),
            routing_order: 1,
        }];
        assert!(validate_request_inputs(&recipients, "Please sign", "Thanks").is_ok());
        let bad_role = vec![EsignRecipientInput {
            name: "Ana".into(),
            email: "ana@example.com".into(),
            role: "witness".into(),
            routing_order: 1,
        }];
        assert!(validate_request_inputs(&bad_role, "Subject", "").is_err());
        let too_long_subject = "é".repeat(core_esign::MAX_SUBJECT_CHARS + 1);
        assert!(validate_request_inputs(&recipients, &too_long_subject, "").is_err());
        let too_long_message = "🙂".repeat(core_esign::MAX_MESSAGE_CHARS + 1);
        assert!(validate_request_inputs(&recipients, "Subject", &too_long_message).is_err());
    }

    #[test]
    fn secrets_map_rejects_unknown_duplicate_and_control_values() {
        let ok = secrets_map(Some(vec![EsignSecretFieldInput {
            name: "api_key".into(),
            value: "sk_test".into(),
        }]))
        .unwrap();
        assert_eq!(ok.get("api_key").map(String::as_str), Some("sk_test"));
        assert!(secrets_map(Some(vec![
            EsignSecretFieldInput {
                name: "api_key".into(),
                value: "a".into()
            },
            EsignSecretFieldInput {
                name: "api_key".into(),
                value: "b".into()
            }
        ]))
        .is_err());
        assert!(secrets_map(Some(vec![EsignSecretFieldInput {
            name: "api_key".into(),
            value: "line\nbreak".into()
        }]))
        .is_err());
        assert!(secrets_map(Some(vec![EsignSecretFieldInput {
            name: "bad name".into(),
            value: "x".into()
        }]))
        .is_err());
    }

    #[test]
    fn send_failure_classification_never_retries_an_ambiguous_create() {
        let ambiguous = ProviderError::Timeout {
            detail: "gateway timeout".into(),
            ambiguous: true,
        };
        assert_eq!(
            classify_send_failure(&ambiguous),
            SendFailureClass::Ambiguous,
            "an ambiguous timeout is never a retryable create"
        );
        let ambiguous_network = ProviderError::Network {
            detail: "connection reset after send".into(),
            ambiguous: true,
        };
        assert_eq!(
            classify_send_failure(&ambiguous_network),
            SendFailureClass::Ambiguous
        );
        let rate_limited = ProviderError::RateLimited {
            retry_after_secs: Some(5),
        };
        assert_eq!(
            classify_send_failure(&rate_limited),
            SendFailureClass::Retryable
        );
        let unavailable = ProviderError::Unavailable {
            detail: "503".into(),
        };
        assert_eq!(
            classify_send_failure(&unavailable),
            SendFailureClass::Retryable
        );
        let confirmed = ProviderError::Timeout {
            detail: "connect timeout".into(),
            ambiguous: false,
        };
        assert_eq!(
            classify_send_failure(&confirmed),
            SendFailureClass::Retryable,
            "a provider-confirmed pre-send timeout retries with the same key"
        );
        let confirmed_network = ProviderError::Network {
            detail: "connection refused".into(),
            ambiguous: false,
        };
        assert_eq!(
            classify_send_failure(&confirmed_network),
            SendFailureClass::Retryable
        );
        let authentication = ProviderError::Authentication {
            detail: "401".into(),
        };
        assert_eq!(
            classify_send_failure(&authentication),
            SendFailureClass::Terminal
        );
        let rejected = ProviderError::RecipientRejected {
            detail: "bad email".into(),
        };
        assert_eq!(classify_send_failure(&rejected), SendFailureClass::Terminal);
    }

    #[test]
    fn file_kinds_are_a_closed_set() {
        for kind in ["snapshot", "signed_pdf", "certificate"] {
            assert!(valid_file_kind(kind));
        }
        for kind in ["", "original", "../snapshot", "SIGNED_PDF"] {
            assert!(!valid_file_kind(kind));
        }
    }
}
