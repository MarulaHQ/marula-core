//! Dashboard snapshot read (efficiency epic #317).
//!
//! Purpose: serve one dashboard as ONE reporting-pool transaction instead of
//! one `/reports/{kind}` (or definition-run) call per widget. The response is
//! keyed by widget id and each value is the SAME `ReportPage` envelope the
//! per-kind route returns (`kind`, `view`, `columns`, `rows`, `summary`).
//! A weak ETag derived from the snapshot body lets a repeat load answer
//! `304 Not Modified` when nothing changed.
//!
//! Dashboard ids:
//! * `me` — the caller's saved arrangement (`settings` key
//!   `dashboards.widgets`, version 1 or 2), defaulting to the `My day` preset;
//! * `my_day`, `team_load`, `sla_health` (also `preset:<name>`) — the shipped
//!   presets.
//!
//! The transaction binds BOTH `app.org_id` and `app.user_id` first: the
//! reporting views rely on the org GUC, and the per-user settings and
//! definition visibility rely on the user GUC. Statements run sequentially on
//! that one transaction; the reporting pool stays the only connection used.
//!
//! Bounds: at most [`MAX_DASHBOARD_WIDGETS`] widgets and at most
//! [`SNAPSHOT_WIDGET_LIMIT`] rows per widget. `truncated` says when a
//! pathological arrangement was cut rather than producing an unbounded body.
//!
//! Non-purpose: no writes, no report-builder or export changes (those keep
//! `GET /api/reports/{kind}` and `/report-definitions/{id}/run`), no
//! time-based cache — the response validator is the revalidation path.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::routes::report_defs::{card_of, gate_allowed, run_window_bounds, visible};
use crate::routes::reports::{kind_params, rows_and_summary_on_tx, ReportPage, ReportQuery};
use crate::routes::ApiGeneration;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{header, Extensions, HeaderMap},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, NaiveDate, Utc};
use core_domain::policy::{Action, Module, Permission};
use core_reports::{CardSpec, ReportKind, ReportSpec, RunWindow, Scope};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use utoipa::ToSchema;
use uuid::Uuid;

/// Hard cap on widgets returned by one snapshot.
pub const MAX_DASHBOARD_WIDGETS: usize = 16;
/// Hard cap on rows returned per widget (same as a report page's default).
pub const SNAPSHOT_WIDGET_LIMIT: i64 = 100;

const MY_DAY: &[&str] = &[
    "time_by_user:self",
    "ticket_throughput:self",
    "ticket_aging:self",
    "first_response:self",
];
const TEAM_LOAD: &[&str] = &[
    "time_by_user:org",
    "time_by_client:org",
    "ticket_throughput:org",
    "ticket_aging:org",
];
const SLA_HEALTH: &[&str] = &[
    "sla_attainment:org",
    "sla_breaches:org",
    "first_response:org",
];

/// Every widget id the shipped dashboard catalogue offers. A stored
/// arrangement naming anything else is skipped, not compiled.
const CATALOG_WIDGETS: &[&str] = &[
    "time_by_user:self",
    "ticket_throughput:self",
    "ticket_aging:self",
    "sla_attainment:self",
    "first_response:self",
    "time_by_user:org",
    "time_by_client:org",
    "ticket_throughput:org",
    "ticket_aging:org",
    "sla_attainment:org",
    "sla_breaches:org",
    "first_response:org",
];

const DASHBOARDS_WIDGETS: &str = core_domain::settings::DASHBOARDS_WIDGETS;

/// Query surface for a dashboard snapshot.
#[derive(Debug, Deserialize, utoipa::IntoParams, utoipa::ToSchema)]
pub struct DashboardSnapshotQuery {
    /// Inclusive window start (UTC day, YYYY-MM-DD). Default: trailing 30 days (or each saved report card's own window).
    pub from: Option<NaiveDate>,
    /// Inclusive window end (UTC day). Max span with `from`: 366 days.
    pub to: Option<NaiveDate>,
}

/// One dashboard as a JSON object keyed by widget id.
#[derive(Debug, Serialize, ToSchema)]
pub struct DashboardSnapshot {
    /// The requested dashboard id (`me` or a preset name).
    pub id: String,
    /// Widget ids in dashboard order; every id has an entry in `widgets`.
    pub order: Vec<String>,
    /// Widget id -> report page (the same envelope per-kind runs return).
    pub widgets: BTreeMap<String, ReportPage>,
    /// True when the arrangement exceeded the widget cap and the response was cut to the first N widgets.
    pub truncated: bool,
}

pub fn routes(gen: ApiGeneration) -> Router<AppState> {
    let base = gen.base();
    Router::new().route(&format!("{base}/dashboards/{{id}}/snapshot"), get(snapshot))
}

