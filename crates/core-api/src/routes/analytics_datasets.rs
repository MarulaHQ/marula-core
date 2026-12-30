//! BI analytics dataset API (#424).
//!
//! Purpose: an admin-scoped/read-only machine surface over the #423 curated
//! marts — list datasets, inspect one schema, and page/export registered rows
//! as JSON, CSV or NDJSON. Identifiers come only from the static
//! `core_reports` catalog; values bind as SQL parameters; unknown dataset,
//! column, filter or cursor fails closed with a typed validation/not-found
//! error.
//!
//! Auth: interactive callers need `reporting:view`, machine keys reach
//! `/api/analytics` with `analytics:read` / `analytics:financial:read`.
//! Financial datasets still run the financial gate in the handler, so a key
//! holding only `analytics:read` receives a typed 403 for them.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::routes::analytics_common::restricted_client_ids;
use crate::routes::report_defs::{gate_allowed_permissions, require_view_gate};
use crate::routes::ApiGeneration;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{header, Extensions, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine as _;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::policy::{Action, Module, Permission};
use core_reports::manifest::{Dataset, DatasetManifest};
use core_reports::{lookup_column, ValueType, ViewId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::{postgres::PgRow, Postgres, Row, Transaction};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct DatasetDataQuery {
    /// Inclusive lower bound on the dataset's documented time anchor.
    pub from: Option<NaiveDate>,
    /// Inclusive upper bound on the dataset's documented time anchor.
    pub to: Option<NaiveDate>,
    /// Opaque keyset cursor from the previous page's `next_cursor`.
    pub cursor: Option<String>,
    /// Page size, 1..=500 (default 100).
    pub limit: Option<i64>,
    /// `json` (default), `csv` or `ndjson`.
    pub format: Option<String>,
    /// Comma-separated subset of the dataset columns to return; unknown names refuse.
    pub columns: Option<String>,
    /// JSON object of equality filters on filterable columns, e.g. `{"client_id":"<uuid>"}`.
    pub filters: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DatasetDataResponse {
    pub dataset: String,
    pub view: String,
    pub columns: Vec<String>,
    pub rows: Vec<Value>,
    pub row_count: i64,
    pub total_rows: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// SHA-256 over the canonical JSON array of this page's rows.
    pub page_sha256: String,
}

#[derive(Debug)]
enum DbBind {
    Uuid(Uuid),
    Text(String),
    Date(NaiveDate),
    Timestamp(DateTime<Utc>),
    Bool(bool),
    Int(i32),
    BigInt(i64),
    UuidList(Vec<Uuid>),
}

async fn fetch_rows(
    tx: &mut Transaction<'_, Postgres>,
    sql: &str,
    binds: &[DbBind],
) -> Result<Vec<PgRow>, sqlx::Error> {
    let mut q = sqlx::query(sql);
    for bind in binds {
        q = match bind {
            DbBind::Uuid(v) => q.bind(*v),
            DbBind::Text(v) => q.bind(v.as_str()),
            DbBind::Date(v) => q.bind(*v),
            DbBind::Timestamp(v) => q.bind(*v),
            DbBind::Bool(v) => q.bind(*v),
            DbBind::Int(v) => q.bind(*v),
            DbBind::BigInt(v) => q.bind(*v),
            DbBind::UuidList(v) => q.bind(v),
        };
    }
    q.fetch_all(&mut **tx).await
}

fn require_reporting_view(principal: &core_domain::entities::Principal) -> ApiResult<()> {
    require_permission(
        principal,
        Permission::Matrix {
            module: Module::Reporting,
            action: Action::View,
        },
    )
}

/// A BI connection's linked API key is only usable while the connection is
/// enabled. The key still authenticates in the middleware (so revocation stays
/// a key concern); here the connection's own enabled switch refuses the feed.
async fn require_enabled_bi_credential(
    state: &AppState,
    authed: &crate::auth::AuthedUser,
) -> ApiResult<()> {
    if !authed.via_api_key {
        return Ok(());
    }
    let org_id = authed.principal.user.org_id;
    let key_id = authed.principal.user.id;
    let mut tx = state.reporting.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, org_id)
        .await
        .map_err(ApiError::from)?;
    let disabled = core_db::bi_connections::credential_disabled(&mut tx, org_id, key_id)
        .await
        .map_err(ApiError::from)?;
    tx.rollback().await.map_err(ApiError::from)?;
    if disabled {
        return Err(ApiError::Forbidden("BI connection is disabled".into()));
    }
    Ok(())
}

fn visible_dataset(view: ViewId, principal: &core_domain::entities::Principal) -> bool {
    gate_allowed_permissions(&principal.permissions, view)
}

fn manifest_for(principal: &core_domain::entities::Principal) -> DatasetManifest {
    let mut manifest = core_reports::dataset_manifest();
    manifest
        .datasets
        .retain(|d| visible_dataset(d.view, principal));
    manifest
}

/// GET /api/analytics/datasets — the dataset manifest filtered to the
/// caller's gates.
#[utoipa::path(
    operation_id = "analytics_datasets_list",
    get,
    path = "/api/analytics/datasets",
    tag = "reports",
    security(("bearer" = [])),
    responses((status = 200, body = DatasetManifest), (status = 403, description = "missing reporting view"))
)]
pub async fn list(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<DatasetManifest>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    require_enabled_bi_credential(&state, &authed).await?;
    Ok(Json(manifest_for(&authed.principal)))
}

