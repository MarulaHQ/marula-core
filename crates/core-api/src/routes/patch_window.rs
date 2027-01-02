//! Patch-window preparation client surface (issue #416).
//!
//! One authenticated read backs the client record panel: upcoming windows
//! with their prep completion state, the notification delivery states and the
//! recorded outcome history. It enforces client view permission, the
//! per-client restricted visibility rule and org RLS through the org-bound
//! transaction; it never writes.

use crate::auth::middleware::{authed, require_permission};
use crate::error::ApiResult;
use crate::org_tx;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::Extensions,
    Json,
};
use chrono::{DateTime, Utc};
use core_domain::policy::{Action, Module, Permission};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PatchWindowNotificationView {
    pub id: Uuid,
    pub contact_id: Option<Uuid>,
    pub email: String,
    /// `queued`, `held` or `failed`.
    pub status: String,
    pub email_message_id: Option<Uuid>,
    pub detail: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<core_db::patch_window::PatchNotificationRow> for PatchWindowNotificationView {
    fn from(row: core_db::patch_window::PatchNotificationRow) -> Self {
        Self {
            id: row.id,
            contact_id: row.contact_id,
            email: row.email,
            status: row.status,
            email_message_id: row.email_message_id,
            detail: row.detail,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PatchWindowView {
    pub id: Uuid,
    pub workflow_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub client_id: Uuid,
    pub window_key: String,
    pub slot: Option<DateTime<Utc>>,
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub timezone: String,
    pub lead_time_hours: i32,
    pub scope: Option<String>,
    pub site_ids: Value,
    pub responsible_user_id: Option<Uuid>,
    pub responsible_team: Option<String>,
    pub maintenance_note: Option<String>,
    pub status: String,
    pub conflicts: Value,
    pub risks: Value,
    pub has_conflicts: bool,
    pub schedule_confirmed_at: Option<DateTime<Utc>>,
    pub schedule_confirmed_by: Option<Uuid>,
    pub conflict_acknowledged: bool,
    pub conflict_acknowledged_at: Option<DateTime<Utc>>,
    pub conflict_acknowledged_by: Option<Uuid>,
    pub confirm_notes: Option<String>,
    pub risks_reviewed_at: Option<DateTime<Utc>>,
    pub risks_reviewed_by: Option<Uuid>,
    pub risk_notes: Option<String>,
    pub risk_links: Option<String>,
    /// `not_sent`, `queued`, `held` or `failed`.
    pub notice_state: String,
    pub notice_detail: Option<String>,
    pub notice_sent_at: Option<DateTime<Utc>>,
    pub notifications: Vec<PatchWindowNotificationView>,
    pub work_project_id: Option<Uuid>,
    pub work_task_ids: Value,
    pub work_lined_up_at: Option<DateTime<Utc>>,
    pub work_lined_up_by: Option<Uuid>,
    /// `went_ahead`, `blocked` or `cancelled` once recorded.
    pub outcome: Option<String>,
    pub outcome_notes: Option<String>,
    pub outcome_evidence: Option<String>,
    pub follow_up_needed: bool,
    pub follow_up_task_id: Option<Uuid>,
    pub outcome_recorded_by: Option<Uuid>,
    pub outcome_recorded_at: Option<DateTime<Utc>>,
    /// Task completion summary for the run's required human steps.
    pub prep_state: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct ClientPatchWindowQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ClientPatchWindowView {
    pub client_id: Uuid,
    pub client_name: String,
    pub upcoming: Vec<PatchWindowView>,
    pub history: Vec<PatchWindowView>,
    pub last_outcome: Option<PatchWindowView>,
}

/// GET /api/workflows/patch-window/clients/{client_id}
#[utoipa::path(operation_id = "patch_window_client", get, path = "/api/workflows/patch-window/clients/{client_id}", tag = "workflows", security(("bearer" = [])),
    params(("client_id" = Uuid, Path), ClientPatchWindowQuery),
    responses((status = 200, body = ClientPatchWindowView),
              (status = 404, description = "client not visible in scope")))]
pub async fn client_windows(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(client_id): Path<Uuid>,
    Query(q): Query<ClientPatchWindowQuery>,
) -> ApiResult<Json<ClientPatchWindowView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(
        &authed.principal,
        Permission::Matrix {
            module: Module::Clients,
            action: Action::View,
        },
    )?;
    let org_id = authed.principal.user.org_id;
    let mut tx = org_tx::begin(&state, org_id, authed.principal.user.id).await?;
    let client = crate::routes::clients::require_client_visible(
        &mut tx.tx,
        org_id,
        client_id,
        &authed.principal,
    )
    .await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let rows =
        core_db::patch_window::list_client_windows(&mut tx.tx, org_id, client_id, limit).await?;
    let now = Utc::now();
    let mut views = Vec::with_capacity(rows.len());
    for row in rows {
        let prep_state = if let Some(run_id) = row.run_id {
            core_db::patch_window::prep_state(&mut tx.tx, org_id, run_id)
                .await
                .unwrap_or_else(|_| {
                    serde_json::json!({
                        "total": 0,
                        "open": 0,
                        "completed": 0,
                        "waived": 0,
                        "expired": 0,
                        "cancelled": 0,
                        "ready": false,
                    })
                })
        } else {
            serde_json::json!({
                "total": 0,
                "open": 0,
                "completed": 0,
                "waived": 0,
                "expired": 0,
                "cancelled": 0,
                "ready": false,
            })
        };
        let notifications =
            core_db::patch_window::list_window_notifications(&mut tx.tx, org_id, row.id)
                .await?
                .into_iter()
                .map(Into::into)
                .collect();
        views.push(PatchWindowView {
            id: row.id,
            workflow_id: row.workflow_id,
            run_id: row.run_id,
            client_id: row.client_id,
            window_key: row.window_key,
            slot: row.slot,
            window_start: row.window_start,
            window_end: row.window_end,
            timezone: row.timezone,
            lead_time_hours: row.lead_time_hours,
            scope: row.scope,
            site_ids: row.site_ids,
            responsible_user_id: row.responsible_user_id,
            responsible_team: row.responsible_team,
            maintenance_note: row.maintenance_note,
            status: row.status,
            conflicts: row.conflicts,
            risks: row.risks,
            has_conflicts: row.has_conflicts,
            schedule_confirmed_at: row.schedule_confirmed_at,
            schedule_confirmed_by: row.schedule_confirmed_by,
            conflict_acknowledged: row.conflict_acknowledged,
            conflict_acknowledged_at: row.conflict_acknowledged_at,
            conflict_acknowledged_by: row.conflict_acknowledged_by,
            confirm_notes: row.confirm_notes,
            risks_reviewed_at: row.risks_reviewed_at,
            risks_reviewed_by: row.risks_reviewed_by,
            risk_notes: row.risk_notes,
            risk_links: row.risk_links,
            notice_state: row.notice_state,
            notice_detail: row.notice_detail,
            notice_sent_at: row.notice_sent_at,
            notifications,
            work_project_id: row.work_project_id,
            work_task_ids: row.work_task_ids,
            work_lined_up_at: row.work_lined_up_at,
            work_lined_up_by: row.work_lined_up_by,
            outcome: row.outcome,
            outcome_notes: row.outcome_notes,
            outcome_evidence: row.outcome_evidence,
            follow_up_needed: row.follow_up_needed,
            follow_up_task_id: row.follow_up_task_id,
            outcome_recorded_by: row.outcome_recorded_by,
            outcome_recorded_at: row.outcome_recorded_at,
            prep_state,
            created_at: row.created_at,
            updated_at: row.updated_at,
        });
    }
    let mut upcoming: Vec<PatchWindowView> = views
        .iter()
        .filter(|w| w.outcome.is_none() && w.window_end >= now)
        .cloned()
        .collect();
    upcoming.sort_by_key(|w| w.window_start);
    let history: Vec<PatchWindowView> = views
        .iter()
        .filter(|w| w.outcome.is_some() || w.window_end < now)
        .cloned()
        .collect();
    let last_outcome = views.iter().find(|w| w.outcome.is_some()).cloned();
    tx.commit().await?;
    Ok(Json(ClientPatchWindowView {
        client_id,
        client_name: client.name,
        upcoming,
        history,
        last_outcome,
    }))
}
