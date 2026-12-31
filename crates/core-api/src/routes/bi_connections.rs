//! BI export connector admin API (#424).
//!
//! Purpose: org admins configure pull-based BI targets (Metabase, Superset,
//! Power BI, generic HTTP/CSV) pointing at the curated analytics dataset API.
//! Each connection carries a minted, read-only API key (`analytics:read` or
//! `analytics:financial:read`); the raw key is returned exactly once on
//! creation or rotation and is never stored or logged. Connection changes,
//! credential rotation and test actions write audit rows.
//!
//! Non-purpose: no vendor push APIs, no stored vendor secrets. BI tools pull
//! with the scoped credential; `config` accepts only non-secret target
//! settings.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::org_tx;
use crate::routes::api_keys::hash_raw_key;
use crate::routes::ApiGeneration;
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    http::{Extensions, StatusCode},
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::policy::Permission;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum BiTargetKind {
    Metabase,
    Superset,
    PowerBi,
    GenericHttp,
    GenericCsv,
}

impl BiTargetKind {
    pub fn slug(self) -> &'static str {
        match self {
            BiTargetKind::Metabase => "metabase",
            BiTargetKind::Superset => "superset",
            BiTargetKind::PowerBi => "power_bi",
            BiTargetKind::GenericHttp => "generic_http",
            BiTargetKind::GenericCsv => "generic_csv",
        }
    }
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "metabase" => Some(BiTargetKind::Metabase),
            "superset" => Some(BiTargetKind::Superset),
            "power_bi" => Some(BiTargetKind::PowerBi),
            "generic_http" => Some(BiTargetKind::GenericHttp),
            "generic_csv" => Some(BiTargetKind::GenericCsv),
            _ => None,
        }
    }
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateBiConnectionRequest {
    /// Trimmed display name, 1..=120 characters; unique per organization.
    pub label: String,
    pub target_kind: BiTargetKind,
    /// Non-secret target settings. Allowed keys: `base_url`, `workspace`,
    /// `project`, `sync_mode`, `notes` (string values only, <= 500 chars).
    #[serde(default = "empty_object")]
    pub config: Value,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// When true, the minted credential also carries `analytics:financial:read`
    /// and can read financial datasets (explicit admin choice).
    #[serde(default)]
    pub include_financial: bool,
}