/// GET /api/analytics/datasets/{view} — one dataset schema and metadata.
#[utoipa::path(
    operation_id = "analytics_dataset_schema",
    get,
    path = "/api/analytics/datasets/{view}",
    tag = "reports",
    security(("bearer" = [])),
    params(("view" = String, Path)),
    responses(
        (status = 200, body = Dataset),
        (status = 403, description = "dataset gate not held"),
        (status = 404, description = "unknown dataset")
    )
)]
pub async fn schema(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(slug): Path<String>,
) -> ApiResult<Json<Dataset>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    require_enabled_bi_credential(&state, &authed).await?;
    let view = ViewId::parse(&slug).ok_or(ApiError::NotFound)?;
    require_view_gate(&authed.principal, view)?;
    let manifest = core_reports::dataset_manifest();
    let dataset = manifest
        .datasets
        .into_iter()
        .find(|d| d.view == view)
        .ok_or(ApiError::NotFound)?;
    Ok(Json(dataset))
}

fn scalar_string(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn parse_timestamp_filter(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S")
        .ok()
        .map(|n| n.and_utc())
}

fn filter_cast(ty: ValueType) -> Option<&'static str> {
    match ty {
        ValueType::Uuid => Some("uuid"),
        ValueType::Text => Some("text"),
        ValueType::Timestamp => Some("timestamptz"),
        ValueType::Date => Some("date"),
        ValueType::Int => Some("integer"),
        ValueType::BigInt => Some("bigint"),
        ValueType::Bool => Some("boolean"),
        ValueType::Numeric => None,
    }
}

/// Non-null SQL literal of the column's type used only inside the keyset
/// order/comparison expressions. Nullable catalog primary-key columns (client,
/// contract, work type or service type on the daily marts) keep their NULL
/// rows distinct from real values because `(col IS NULL)` is part of the same
/// tuple; the fallback value is never compared across those flags.
fn pk_sentinel_literal(ty: ValueType) -> Option<&'static str> {
    match ty {
        ValueType::Uuid => Some("'00000000-0000-0000-0000-000000000000'::uuid"),
        ValueType::Text => Some("''::text"),
        ValueType::Timestamp => Some("'0001-01-01T00:00:00Z'::timestamptz"),
        ValueType::Date => Some("'0001-01-01'::date"),
        ValueType::Int => Some("0::integer"),
        ValueType::BigInt => Some("0::bigint"),
        ValueType::Bool => Some("false::boolean"),
        ValueType::Numeric => None,
    }
}

fn cursor_null_bind(ty: ValueType) -> Option<DbBind> {
    match ty {
        ValueType::Uuid => Some(DbBind::Uuid(Uuid::nil())),
        ValueType::Text => Some(DbBind::Text(String::new())),
        ValueType::Timestamp => Some(DbBind::Timestamp(
            DateTime::parse_from_rfc3339("0001-01-01T00:00:00Z")
                .ok()?
                .with_timezone(&Utc),
        )),
        ValueType::Date => Some(DbBind::Date(NaiveDate::from_ymd_opt(1, 1, 1)?)),
        ValueType::Int => Some(DbBind::Int(0)),
        ValueType::BigInt => Some(DbBind::BigInt(0)),
        ValueType::Bool => Some(DbBind::Bool(false)),
        ValueType::Numeric => None,
    }
}

