//! Backup verification surfaces for the default workflow (issue #414).
//!
//! Two reads back the client history and the team queue of due, overdue and
//! failing clients. Both enforce ordinary workspace permissions and the
//! per-client restricted visibility rule; neither writes.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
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
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct VerificationPeriodView {
    pub id: Uuid,
    pub workflow_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub client_id: Uuid,
    pub period_key: String,
    pub slot: Option<DateTime<Utc>>,
    pub due_at: DateTime<Utc>,
    pub restore_due: bool,
    pub verification_result: Option<String>,
    pub verification_notes: Option<String>,
    pub verification_evidence: Option<String>,
    pub verified_by: Option<Uuid>,
    pub verified_at: Option<DateTime<Utc>>,
    pub restore_result: Option<String>,
    pub restore_notes: Option<String>,
    pub restore_evidence: Option<String>,
    pub restore_verified_by: Option<Uuid>,
    pub restore_verified_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<core_db::backup_verification::VerificationPeriodRow> for VerificationPeriodView {
    fn from(p: core_db::backup_verification::VerificationPeriodRow) -> Self {
        Self {
            id: p.id,
            workflow_id: p.workflow_id,
            run_id: p.run_id,
            client_id: p.client_id,
            period_key: p.period_key,
            slot: p.slot,
            due_at: p.due_at,
            restore_due: p.restore_due,
            verification_result: p.verification_result,
            verification_notes: p.verification_notes,
            verification_evidence: p.verification_evidence,
            verified_by: p.verified_by,
            verified_at: p.verified_at,
            restore_result: p.restore_result,
            restore_notes: p.restore_notes,
            restore_evidence: p.restore_evidence,
            restore_verified_by: p.restore_verified_by,
            restore_verified_at: p.restore_verified_at,
            created_at: p.created_at,
            updated_at: p.updated_at,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct VerificationFollowupView {
    pub id: Uuid,
    pub client_id: Uuid,
    pub period_key: String,
    pub failure_kind: String,
    pub status: String,
    pub ticket_id: Option<Uuid>,
    pub summary: String,
    pub resolved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

impl From<core_db::backup_verification::FollowupRow> for VerificationFollowupView {
    fn from(f: core_db::backup_verification::FollowupRow) -> Self {
        Self {
            id: f.id,
            client_id: f.client_id,
            period_key: f.period_key,
            failure_kind: f.failure_kind,
            status: f.status,
            ticket_id: f.ticket_id,
            summary: f.summary,
            resolved_at: f.resolved_at,
            created_at: f.created_at,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct ClientVerificationQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ClientVerificationView {
    pub client_id: Uuid,
    pub client_name: String,
    pub last_verification: Option<VerificationPeriodView>,
    pub last_restore_at: Option<DateTime<Utc>>,
    pub open_followups: i64,
    pub periods: Vec<VerificationPeriodView>,
    pub followups: Vec<VerificationFollowupView>,
}

/// GET /api/workflows/backup-verification/clients/{client_id}
#[utoipa::path(operation_id = "backup_verification_client", get, path = "/api/workflows/backup-verification/clients/{client_id}", tag = "workflows", security(("bearer" = [])),
    params(("client_id" = Uuid, Path), ClientVerificationQuery),
    responses((status = 200, body = ClientVerificationView),
              (status = 404, description = "client not visible in scope")))]
pub async fn client_history(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(client_id): Path<Uuid>,
    Query(q): Query<ClientVerificationQuery>,
) -> ApiResult<Json<ClientVerificationView>> {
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
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let rows =
        core_db::backup_verification::list_client_periods(&mut tx.tx, org_id, client_id, limit)
            .await?;
    let followups =
        core_db::backup_verification::list_client_followups(&mut tx.tx, org_id, client_id).await?;
    let (last_verification, last_restore_at, open_followups) =
        core_db::backup_verification::client_verification_summary(&mut tx.tx, org_id, client_id)
            .await?;
    tx.commit().await?;
    let periods: Vec<VerificationPeriodView> = rows.into_iter().map(Into::into).collect();
    Ok(Json(ClientVerificationView {
        client_id,
        client_name: client.name,
        last_verification: last_verification.map(Into::into),
        last_restore_at,
        open_followups,
        periods,
        followups: followups.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct VerificationQueueRow {
    pub client_id: Uuid,
    pub client_name: String,
    pub period_id: Uuid,
    pub period_key: String,
    pub due_at: DateTime<Utc>,
    pub restore_due: bool,
    pub verification_result: Option<String>,
    pub restore_result: Option<String>,
    /// `failing`, `overdue` or `attention`.
    pub state: String,
}

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct VerificationQueueQuery {
    /// Continuation cursor returned as `next_cursor` by the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct VerificationQueueView {
    pub rows: Vec<VerificationQueueRow>,
    pub total: usize,
    pub next_cursor: Option<String>,
}

fn parse_queue_cursor(raw: &str) -> ApiResult<(DateTime<Utc>, Uuid)> {
    let (due, id) = raw
        .split_once('|')
        .ok_or_else(|| ApiError::Validation("invalid verification queue cursor".into()))?;
    let due_at = DateTime::parse_from_rfc3339(due)
        .map_err(|_| ApiError::Validation("invalid verification queue cursor timestamp".into()))?
        .with_timezone(&Utc);
    let period_id = Uuid::parse_str(id)
        .map_err(|_| ApiError::Validation("invalid verification queue cursor id".into()))?;
    Ok((due_at, period_id))
}

/// GET /api/workflows/backup-verification/queue
#[utoipa::path(operation_id = "backup_verification_queue", get, path = "/api/workflows/backup-verification/queue", tag = "workflows", security(("bearer" = [])),
    params(VerificationQueueQuery),
    responses((status = 200, body = VerificationQueueView)))]
pub async fn queue(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<VerificationQueueQuery>,
) -> ApiResult<Json<VerificationQueueView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(
        &authed.principal,
        Permission::Matrix {
            module: Module::Admin,
            action: Action::View,
        },
    )?;
    let org_id = authed.principal.user.org_id;
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    let (after_due, after_id) = match q.cursor.as_deref().filter(|s| !s.is_empty()) {
        Some(raw) => {
            let (due, id) = parse_queue_cursor(raw)?;
            (Some(due), Some(id))
        }
        None => (None, None),
    };
    let mut tx = org_tx::begin(&state, org_id, authed.principal.user.id).await?;
    let now = Utc::now();
    let rows = core_db::backup_verification::list_attention_queue(
        &mut tx.tx,
        org_id,
        authed.principal.user.id,
        authed.principal.is_owner_or_admin(),
        now,
        after_due,
        after_id,
        limit + 1,
    )
    .await?;
    let mut out = Vec::new();
    for row in rows {
        let Ok(client) = core_db::clients::get_client(&mut *tx.tx, org_id, row.client_id).await
        else {
            continue;
        };
        let failing = row.verification_result.as_deref() == Some("fail")
            || row.restore_result.as_deref() == Some("fail");
        let overdue =
            row.verification_result.is_none() || (row.restore_due && row.restore_result.is_none());
        let state = if failing {
            "failing"
        } else if overdue && row.due_at < now {
            "overdue"
        } else {
            "attention"
        };
        out.push(VerificationQueueRow {
            client_id: row.client_id,
            client_name: client.name,
            due_at: row.due_at,
            period_id: row.id,
            period_key: row.period_key,
            restore_due: row.restore_due,
            verification_result: row.verification_result,
            restore_result: row.restore_result,
            state: state.to_string(),
        });
    }
    tx.commit().await?;
    let has_more = out.len() as i64 > limit;
    if has_more {
        out.truncate(limit as usize);
    }
    let next_cursor = if has_more {
        out.last()
            .map(|row| format!("{}|{}", row.due_at.to_rfc3339(), row.period_id))
    } else {
        None
    };
    let total = out.len();
    Ok(Json(VerificationQueueView {
        rows: out,
        total,
        next_cursor,
    }))
}