fn empty_object() -> Value {
    json!({})
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateBiConnectionRequest {
    pub label: Option<String>,
    pub config: Option<Value>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct RotateBiCredentialRequest {
    /// Optional scope override; omitted keeps the connection's existing scope.
    #[serde(default)]
    pub include_financial: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BiConnectionView {
    pub id: Uuid,
    pub label: String,
    pub target_kind: BiTargetKind,
    pub config: Value,
    pub enabled: bool,
    pub credential_key_id: Option<Uuid>,
    /// Display prefix of the minted API key; never the raw token.
    pub credential_prefix: Option<String>,
    pub credential_scopes: Vec<String>,
    /// False when the linked key is absent or revoked.
    pub credential_active: bool,
    pub created_by: Option<Uuid>,
    #[schema(value_type = String)]
    pub created_at: DateTime<Utc>,
    #[schema(value_type = String)]
    pub updated_at: DateTime<Utc>,
    #[schema(value_type = Option<String>)]
    pub last_tested_at: Option<DateTime<Utc>>,
    pub last_test_ok: Option<bool>,
    pub last_test_detail: Option<Value>,
}

impl From<core_db::bi_connections::BiConnectionRow> for BiConnectionView {
    fn from(row: core_db::bi_connections::BiConnectionRow) -> Self {
        let active = row.credential_key_id.is_some()
            && row.credential_prefix.is_some()
            && row.credential_revoked_at.is_none();
        Self {
            id: row.id,
            label: row.label,
            target_kind: BiTargetKind::parse(&row.target_kind).unwrap_or(BiTargetKind::GenericHttp),
            config: row.config,
            enabled: row.enabled,
            credential_key_id: row.credential_key_id,
            credential_prefix: row.credential_prefix,
            credential_scopes: row.credential_scopes,
            credential_active: active,
            created_by: row.created_by,
            created_at: row.created_at,
            updated_at: row.updated_at,
            last_tested_at: row.last_tested_at,
            last_test_ok: row.last_test_ok,
            last_test_detail: row.last_test_detail,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BiConnectionList {
    pub connections: Vec<BiConnectionView>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BiConnectionCreatedResponse {
    #[serde(flatten)]
    pub connection: BiConnectionView,
    /// Raw bearer material, shown once at create/rotation and never stored.
    pub raw_key: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BiTestCheck {
    pub name: String,
    pub passed: bool,
    pub detail: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BiConnectionTestResult {
    pub ok: bool,
    pub checks: Vec<BiTestCheck>,
    #[schema(value_type = String)]
    pub tested_at: DateTime<Utc>,
}

fn require_admin(principal: &core_domain::entities::Principal) -> ApiResult<()> {
    require_permission(principal, Permission::ManageApiKeys)
}

fn validate_label(raw: &str) -> ApiResult<String> {
    let label = raw.trim();
    if label.is_empty() || label.chars().count() > 120 {
        return Err(ApiError::Validation(
            "label must be 1..=120 characters".into(),
        ));
    }
    Ok(label.to_string())
}

fn validate_config(raw: &Value) -> ApiResult<Value> {
    let obj = raw
        .as_object()
        .ok_or_else(|| ApiError::Validation("config must be a JSON object".into()))?;
    const ALLOWED: &[&str] = &["base_url", "workspace", "project", "sync_mode", "notes"];
    for (key, value) in obj {
        if !ALLOWED.contains(&key.as_str()) {
            return Err(ApiError::Validation(format!(
                "config key {key:?} is not allowed; allowed keys: {}",
                ALLOWED.join(", ")
            )));
        }
        let Some(text) = value.as_str() else {
            return Err(ApiError::Validation(format!(
                "config value for {key:?} must be a string"
            )));
        };
        if text.chars().count() > 500 {
            return Err(ApiError::Validation(format!(
                "config value for {key:?} must be <= 500 characters"
            )));
        }
        if key == "base_url" && !(text.starts_with("https://") || text.starts_with("http://")) {
            return Err(ApiError::Validation(
                "config.base_url must start with http:// or https://".into(),
            ));
        }
    }
    Ok(Value::Object(obj.clone()))
}

fn scopes_for(include_financial: bool) -> Vec<String> {
    if include_financial {
        vec![
            "analytics:read".to_string(),
            "analytics:financial:read".to_string(),
        ]
    } else {
        vec!["analytics:read".to_string()]
    }
}

fn key_name(label: &str) -> String {
    format!("BI: {label}").chars().take(120).collect()
}

fn mint_key_material() -> (String, String) {
    let raw = format!("mrl_{}", Uuid::now_v7().simple());
    let prefix = raw[..12].to_string();
    (raw, prefix)
}

/// GET /api/bi-connections — list configured BI targets without secrets.
#[utoipa::path(
    operation_id = "bi_connections_list",
    get,
    path = "/api/bi-connections",
    tag = "reports",
    security(("bearer" = [])),
    responses((status = 200, body = BiConnectionList), (status = 403, description = "missing manage_api_keys"))
)]
pub async fn list(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<BiConnectionList>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_admin(&authed.principal)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, user_id)
        .await
        .map_err(ApiError::from)?;
    let rows = core_db::bi_connections::list(&mut tx, org_id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(BiConnectionList {
        connections: rows.into_iter().map(BiConnectionView::from).collect(),
    }))
}

/// POST /api/bi-connections — create a BI target and mint its read-only key.
#[utoipa::path(
    operation_id = "bi_connections_create",
    post,
    path = "/api/bi-connections",
    tag = "reports",
    security(("bearer" = [])),
    request_body = CreateBiConnectionRequest,
    responses(
        (status = 201, body = BiConnectionCreatedResponse),
        (status = 403, description = "missing manage_api_keys"),
        (status = 409, description = "label already exists"),
        (status = 422, description = "invalid label or config")
    )
)]
pub async fn create(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<CreateBiConnectionRequest>,
) -> ApiResult<(StatusCode, Json<BiConnectionCreatedResponse>)> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_admin(&authed.principal)?;
    let label = validate_label(&req.label)?;
    let config = validate_config(&req.config)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let scopes = scopes_for(req.include_financial);
    let (raw_key, prefix) = mint_key_material();
    let key_id = Uuid::now_v7();
    let connection_id = Uuid::now_v7();
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    core_db::webhooks::insert_api_key(
        &mut *tx.tx,
        key_id,
        org_id,
        &key_name(&label),
        &hash_raw_key(&state, &raw_key),
        &prefix,
        &scopes,
        user_id,
        None,
    )
    .await?;
    let row = core_db::bi_connections::insert(
        &mut tx.tx,
        &core_db::bi_connections::NewBiConnection {
            id: connection_id,
            org_id,
            label: label.clone(),
            target_kind: req.target_kind.slug().to_string(),
            config,
            enabled: req.enabled,
            credential_scopes: scopes.clone(),
            credential_key_id: key_id,
            created_by: user_id,
        },
    )
    .await?;
    audit(
        &mut tx.tx,
        org_id,
        user_id,
        "bi_connection.created",
        connection_id,
        json!({
            "label": label,
            "target_kind": req.target_kind.slug(),
            "credential_prefix": prefix,
            "credential_scopes": scopes,
        }),
    )
    .await?;
    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(BiConnectionCreatedResponse {
            connection: BiConnectionView::from(row),
            raw_key,
        }),
    ))
}

/// PATCH /api/bi-connections/{id} — update label, config or enabled state.
#[utoipa::path(
    operation_id = "bi_connections_update",
    patch,
    path = "/api/bi-connections/{id}",
    tag = "reports",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdateBiConnectionRequest,
    responses(
        (status = 200, body = BiConnectionView),
        (status = 404, description = "connection not visible in scope"),
        (status = 422, description = "invalid label or config")
    )
)]
pub async fn update(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateBiConnectionRequest>,
) -> ApiResult<Json<BiConnectionView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_admin(&authed.principal)?;
    let label = match req.label.as_deref() {
        Some(raw) => Some(validate_label(raw)?),
        None => None,
    };
    let config = match req.config.as_ref() {
        Some(raw) => Some(validate_config(raw)?),
        None => None,
    };
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let before = core_db::bi_connections::get(&mut tx.tx, org_id, id).await?;
    let row = core_db::bi_connections::update(
        &mut tx.tx,
        org_id,
        id,
        label.as_deref(),
        config.as_ref(),
        req.enabled,
    )
    .await?;
    audit(
        &mut tx.tx,
        org_id,
        user_id,
        "bi_connection.updated",
        id,
        json!({
            "before": { "label": before.label, "enabled": before.enabled },
            "after": { "label": row.label, "enabled": row.enabled },
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(BiConnectionView::from(row)))
}

fn test_checks(row: &core_db::bi_connections::BiConnectionRow) -> Vec<BiTestCheck> {
    let has_key = row.credential_key_id.is_some();
    let active = has_key && row.credential_revoked_at.is_none();
    let has_scope = row.credential_scopes.iter().any(|s| s == "analytics:read");
    let config_ok = row.config.is_object();
    vec![
        BiTestCheck {
            name: "connection_enabled".into(),
            passed: row.enabled,
            detail: (!row.enabled).then(|| "the connection is disabled".into()),
        },
        BiTestCheck {
            name: "credential_present".into(),
            passed: has_key,
            detail: row.credential_prefix.clone().map(|p| format!("prefix {p}")),
        },
        BiTestCheck {
            name: "credential_active".into(),
            passed: active,
            detail: (!active).then(|| "the linked API key is missing or revoked".into()),
        },
        BiTestCheck {
            name: "analytics_scope".into(),
            passed: has_scope,
            detail: (!has_scope).then(|| "credential lacks analytics:read".into()),
        },
        BiTestCheck {
            name: "dataset_feed".into(),
            passed: config_ok,
            detail: Some("/api/v1/analytics/datasets is the pull endpoint".into()),
        },
    ]
}

/// POST /api/bi-connections/{id}/test — non-destructive configuration and
/// credential check; records the typed result and audits the test.
#[utoipa::path(
    operation_id = "bi_connections_test",
    post,
    path = "/api/bi-connections/{id}/test",
    tag = "reports",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = BiConnectionTestResult),
        (status = 404, description = "connection not visible in scope")
    )
)]
pub async fn test_connection(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<BiConnectionTestResult>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_admin(&authed.principal)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let row = core_db::bi_connections::get(&mut tx.tx, org_id, id).await?;
    let checks = test_checks(&row);
    let ok = checks.iter().all(|c| c.passed);
    let detail = serde_json::to_value(&checks).unwrap_or(Value::Null);
    let updated =
        core_db::bi_connections::set_test_result(&mut tx.tx, org_id, id, ok, &detail).await?;
    audit(
        &mut tx.tx,
        org_id,
        user_id,
        "bi_connection.tested",
        id,
        json!({ "ok": ok, "checks": checks }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(BiConnectionTestResult {
        ok,
        checks,
        tested_at: updated.last_tested_at.unwrap_or_else(Utc::now),
    }))
}

/// POST /api/bi-connections/{id}/credential — rotate the read-only key.
#[utoipa::path(
    operation_id = "bi_connections_rotate_credential",
    post,
    path = "/api/bi-connections/{id}/credential",
    tag = "reports",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = RotateBiCredentialRequest,
    responses(
        (status = 200, body = BiConnectionCreatedResponse),
        (status = 404, description = "connection not visible in scope")
    )
)]
pub async fn rotate_credential(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    body: Option<Json<RotateBiCredentialRequest>>,
) -> ApiResult<Json<BiConnectionCreatedResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_admin(&authed.principal)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    // Lock before reading the credential id so a concurrent rotation or delete
    // serializes on this connection row and cannot revoke a stale key.
    let before = core_db::bi_connections::get_for_update(&mut tx.tx, org_id, id).await?;
    let scopes = match body.as_ref().and_then(|b| b.include_financial) {
        Some(include) => scopes_for(include),
        None if before.credential_scopes.is_empty() => scopes_for(false),
        None => before.credential_scopes.clone(),
    };
    let (raw_key, prefix) = mint_key_material();
    let key_id = Uuid::now_v7();
    core_db::webhooks::insert_api_key(
        &mut *tx.tx,
        key_id,
        org_id,
        &key_name(&before.label),
        &hash_raw_key(&state, &raw_key),
        &prefix,
        &scopes,
        user_id,
        None,
    )
    .await?;
    if let Some(old_id) = before.credential_key_id {
        if old_id != key_id {
            match core_db::webhooks::revoke_api_key(&mut *tx.tx, org_id, old_id).await {
                Ok(()) | Err(core_db::DbError::NotFound) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    let row =
        core_db::bi_connections::set_credential(&mut tx.tx, org_id, id, key_id, &scopes).await?;
    audit(
        &mut tx.tx,
        org_id,
        user_id,
        "bi_connection.credential_rotated",
        id,
        json!({
            "old_prefix": before.credential_prefix,
            "new_prefix": prefix,
            "credential_scopes": scopes,
        }),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(BiConnectionCreatedResponse {
        connection: BiConnectionView::from(row),
        raw_key,
    }))
}

/// DELETE /api/bi-connections/{id} — remove the connection and revoke its key.
#[utoipa::path(
    operation_id = "bi_connections_delete",
    delete,
    path = "/api/bi-connections/{id}",
    tag = "reports",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 204, description = "deleted"),
        (status = 404, description = "connection not visible in scope")
    )
)]
pub async fn remove(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_admin(&authed.principal)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let before = core_db::bi_connections::get_for_update(&mut tx.tx, org_id, id).await?;
    core_db::bi_connections::delete(&mut tx.tx, org_id, id).await?;
    if let Some(key_id) = before.credential_key_id {
        match core_db::webhooks::revoke_api_key(&mut *tx.tx, org_id, key_id).await {
            Ok(()) | Err(core_db::DbError::NotFound) => {}
            Err(error) => return Err(error.into()),
        }
    }
    audit(
        &mut tx.tx,
        org_id,
        user_id,
        "bi_connection.deleted",
        id,
        json!({ "label": before.label, "target_kind": before.target_kind }),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn audit(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    user_id: Uuid,
    action: &str,
    connection_id: Uuid,
    detail: Value,
) -> ApiResult<()> {
    core_db::audit::insert(
        &mut *conn,
        &AuditEvent {
            id: Uuid::now_v7(),
            org_id,
            actor: Actor::Human(user_id),
            action: action.to_string(),
            entity_type: Some("bi_connection".into()),
            entity_id: Some(connection_id.to_string()),
            detail,
            ip: None,
            occurred_at: Utc::now(),
        },
    )
    .await?;
    Ok(())
}

/// BI connection admin slice of `/api`.
pub fn routes(gen: ApiGeneration) -> Router<AppState> {
    let base = gen.base();
    Router::new()
        .route(&format!("{base}/bi-connections"), get(list).post(create))
        .route(
            &format!("{base}/bi-connections/{{id}}"),
            axum::routing::patch(update).delete(remove),
        )
        .route(
            &format!("{base}/bi-connections/{{id}}/test"),
            post(test_connection),
        )
        .route(
            &format!("{base}/bi-connections/{{id}}/credential"),
            post(rotate_credential),
        )
}