fn preset_ids(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "my_day" | "preset:my_day" => Some(MY_DAY),
        "team_load" | "preset:team_load" => Some(TEAM_LOAD),
        "sla_health" | "preset:sla_health" => Some(SLA_HEALTH),
        _ => None,
    }
}

/// Caps any arrangement to the first [`MAX_DASHBOARD_WIDGETS`] ids, preserving
/// order and reporting whether anything was cut.
fn bounded_ids(ids: Vec<String>) -> (Vec<String>, bool) {
    let truncated = ids.len() > MAX_DASHBOARD_WIDGETS;
    let mut seen = std::collections::BTreeSet::new();
    let capped = ids
        .into_iter()
        .take(MAX_DASHBOARD_WIDGETS)
        .filter(|id| seen.insert(id.clone()))
        .collect();
    (capped, truncated)
}

/// Parses the stored `dashboards.widgets` document the same way the client
/// does: `{}`/empty is the unset default, version 1 is an id array, version 2
/// is `{version, widgets: [{id, size}]}`. Returns the raw ids in order;
/// duplicate/unknown visibility filtering happens later.
fn parse_arrangement(raw: &str) -> Result<Vec<String>, String> {
    if raw.trim().is_empty() {
        return Ok(MY_DAY.iter().map(|s| (*s).to_string()).collect());
    }
    let parsed: Value = serde_json::from_str(raw)
        .map_err(|_| "dashboard arrangement is not valid JSON".to_string())?;
    let Some(obj) = parsed.as_object() else {
        return Err("dashboard arrangement must be an object".to_string());
    };
    if !obj.contains_key("version") && !obj.contains_key("widgets") {
        return Ok(MY_DAY.iter().map(|s| (*s).to_string()).collect());
    }
    let widgets = obj
        .get("widgets")
        .and_then(Value::as_array)
        .ok_or_else(|| "dashboard arrangement has no widgets array".to_string())?;
    match obj.get("version").and_then(Value::as_u64) {
        Some(1) => {
            let mut out = Vec::new();
            for entry in widgets {
                if let Some(id) = entry.as_str() {
                    if !out.iter().any(|existing: &String| existing == id) {
                        out.push(id.to_string());
                    }
                }
            }
            Ok(out)
        }
        Some(2) => {
            let mut out: Vec<String> = Vec::new();
            for entry in widgets {
                let Some(widget) = entry.as_object() else {
                    return Err("dashboard widget entry is not an object".to_string());
                };
                let Some(id) = widget.get("id").and_then(Value::as_str) else {
                    return Err("dashboard widget has no id".to_string());
                };
                if out.iter().any(|existing| existing == id) {
                    return Err(format!("duplicate dashboard widget {id}"));
                }
                out.push(id.to_string());
            }
            Ok(out)
        }
        _ => Err("dashboard arrangement version is not readable".to_string()),
    }
}

async fn arrangement_ids(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org_id: Uuid,
    user_id: Uuid,
) -> ApiResult<Vec<String>> {
    let stored = core_db::settings::get_user_value(&mut **tx, org_id, user_id, DASHBOARDS_WIDGETS)
        .await
        .map_err(ApiError::from)?;
    let Some(value) = stored else {
        return Ok(MY_DAY.iter().map(|s| (*s).to_string()).collect());
    };
    let Some(raw) = value.as_str() else {
        return Err(ApiError::Validation(
            "dashboard arrangement is not a stored string document".into(),
        ));
    };
    parse_arrangement(raw).map_err(ApiError::Validation)
}

fn catalog_widget(id: &str) -> Option<(ReportKind, bool)> {
    if !CATALOG_WIDGETS.contains(&id) {
        return None;
    }
    let (kind_slug, lens) = id.split_once(':')?;
    let kind = ReportKind::parse(kind_slug)?;
    match lens {
        "self" => Some((kind, true)),
        "org" => Some((kind, false)),
        _ => None,
    }
}

/// The window and clock one snapshot request shares across every widget.
#[derive(Debug, Clone, Copy)]
struct SnapshotWindow {
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    now: DateTime<Utc>,
}