fn bind_for_filter(ty: ValueType, raw: &str) -> ApiResult<DbBind> {
    match ty {
        ValueType::Uuid => Uuid::parse_str(raw.trim())
            .map(DbBind::Uuid)
            .map_err(|_| ApiError::Validation(format!("filter value {raw:?} is not a uuid"))),
        ValueType::Date => NaiveDate::parse_from_str(raw.trim(), "%Y-%m-%d")
            .map(DbBind::Date)
            .map_err(|_| ApiError::Validation(format!("filter value {raw:?} is not a date"))),
        ValueType::Timestamp => parse_timestamp_filter(raw.trim())
            .map(DbBind::Timestamp)
            .ok_or_else(|| {
                ApiError::Validation(format!("filter value {raw:?} is not a timestamp"))
            }),
        ValueType::Int => {
            raw.trim().parse::<i32>().map(DbBind::Int).map_err(|_| {
                ApiError::Validation(format!("filter value {raw:?} is not an integer"))
            })
        }
        ValueType::BigInt => {
            raw.trim().parse::<i64>().map(DbBind::BigInt).map_err(|_| {
                ApiError::Validation(format!("filter value {raw:?} is not an integer"))
            })
        }
        ValueType::Bool => match raw.trim() {
            "true" => Ok(DbBind::Bool(true)),
            "false" => Ok(DbBind::Bool(false)),
            _ => Err(ApiError::Validation(format!(
                "filter value {raw:?} is not a boolean"
            ))),
        },
        ValueType::Text => Ok(DbBind::Text(raw.to_string())),
        ValueType::Numeric => Err(ApiError::Validation(
            "numeric columns are not equality-filterable".into(),
        )),
    }
}

fn decode_column(row: &PgRow, name: &str, ty: ValueType) -> Value {
    macro_rules! opt {
        ($t:ty) => {
            row.try_get::<Option<$t>, _>(name)
                .ok()
                .flatten()
                .map(|v| serde_json::to_value(v).unwrap_or(Value::Null))
                .unwrap_or(Value::Null)
        };
    }
    match ty {
        ValueType::Uuid => opt!(Uuid),
        ValueType::Text | ValueType::Numeric => opt!(String),
        ValueType::Timestamp => row
            .try_get::<Option<DateTime<Utc>>, _>(name)
            .ok()
            .flatten()
            .map(|v| Value::String(v.to_rfc3339()))
            .unwrap_or(Value::Null),
        ValueType::Date => row
            .try_get::<Option<NaiveDate>, _>(name)
            .ok()
            .flatten()
            .map(|v| Value::String(v.format("%Y-%m-%d").to_string()))
            .unwrap_or(Value::Null),
        ValueType::Int => row
            .try_get::<Option<i32>, _>(name)
            .ok()
            .flatten()
            .map(|v| Value::Number(v.into()))
            .unwrap_or(Value::Null),
        ValueType::BigInt => row
            .try_get::<Option<i64>, _>(name)
            .ok()
            .flatten()
            .map(|v| Value::Number(v.into()))
            .unwrap_or(Value::Null),
        ValueType::Bool => opt!(bool),
    }
}

fn encode_cursor(values: &[Value]) -> String {
    let bytes = serde_json::to_vec(values).unwrap_or_else(|_| b"[]".to_vec());
    B64.encode(bytes)
}

fn decode_cursor(raw: &str, expected: usize) -> ApiResult<Vec<Value>> {
    let bytes = B64
        .decode(raw)
        .map_err(|_| ApiError::Validation("invalid cursor".into()))?;
    let parsed: Value = serde_json::from_slice(&bytes)
        .map_err(|_| ApiError::Validation("invalid cursor".into()))?;
    let arr = parsed
        .as_array()
        .ok_or_else(|| ApiError::Validation("invalid cursor".into()))?;
    if arr.len() != expected {
        return Err(ApiError::Validation("invalid cursor".into()));
    }
    Ok(arr.clone())
}

fn row_map(row: &PgRow, view: ViewId) -> Map<String, Value> {
    let mut out = Map::new();
    for col in view.columns() {
        out.insert(
            col.name.to_string(),
            decode_column(row, col.name, col.value_type),
        );
    }
    out
}