async fn run_catalogue_widget(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    manager: bool,
    caller_id: Uuid,
    kind: ReportKind,
    self_lens: bool,
    window: &SnapshotWindow,
) -> ApiResult<ReportPage> {
    let (from, to, now) = (window.from, window.to, window.now);
    let user_id = self_lens.then_some(caller_id);
    let q = ReportQuery {
        from,
        to,
        cursor: None,
        limit: SNAPSHOT_WIDGET_LIMIT,
        format: None,
        user_id,
        policy_id: None,
        billable: None,
        as_of: None,
    };
    let params = kind_params(kind, &q, now)?;
    let win = core_reports::resolve_window(from, to, now)
        .map_err(|e| ApiError::Validation(e.to_string()))?;
    let scope = if manager {
        Scope::OrgWide
    } else {
        Scope::Self_(caller_id)
    };
    let compiled = core_reports::compile(kind, &params, scope, None, SNAPSHOT_WIDGET_LIMIT, win)
        .map_err(|e| ApiError::Validation(e.to_string()))?;
    let (rows, summary) = rows_and_summary_on_tx(tx, &compiled).await?;
    Ok(ReportPage {
        kind: kind.slug().to_string(),
        view: compiled.view.qualified_name().to_string(),
        columns: compiled
            .columns
            .iter()
            .map(|c| c.name.to_string())
            .collect(),
        rows,
        summary,
        next_cursor: None,
    })
}

async fn run_definition_widget(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal: &core_domain::entities::Principal,
    manager: bool,
    org_id: Uuid,
    definition_id: Uuid,
    window: &SnapshotWindow,
) -> ApiResult<Option<ReportPage>> {
    let (from, to, now) = (window.from, window.to, window.now);
    let row = match core_db::report_defs::get(&mut **tx, org_id, definition_id).await {
        Ok(row) => row,
        Err(core_db::DbError::NotFound) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !visible(principal, &row) {
        return Ok(None);
    }
    let spec = ReportSpec::from_parts(&row.kind, &row.spec, &row.viz).map_err(|e| {
        ApiError::Internal(anyhow::anyhow!("stored definition failed registry: {e}"))
    })?;
    if !gate_allowed(principal, spec.view) {
        return Ok(None);
    }
    let card: Option<CardSpec> = card_of(&row)?;
    let (from, to) = run_window_bounds(from, to, card.as_ref(), now);
    let win = core_reports::resolve_window(from, to, now)
        .map_err(|e| ApiError::Validation(e.to_string()))?;
    let run_window = RunWindow {
        start: win.start,
        end: win.end,
    };
    let scope = if manager {
        Scope::OrgWide
    } else {
        Scope::Self_(principal.user.id)
    };
    let compiled = spec
        .compile_windowed(scope, SNAPSHOT_WIDGET_LIMIT, run_window)
        .map_err(|e| ApiError::Validation(e.to_string()))?;
    let (rows, summary) = rows_and_summary_on_tx(tx, &compiled).await?;
    Ok(Some(ReportPage {
        kind: spec.view.slug().to_string(),
        view: compiled.view.qualified_name().to_string(),
        columns: compiled
            .columns
            .iter()
            .map(|c| c.name.to_string())
            .collect(),
        rows,
        summary,
        next_cursor: None,
    }))
}

/// GET /api/dashboards/{id}/snapshot — one reporting-pool transaction for every widget.
#[utoipa::path(
    operation_id = "dashboard_snapshot",
    get,
    path = "/api/dashboards/{id}/snapshot",
    tag = "reports",
    security(("bearer" = [])),
    params(
        ("id" = String, Path, description = "Dashboard id: `me` or a preset name (my_day, team_load, sla_health)"),
        DashboardSnapshotQuery
    ),
    responses(
        (status = 200, description = "Dashboard snapshot (JSON object keyed by widget id)", body = DashboardSnapshot),
        (status = 304, description = "Not modified; the If-None-Match validator matched the current snapshot"),
        (status = 404, description = "No such dashboard")
    )
)]
pub async fn snapshot(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<String>,
    Query(q): Query<DashboardSnapshotQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(
        &authed.principal,
        Permission::Matrix {
            module: Module::Reporting,
            action: Action::View,
        },
    )?;
    let manager = authed.principal.is_owner_or_admin();
    let org_id = authed.principal.user.org_id;
    let caller_id = authed.principal.user.id;
    let now = Utc::now();

    let mut tx = state.reporting.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, caller_id)
        .await
        .map_err(ApiError::from)?;

    let ids = if id == "me" {
        arrangement_ids(&mut tx, org_id, caller_id).await?
    } else if let Some(preset) = preset_ids(&id) {
        preset.iter().map(|s| (*s).to_string()).collect()
    } else {
        return Err(ApiError::NotFound);
    };

    let window = SnapshotWindow {
        from: q.from,
        to: q.to,
        now,
    };
    let (capped, truncated) = bounded_ids(ids);
    let mut order = Vec::new();
    let mut widgets: BTreeMap<String, ReportPage> = BTreeMap::new();
    for widget_id in capped {
        if let Some(definition_slug) = widget_id.strip_prefix("definition:") {
            let Ok(definition_id) = Uuid::parse_str(definition_slug) else {
                continue;
            };
            if let Some(page) = run_definition_widget(
                &mut tx,
                &authed.principal,
                manager,
                org_id,
                definition_id,
                &window,
            )
            .await?
            {
                order.push(widget_id.clone());
                widgets.insert(widget_id, page);
            }
            continue;
        }
        let Some((kind, self_lens)) = catalog_widget(&widget_id) else {
            continue;
        };
        // Non-managers never see org-lens widgets; the client hides them too,
        // and the server enforces the same rule for a direct snapshot call.
        if !self_lens && !manager {
            continue;
        }
        let page =
            run_catalogue_widget(&mut tx, manager, caller_id, kind, self_lens, &window).await?;
        order.push(widget_id.clone());
        widgets.insert(widget_id, page);
    }

    // Read-only transaction: roll back once every widget has been answered.
    tx.rollback().await.map_err(ApiError::from)?;

    let snapshot = DashboardSnapshot {
        id,
        order,
        widgets,
        truncated,
    };
    let etag = snapshot_etag(&snapshot.id, &snapshot);
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    if crate::http_version::etag_matches(if_none_match, &etag) {
        return Ok(not_modified(&etag));
    }

    let mut response = Json(snapshot).into_response();
    if let Ok(value) = axum::http::HeaderValue::from_str(&etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    Ok(response)
}