async fn audit_dataset_read(
    state: &AppState,
    authed: &crate::auth::AuthedUser,
    view: ViewId,
    format: &str,
    row_count: i64,
    total_rows: i64,
) -> ApiResult<()> {
    let org_id = authed.principal.user.org_id;
    let actor = if authed.via_api_key {
        Actor::Import(format!("api-key:{}", authed.principal.user.id))
    } else {
        Actor::Human(authed.principal.user.id)
    };
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, org_id)
        .await
        .map_err(ApiError::from)?;
    let event = AuditEvent {
        id: Uuid::now_v7(),
        org_id,
        actor,
        action: "analytics.dataset_read".into(),
        entity_type: Some("analytics_dataset".into()),
        entity_id: Some(view.slug().to_string()),
        detail: serde_json::json!({
            "dataset": view.slug(),
            "format": format,
            "row_count": row_count,
            "total_rows": total_rows,
        }),
        ip: None,
        occurred_at: Utc::now(),
    };
    core_db::audit::insert(&mut *tx, &event).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(())
}

fn header_string(headers: &mut HeaderMap, name: &'static str, value: String) {
    if let Ok(v) = HeaderValue::from_str(&value) {
        headers.insert(name, v);
    }
}

/// Predicate excluding restricted clients for the dataset's effective client
/// relationship. SLA outcomes carry no client column, so the ticket join
/// resolves it; time entries resolve project-phase clients too (a project
/// entry's own client_id is NULL while its client_name is the project client).
fn client_exclusion_predicate(view: ViewId, bind_index: usize) -> Option<String> {
    match view {
        ViewId::SlaOutcomes => Some(format!(
            r#"NOT EXISTS (SELECT 1 FROM ops.v1_tickets t WHERE t.org_id = d."org_id"
               AND t.id = d."ticket_id" AND t.client_id = ANY(${bind_index}::uuid[]))"#
        )),
        ViewId::TimeEntries => Some(format!(
            r#"((d."client_id" IS NOT NULL AND NOT (d."client_id" = ANY(${bind_index}::uuid[])))
               OR (d."client_id" IS NULL AND NOT EXISTS (SELECT 1 FROM ops.v1_profitability_cost_facts cf
                   WHERE cf.org_id = d."org_id" AND cf.fact_kind = 'labour' AND cf.fact_id = d."id"
                     AND cf.client_id = ANY(${bind_index}::uuid[]))))"#
        )),
        _ if view.columns().iter().any(|c| c.name == "client_id") => Some(format!(
            "((d.\"client_id\" IS NULL) OR NOT (d.\"client_id\" = ANY(${bind_index}::uuid[])))"
        )),
        _ => None,
    }
}