fn snapshot_etag(id: &str, snapshot: &DashboardSnapshot) -> String {
    let body = serde_json::to_vec(snapshot).unwrap_or_default();
    let digest = Sha256::digest(&body);
    let short = hex::encode(&digest[..8]);
    format!("W/\"dashboard:{id}:{short}\"")
}

fn not_modified(etag: &str) -> Response {
    let mut response = axum::http::StatusCode::NOT_MODIFIED.into_response();
    if let Ok(value) = axum::http::HeaderValue::from_str(etag) {
        response.headers_mut().insert(header::ETAG, value);
    }
    response.headers_mut().insert(
        header::VARY,
        axum::http::HeaderValue::from_static("Accept-Encoding"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrangement_defaults_and_versions_read_like_the_client() {
        assert_eq!(
            parse_arrangement("").unwrap(),
            MY_DAY.iter().map(|s| (*s).to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            parse_arrangement("{}").unwrap(),
            parse_arrangement("").unwrap()
        );
        assert_eq!(
            parse_arrangement(
                r#"{"version":1,"widgets":["time_by_user:self","time_by_user:self"]}"#
            )
            .unwrap(),
            vec!["time_by_user:self"]
        );
        assert_eq!(
            parse_arrangement(
                r#"{"version":2,"widgets":[{"id":"time_by_user:self","size":{"span":"half","height":"regular"}}]}"#
            )
            .unwrap(),
            vec!["time_by_user:self"]
        );
        assert!(parse_arrangement(r#"{"version":9,"widgets":[]}"#).is_err());
        assert!(parse_arrangement(r#"{"version":2,"widgets":[{"id":"a"},{"id":"a"}]}"#).is_err());
    }

    #[test]
    fn only_catalog_widgets_compile_with_their_lens() {
        assert!(catalog_widget("time_by_user:self").is_some());
        assert!(catalog_widget("time_by_user:org").is_some());
        assert!(catalog_widget("time_by_ticket:self").is_none());
        assert!(catalog_widget("not_a_kind:self").is_none());
        assert!(catalog_widget("time_by_user:other").is_none());
    }

    #[test]
    fn presets_are_bounded_and_recognise_the_alias() {
        assert_eq!(preset_ids("my_day"), Some(MY_DAY));
        assert_eq!(preset_ids("preset:team_load"), Some(TEAM_LOAD));
        assert_eq!(preset_ids("sla_health"), Some(SLA_HEALTH));
        assert_eq!(preset_ids("nope"), None);
        for preset in [MY_DAY, TEAM_LOAD, SLA_HEALTH] {
            assert!(preset.len() <= MAX_DASHBOARD_WIDGETS);
        }
    }

    #[test]
    fn a_pathological_arrangement_is_capped_and_deduped() {
        let ids: Vec<String> = (0..30).map(|n| format!("widget-{n}")).collect();
        let (capped, truncated) = bounded_ids(ids);
        assert!(truncated);
        assert_eq!(capped.len(), MAX_DASHBOARD_WIDGETS);
        assert_eq!(capped[0], "widget-0");

        let (deduped, clean) = bounded_ids(vec!["a".into(), "a".into(), "b".into()]);
        assert!(!clean);
        assert_eq!(deduped, vec!["a", "b"]);
    }
}