/// GET /api/analytics/datasets/{view}/data — paged rows/export for one
/// registered dataset.
#[utoipa::path(
    operation_id = "analytics_dataset_data",
    get,
    path = "/api/analytics/datasets/{view}/data",
    tag = "reports",
    security(("bearer" = [])),
    params(("view" = String, Path), DatasetDataQuery),
    responses(
        (status = 200, description = "JSON page, or CSV/NDJSON stream with page metadata headers", content(
            (DatasetDataResponse = "application/json"),
            (String = "text/csv"),
            (String = "application/x-ndjson"),
        )),
        (status = 403, description = "dataset gate not held"),
        (status = 404, description = "unknown dataset"),
        (status = 422, description = "unknown column/filter, invalid cursor or format")
    )
)]
pub async fn data(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(slug): Path<String>,
    Query(q): Query<DatasetDataQuery>,
) -> ApiResult<Response> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_reporting_view(&authed.principal)?;
    let view = ViewId::parse(&slug).ok_or(ApiError::NotFound)?;
    require_view_gate(&authed.principal, view)?;
    require_enabled_bi_credential(&state, &authed).await?;
    let pk = view.primary_key();
    if pk.is_empty() {
        return Err(ApiError::Validation(format!(
            "dataset {} has no stable primary key; paged export is unavailable",
            view.slug()
        )));
    }
    let format = match q.format.as_deref().unwrap_or("json") {
        "json" => "json",
        "csv" => "csv",
        "ndjson" => "ndjson",
        other => {
            return Err(ApiError::Validation(format!(
                "unknown format {other:?}; expected json, csv or ndjson"
            )))
        }
    };
    let raw_limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if raw_limit <= 0 {
        return Err(ApiError::Validation("limit must be positive".into()));
    }
    let limit = raw_limit.min(MAX_LIMIT);

    let all_columns: Vec<&'static str> = view.columns().iter().map(|c| c.name).collect();
    let requested: Vec<String> = match q.columns.as_deref() {
        None => all_columns.iter().map(|c| (*c).to_string()).collect(),
        Some(raw) => {
            if raw.trim().is_empty() {
                return Err(ApiError::Validation(
                    "columns must name at least one column".into(),
                ));
            }
            let mut out = Vec::new();
            for name in raw.split(',') {
                let name = name.trim();
                if name.is_empty() {
                    return Err(ApiError::Validation("empty column name in columns".into()));
                }
                if lookup_column(view, name).is_none() {
                    return Err(ApiError::Validation(format!(
                        "unknown column {name:?} on dataset {}",
                        view.slug()
                    )));
                }
                if !out.iter().any(|existing: &String| existing == name) {
                    out.push(name.to_string());
                }
            }
            if out.is_empty() {
                return Err(ApiError::Validation(
                    "columns must name at least one column".into(),
                ));
            }
            out
        }
    };

    let mut where_parts: Vec<String> = Vec::new();
    let mut filter_binds: Vec<DbBind> = Vec::new();
    if q.from.is_some() || q.to.is_some() {
        let anchor = view.time_anchor().ok_or_else(|| {
            ApiError::Validation(format!(
                "dataset {} has no documented time anchor for from/to",
                view.slug()
            ))
        })?;
        let (col, ty) = anchor;
        if let Some(from) = q.from {
            let n = filter_binds.len() + 1;
            match ty {
                ValueType::Date => {
                    where_parts.push(format!("(d.\"{col}\") >= ${n}::date"));
                    filter_binds.push(DbBind::Date(from));
                }
                ValueType::Timestamp => {
                    where_parts.push(format!(
                        "(d.\"{col}\") >= (${n}::date::timestamp AT TIME ZONE 'UTC')"
                    ));
                    filter_binds.push(DbBind::Date(from));
                }
                _ => {
                    return Err(ApiError::Validation(
                        "dataset time anchor is not date/timestamp".into(),
                    ))
                }
            }
        }
        if let Some(to) = q.to {
            let n = filter_binds.len() + 1;
            match ty {
                ValueType::Date => {
                    where_parts.push(format!("(d.\"{col}\") <= ${n}::date"));
                    filter_binds.push(DbBind::Date(to));
                }
                ValueType::Timestamp => {
                    where_parts.push(format!(
                        "(d.\"{col}\") < (((${n}::date) + 1)::timestamp AT TIME ZONE 'UTC')"
                    ));
                    filter_binds.push(DbBind::Date(to));
                }
                _ => {
                    return Err(ApiError::Validation(
                        "dataset time anchor is not date/timestamp".into(),
                    ))
                }
            }
        }
    }

    if let Some(raw_filters) = q.filters.as_deref() {
        let parsed: Value = serde_json::from_str(raw_filters)
            .map_err(|_| ApiError::Validation("filters must be a JSON object".into()))?;
        let obj = parsed
            .as_object()
            .ok_or_else(|| ApiError::Validation("filters must be a JSON object".into()))?;
        for (name, value) in obj {
            let col = core_reports::resolve_filter_column(view, name).map_err(|_| {
                ApiError::Validation(format!(
                    "unknown or unfilterable column {name:?} on dataset {}",
                    view.slug()
                ))
            })?;
            let Some(cast) = filter_cast(col.value_type) else {
                return Err(ApiError::Validation(format!(
                    "column {name:?} is not equality-filterable"
                )));
            };
            let Some(raw) = scalar_string(value) else {
                return Err(ApiError::Validation(format!(
                    "filter value for {name:?} must be a string, number or boolean"
                )));
            };
            let bind = bind_for_filter(col.value_type, &raw)?;
            let n = filter_binds.len() + 1;
            where_parts.push(format!("(d.\"{name}\") = ${n}::{cast}"));
            filter_binds.push(bind);
        }
    }

    // Interactive non-managers keep the report builder's personal row scope:
    // a view with a personal dimension is narrowed to the caller's own rows.
    // Machine exports stay org-wide (they are authorized as a service key).
    if !authed.via_api_key && !authed.principal.is_owner_or_admin() {
        if let Some(dim) = view.personal_dim() {
            let n = filter_binds.len() + 1;
            where_parts.push(format!("(d.\"{dim}\" = ${n}::uuid)"));
            filter_binds.push(DbBind::Uuid(authed.principal.user.id));
        }
    }

    let excluded =
        restricted_client_ids(&state, org_id_for_view(&view, &authed), &authed.principal).await?;
    if !excluded.is_empty() {
        if let Some(predicate) = client_exclusion_predicate(view, filter_binds.len() + 1) {
            where_parts.push(predicate);
            filter_binds.push(DbBind::UuidList(excluded));
        }
    }

    let filter_binds_len = filter_binds.len();
    let filter_where = if where_parts.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", where_parts.join(" AND "))
    };

    let mut order_parts: Vec<String> = Vec::new();
    for name in pk {
        let col = lookup_column(view, name).ok_or_else(|| {
            ApiError::Validation("dataset primary key is not in the catalog".into())
        })?;
        let sentinel = pk_sentinel_literal(col.value_type).ok_or_else(|| {
            ApiError::Validation("dataset primary key type cannot be cursor-encoded".into())
        })?;
        order_parts.push(format!("(d.\"{name}\" IS NULL) ASC"));
        order_parts.push(format!("COALESCE(d.\"{name}\", {sentinel}) ASC"));
    }
    let order_by = order_parts.join(", ");

    let mut cursor_parts: Vec<String> = Vec::new();
    if let Some(raw) = q.cursor.as_deref() {
        let values = decode_cursor(raw, pk.len())?;
        let mut lhs = Vec::new();
        let mut rhs = Vec::new();
        for (i, name) in pk.iter().enumerate() {
            let col = lookup_column(view, name).ok_or_else(|| {
                ApiError::Validation("dataset primary key is not in the catalog".into())
            })?;
            let ty = col.value_type;
            let Some(cast) = filter_cast(ty) else {
                return Err(ApiError::Validation(
                    "dataset primary key type cannot be cursor-encoded".into(),
                ));
            };
            let Some(sentinel) = pk_sentinel_literal(ty) else {
                return Err(ApiError::Validation(
                    "dataset primary key type cannot be cursor-encoded".into(),
                ));
            };
            lhs.push(format!("(d.\"{name}\" IS NULL)"));
            lhs.push(format!("COALESCE(d.\"{name}\", {sentinel})"));
            let (is_null, bind) = match &values[i] {
                Value::Null => (
                    true,
                    cursor_null_bind(ty).ok_or_else(|| {
                        ApiError::Validation(
                            "dataset primary key type cannot be cursor-encoded".into(),
                        )
                    })?,
                ),
                value => {
                    let text = scalar_string(value)
                        .ok_or_else(|| ApiError::Validation("invalid cursor".into()))?;
                    let bind = bind_for_filter(ty, &text)
                        .map_err(|_| ApiError::Validation("invalid cursor".into()))?;
                    (false, bind)
                }
            };
            let flag_idx = filter_binds.len() + 1;
            filter_binds.push(DbBind::Bool(is_null));
            rhs.push(format!("${flag_idx}::boolean"));
            let value_idx = filter_binds.len() + 1;
            filter_binds.push(bind);
            rhs.push(format!("${value_idx}::{cast}"));
        }
        cursor_parts.push(format!(
            "(ROW({}) > ROW({}))",
            lhs.join(", "),
            rhs.join(", ")
        ));
    }
    let where_with_cursor = {
        let mut parts = where_parts.clone();
        parts.extend(cursor_parts);
        if parts.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", parts.join(" AND "))
        }
    };

    let mut tx = state.reporting.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, org_id_for_view(&view, &authed))
        .await
        .map_err(ApiError::from)?;

    let count_sql = format!(
        "SELECT count(*)::bigint AS total_rows FROM {} d {filter_where}",
        view.qualified_name()
    );
    let total_rows: i64 = fetch_rows(&mut tx, &count_sql, &filter_binds[..filter_binds_len])
        .await?
        .first()
        .and_then(|r| r.try_get::<i64, _>("total_rows").ok())
        .unwrap_or(0);

    let select_list = view
        .columns()
        .iter()
        .map(|c| {
            if c.value_type == ValueType::Numeric {
                format!("d.\"{}\"::text AS \"{}\"", c.name, c.name)
            } else {
                format!("d.\"{}\"", c.name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let data_sql = format!(
        "SELECT {select_list} FROM {} d {where_with_cursor} ORDER BY {order_by} LIMIT ${}",
        view.qualified_name(),
        filter_binds.len() + 1
    );
    let mut data_binds = filter_binds;
    data_binds.push(DbBind::BigInt(limit + 1));
    let db_rows = fetch_rows(&mut tx, &data_sql, &data_binds).await?;
    tx.rollback().await.map_err(ApiError::from)?;

    let has_more = db_rows.len() as i64 > limit;
    let taken: Vec<PgRow> = db_rows.into_iter().take(limit as usize).collect();
    let mut full_maps: Vec<Map<String, Value>> = taken.iter().map(|r| row_map(r, view)).collect();
    let next_cursor = if has_more {
        full_maps.last().map(|map| {
            let values: Vec<Value> = pk
                .iter()
                .map(|name| map.get(*name).cloned().unwrap_or(Value::Null))
                .collect();
            encode_cursor(&values)
        })
    } else {
        None
    };
    let rows: Vec<Value> = full_maps
        .drain(..)
        .map(|map| {
            let mut out = Map::new();
            for name in &requested {
                out.insert(name.clone(), map.get(name).cloned().unwrap_or(Value::Null));
            }
            Value::Object(out)
        })
        .collect();
    let page_bytes = serde_json::to_vec(&rows).unwrap_or_default();
    let page_sha256 = hex::encode(Sha256::digest(&page_bytes));
    let row_count = rows.len() as i64;
    audit_dataset_read(&state, &authed, view, format, row_count, total_rows).await?;

    match format {
        "json" => Ok(Json(DatasetDataResponse {
            dataset: view.slug().to_string(),
            view: view.qualified_name().to_string(),
            columns: requested,
            rows,
            row_count,
            total_rows,
            next_cursor,
            page_sha256,
        })
        .into_response()),
        "csv" => {
            let header_vals: Vec<String> = requested
                .iter()
                .map(|c| core_reports::csv::cell(c))
                .collect();
            let body_lines: Vec<String> = rows
                .iter()
                .map(|row| {
                    requested
                        .iter()
                        .map(|c| core_reports::csv::cell_value(row.get(c.as_str())))
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .collect();
            let payload = format!("{}\n{}\n", header_vals.join(","), body_lines.join("\n"));
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            );
            headers.insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!("attachment; filename=\"{}.csv\"", view.slug()))
                    .unwrap_or(HeaderValue::from_static("attachment")),
            );
            header_metadata(
                &mut headers,
                row_count,
                total_rows,
                next_cursor.as_deref(),
                &page_sha256,
            );
            Ok((StatusCode::OK, headers, payload).into_response())
        }
        _ => {
            let mut payload = String::new();
            for row in &rows {
                if let Ok(line) = serde_json::to_string(row) {
                    payload.push_str(&line);
                    payload.push('\n');
                }
            }
            let mut headers = HeaderMap::new();
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
            );
            headers.insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&format!("attachment; filename=\"{}.ndjson\"", view.slug()))
                    .unwrap_or(HeaderValue::from_static("attachment")),
            );
            header_metadata(
                &mut headers,
                row_count,
                total_rows,
                next_cursor.as_deref(),
                &page_sha256,
            );
            Ok((StatusCode::OK, headers, payload).into_response())
        }
    }
}

fn org_id_for_view(_view: &ViewId, authed: &crate::auth::AuthedUser) -> Uuid {
    authed.principal.user.org_id
}

fn header_metadata(
    headers: &mut HeaderMap,
    row_count: i64,
    total_rows: i64,
    next_cursor: Option<&str>,
    page_sha256: &str,
) {
    header_string(headers, "x-row-count", row_count.to_string());
    header_string(headers, "x-total-rows", total_rows.to_string());
    header_string(headers, "x-page-sha256", page_sha256.to_string());
    if let Some(cursor) = next_cursor {
        header_string(headers, "x-next-cursor", cursor.to_string());
    }
}

/// The analytics dataset slice of `/api` (`/api/v1` canonical + legacy alias).
pub fn routes(gen: ApiGeneration) -> Router<AppState> {
    let base = gen.base();
    Router::new()
        .route(&format!("{base}/analytics/datasets"), get(list))
        .route(&format!("{base}/analytics/datasets/{{view}}"), get(schema))
        .route(
            &format!("{base}/analytics/datasets/{{view}}/data"),
            get(data),
        )
}
