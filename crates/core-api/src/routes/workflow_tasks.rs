//! Human workflow task inbox and completion API (issue #525).
//!
//! A `human.task` node parks its run and creates a `workflow_tasks` row.
//! This surface is the operator/assignee side: list the caller's inbox
//! (assigned to them, to a role they hold, or to everyone), fetch one task,
//! complete it with evidence, or waive it with a reason. Only an entitled
//! assignee/role member may act; no one can see a task whose client is
//! outside their ClientScope. Completion/waiver is concurrency-safe and
//! enqueues the resume job on the existing queue.

use crate::auth::middleware::authed;
use crate::error::{ApiError, ApiResult};
use crate::instant::{self, MutationMeta, MutationOutcome, MutationParams};
use crate::org_tx::{self, OrgTx};
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::Extensions,
    Json,
};
use chrono::{DateTime, Utc};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::events::types;
use core_domain::workflow_runs::WORKFLOW_RESUME_JOB;
use core_domain::workflow_tasks::{self, EvidenceRules, FormField, TaskCompletion, TaskStatus};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// One task as the inbox/detail surface reads it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TaskView {
    pub id: Uuid,
    pub run_id: Uuid,
    pub rule_id: Option<Uuid>,
    pub node_id: String,
    pub iteration: i32,
    pub title: String,
    pub instructions: Option<String>,
    pub assignee_kind: String,
    pub assignee_user_id: Option<Uuid>,
    pub assignee_role: Option<String>,
    pub subject_kind: Option<String>,
    pub subject_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    pub status: String,
    /// Past due and still open (derived at read time, never stored).
    pub overdue: bool,
    pub due_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    #[schema(value_type = Vec<Object>)]
    pub form: Value,
    #[schema(value_type = Vec<String>)]
    pub checklist: Value,
    #[schema(value_type = Object)]
    pub evidence: Value,
    pub completed_at: Option<DateTime<Utc>>,
    pub completed_by: Option<Uuid>,
    pub completion_note: Option<String>,
    #[schema(value_type = Object)]
    pub completion_fields: Value,
    #[schema(value_type = Vec<Uuid>)]
    pub completion_files: Value,
    pub waiver_reason: Option<String>,
    pub expired_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<core_db::workflow_tasks::TaskRow> for TaskView {
    fn from(row: core_db::workflow_tasks::TaskRow) -> Self {
        let overdue =
            row.status == TaskStatus::Open && row.due_at.is_some_and(|due| due < Utc::now());
        Self {
            id: row.id,
            run_id: row.run_id,
            rule_id: row.rule_id,
            node_id: row.node_id,
            iteration: row.iteration,
            title: row.title,
            instructions: row.instructions,
            assignee_kind: row.assignee_kind,
            assignee_user_id: row.assignee_user_id,
            assignee_role: row.assignee_role,
            subject_kind: row.subject_kind,
            subject_id: row.subject_id,
            client_id: row.client_id,
            status: row.status.as_str().to_string(),
            overdue,
            due_at: row.due_at,
            expires_at: row.expires_at,
            form: row.form,
            checklist: row.checklist,
            evidence: row.evidence,
            completed_at: row.completed_at,
            completed_by: row.completed_by,
            completion_note: row.completion_note,
            completion_fields: row.completion_fields,
            completion_files: row.completion_files,
            waiver_reason: row.waiver_reason,
            expired_at: row.expired_at,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct TaskInboxQuery {
    /// Optional status filter: open | completed | waived | expired | cancelled.
    #[serde(default)]
    pub status: Option<String>,
    /// Include closed history when no status filter is given.
    #[serde(default)]
    pub history: bool,
    /// Only open tasks past their due date.
    #[serde(default)]
    pub overdue: bool,
    #[serde(default)]
    pub workflow_id: Option<Uuid>,
    #[serde(default)]
    pub run_id: Option<Uuid>,
    #[serde(default)]
    pub subject_kind: Option<String>,
    #[serde(default)]
    pub subject_id: Option<Uuid>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct TaskInboxResponse {
    pub tasks: Vec<TaskView>,
    /// Open tasks past due for this viewer (same assignment + ClientScope
    /// filters as the inbox).
    pub overdue_count: i64,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CompleteTaskRequest {
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub fields: std::collections::BTreeMap<String, Value>,
    #[serde(default)]
    pub files: Vec<Uuid>,
    #[serde(flatten)]
    pub instant: MutationParams,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct WaiveTaskRequest {
    pub reason: String,
    #[serde(flatten)]
    pub instant: MutationParams,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct WorkflowTaskMutationResponse {
    pub task: TaskView,
    pub mutation: MutationMeta,
}

async fn viewer_for(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    user_id: Uuid,
    is_admin: bool,
) -> ApiResult<core_db::workflow_tasks::TaskInboxViewer> {
    let role_names =
        core_db::workflow_tasks::role_names_for_user(&mut *conn, org_id, user_id).await?;
    Ok(core_db::workflow_tasks::TaskInboxViewer {
        user_id,
        role_names,
        sees_all_clients: is_admin,
    })
}

/// GET /api/workflow-tasks — the caller's inbox (assigned to them, to a role
/// they hold, or to everyone), with the overdue projection count.
#[utoipa::path(operation_id = "workflow_tasks_inbox", get, path = "/api/workflow-tasks", tag = "workflows", security(("bearer" = [])),
    params(TaskInboxQuery),
    responses((status = 200, body = TaskInboxResponse)))]
pub async fn inbox(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<TaskInboxQuery>,
) -> ApiResult<Json<TaskInboxResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let status = match q.status.as_deref() {
        Some(raw) => Some(
            TaskStatus::parse(raw)
                .ok_or_else(|| ApiError::Validation(format!("unknown task status {raw:?}")))?,
        ),
        None => None,
    };
    let subject_kind = match q.subject_kind.as_deref() {
        Some(kind) => Some(
            core_domain::automations::AutomationSubjectKind::parse(kind)
                .ok_or_else(|| ApiError::Validation(format!("unknown subject_kind {kind:?}")))?
                .as_str()
                .to_string(),
        ),
        None => None,
    };
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let viewer = viewer_for(
        &mut tx.tx,
        org_id,
        user_id,
        authed.principal.is_owner_or_admin(),
    )
    .await?;
    let filter = core_db::workflow_tasks::TaskInboxFilter {
        status,
        history: q.history,
        workflow_id: q.workflow_id,
        run_id: q.run_id,
        subject_kind,
        subject_id: q.subject_id,
        overdue_only: q.overdue,
        limit: q.limit.unwrap_or(100),
    };
    let rows = core_db::workflow_tasks::list_inbox(&mut tx.tx, org_id, &viewer, &filter).await?;
    let overdue_count = core_db::workflow_tasks::overdue_count(&mut tx.tx, org_id, &viewer).await?;
    tx.commit().await?;
    Ok(Json(TaskInboxResponse {
        tasks: rows.into_iter().map(TaskView::from).collect(),
        overdue_count,
    }))
}

/// GET /api/workflow-tasks/{id} — one task the caller may see.
#[utoipa::path(operation_id = "workflow_tasks_get", get, path = "/api/workflow-tasks/{id}", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = TaskView), (status = 404, description = "task not visible in scope")))]
pub async fn get_task(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<TaskView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let task = core_db::workflow_tasks::get_task(&mut tx.tx, org_id, id).await?;
    require_task_visible(&mut tx.tx, &authed.principal, &task).await?;
    tx.commit().await?;
    Ok(Json(TaskView::from(task)))
}

async fn require_task_visible(
    conn: &mut sqlx::PgConnection,
    principal: &core_domain::entities::Principal,
    task: &core_db::workflow_tasks::TaskRow,
) -> ApiResult<()> {
    if let Some(client_id) = task.client_id {
        crate::routes::clients::require_client_visible(
            &mut *conn,
            principal.user.org_id,
            client_id,
            principal,
        )
        .await?;
    }
    if !principal.is_owner_or_admin() {
        let role_names = core_db::workflow_tasks::role_names_for_user(
            &mut *conn,
            principal.user.org_id,
            principal.user.id,
        )
        .await?;
        if !workflow_tasks::entitled(
            principal.user.id,
            &role_names,
            task.assignee_user_id,
            task.assignee_role.as_deref(),
        ) {
            return Err(ApiError::NotFound);
        }
    }
    Ok(())
}

async fn require_task_entitled(
    conn: &mut sqlx::PgConnection,
    principal: &core_domain::entities::Principal,
    task: &core_db::workflow_tasks::TaskRow,
) -> ApiResult<()> {
    if let Some(client_id) = task.client_id {
        crate::routes::clients::require_client_visible(
            &mut *conn,
            principal.user.org_id,
            client_id,
            principal,
        )
        .await?;
    }
    let role_names = core_db::workflow_tasks::role_names_for_user(
        &mut *conn,
        principal.user.org_id,
        principal.user.id,
    )
    .await?;
    if !workflow_tasks::entitled(
        principal.user.id,
        &role_names,
        task.assignee_user_id,
        task.assignee_role.as_deref(),
    ) {
        return Err(ApiError::Forbidden(
            "only the task's assignee or role member may complete or waive it".into(),
        ));
    }
    Ok(())
}

async fn validate_completion_files(
    conn: &mut sqlx::PgConnection,
    principal: &core_domain::entities::Principal,
    org_id: Uuid,
    files: &[Uuid],
    scanner_installed: bool,
) -> ApiResult<()> {
    for id in files {
        let attachment = core_db::attachments::get(&mut *conn, org_id, *id)
            .await
            .map_err(|_| {
                ApiError::Validation(format!("file {id} is not an attachment in this org"))
            })?;
        if let Some(ticket_id) = attachment.ticket_id {
            let ticket = core_db::tickets::get_ticket(&mut *conn, org_id, ticket_id).await?;
            if let Some(client_id) = ticket.client_id {
                if crate::routes::clients::require_client_visible(
                    &mut *conn, org_id, client_id, principal,
                )
                .await
                .is_err()
                {
                    return Err(ApiError::Validation(format!(
                        "file {id} is outside your client scope"
                    )));
                }
            }
        }
        let admission =
            crate::routes::attachments::verdict_for(&mut *conn, org_id, &attachment.sha256).await?;
        crate::routes::attachments::check_admission(admission, scanner_installed).map_err(
            |_| {
                ApiError::Validation(format!(
                    "file {id} is quarantined or has no malware-scan verdict"
                ))
            },
        )?;
    }
    Ok(())
}

async fn enqueue_resume(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    task_id: Uuid,
) -> ApiResult<()> {
    let job = core_db::queue::NewJob {
        org_id,
        kind: WORKFLOW_RESUME_JOB.to_string(),
        payload: json!({ "op": "resume", "run_id": run_id, "task_id": task_id }),
        max_attempts: core_domain::retry::attempt_limit_i32(core_domain::retry::Subsystem::Queue),
    };
    let key = format!("workflow.resume:human_task:{task_id}");
    core_db::queue::enqueue_deduped(&mut *conn, &job, &key).await?;
    Ok(())
}

/// POST /api/workflow-tasks/{id}/complete — complete with evidence; atomic
/// on `status = 'open'`, enqueues the run wake in the same transaction.
#[utoipa::path(operation_id = "workflow_task_complete", post, path = "/api/workflow-tasks/{id}/complete", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = CompleteTaskRequest,
    responses((status = 200, body = WorkflowTaskMutationResponse), (status = 403, description = "not entitled"), (status = 404, description = "task not visible in scope"), (status = 409, description = "already closed")))]
pub async fn complete_task(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<CompleteTaskRequest>,
) -> ApiResult<Json<WorkflowTaskMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let version = req.instant.version;
    let fingerprint = json!({
        "task_id": id, "note": req.note, "fields": req.fields, "files": req.files,
    });
    let scanner_installed = crate::routes::attachments::scanner_installed(&state);
    let outcome = org_tx::with_org_tx(
        &state,
        org_id,
        user_id,
        move |mut ctx: OrgTx<'static>| async move {
            let replay = match instant::claim(
                &mut ctx,
                instant::ClaimSpec {
                    entity: "workflow_task",
                    entity_id: Some(id),
                    key: key.as_deref(),
                    fingerprint: &fingerprint,
                },
            )
            .await?
            {
                instant::InstantClaim::Replay(stored) => Some(stored),
                instant::InstantClaim::Fresh => None,
            };
            let task = core_db::workflow_tasks::get_task(&mut ctx.tx, org_id, id).await?;
            require_task_entitled(&mut ctx.tx, &authed.principal, &task).await?;
            if let Some(stored) = replay {
                return Ok((ctx, MutationOutcome::Replayed(stored)));
            }
            if task.status != TaskStatus::Open {
                return Err(ApiError::Conflict(format!(
                    "task is already {}",
                    task.status.as_str()
                )));
            }
            let now = Utc::now();
            if now >= task.expires_at {
                return Err(ApiError::Conflict("task has expired".into()));
            }
            let form: Vec<FormField> = serde_json::from_value(task.form.clone()).map_err(|e| {
                ApiError::Internal(anyhow::anyhow!("stored task form invalid: {e}"))
            })?;
            let evidence: EvidenceRules =
                serde_json::from_value(task.evidence.clone()).map_err(|e| {
                    ApiError::Internal(anyhow::anyhow!("stored task evidence invalid: {e}"))
                })?;
            let completion = TaskCompletion {
                note: req.note.clone(),
                fields: req.fields.clone(),
                files: req.files.clone(),
            };
            workflow_tasks::validate_completion(&form, &evidence, &completion)
                .map_err(ApiError::Validation)?;
            // Attachment-valued form fields are evidence too: validate every
            // referenced attachment (org, scan and client scope) alongside
            // `completion.files`.
            let mut evidence_files = req.files.clone();
            for field in &form {
                if field.kind != workflow_tasks::FormFieldKind::Attachment {
                    continue;
                }
                if let Some(items) = req.fields.get(&field.key).and_then(Value::as_array) {
                    for item in items {
                        if let Some(id) = item.as_str().and_then(|s| Uuid::parse_str(s).ok()) {
                            if !evidence_files.contains(&id) {
                                evidence_files.push(id);
                            }
                        }
                    }
                }
            }
            validate_completion_files(
                &mut ctx.tx,
                &authed.principal,
                org_id,
                &evidence_files,
                scanner_installed,
            )
            .await?;
            let files_json = serde_json::to_value(&req.files).unwrap_or_else(|_| json!([]));
            let fields_json = serde_json::to_value(&req.fields).unwrap_or_else(|_| json!({}));
            let updated = core_db::workflow_tasks::complete_task(
                &mut ctx.tx,
                org_id,
                id,
                user_id,
                req.note.as_deref(),
                &fields_json,
                &files_json,
                now,
            )
            .await
            .map_err(|e| match e {
                core_db::DbError::NotFound => {
                    ApiError::Conflict("task was closed by another actor".into())
                }
                other => other.into(),
            })?;
            enqueue_resume(&mut ctx.tx, org_id, updated.run_id, updated.id).await?;
            ctx.emit(
                types::WORKFLOW_TASK_COMPLETED,
                "workflow_task",
                Some(updated.id.to_string().as_str()),
                &json!({
                    "task_id": updated.id,
                    "run_id": updated.run_id,
                    "completed_by": user_id,
                }),
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &AuditEvent {
                    id: Uuid::now_v7(),
                    org_id,
                    actor: Actor::Human(user_id),
                    action: "workflow.task_completed".into(),
                    entity_type: Some("workflow_task".into()),
                    entity_id: Some(updated.id.to_string()),
                    detail: json!({
                        "run_id": updated.run_id,
                        "node_id": updated.node_id,
                        "files": updated.completion_files,
                        "field_keys": req.fields.keys().collect::<Vec<_>>(),
                    }),
                    ip: None,
                    occurred_at: Utc::now(),
                },
            )
            .await?;
            let view = TaskView::from(updated.clone());
            let write_seq = instant::entity_seq(
                &mut ctx,
                instant::SeqSpec {
                    entity: "workflow_task",
                    entity_id: id,
                    version,
                },
            )
            .await?;
            let write_now = Utc::now();
            let placeholder = WorkflowTaskMutationResponse {
                task: view.clone(),
                mutation: MutationMeta {
                    seq: write_seq,
                    version: write_seq,
                    updated_at: write_now,
                    before: None,
                    after: Value::Null,
                    idempotency_key: key.clone(),
                },
            };
            let mutation = instant::record(
                &mut ctx,
                instant::RecordSpec {
                    entity: "workflow_task",
                    entity_id: id,
                    op: "complete",
                    seq: write_seq,
                    before: Some(json!({ "status": "open" })),
                    after: serde_json::to_value(view.clone()).unwrap_or(Value::Null),
                    updated_at: write_now,
                    key: key.as_deref(),
                    payload: &placeholder,
                    provenance: Default::default(),
                },
            )
            .await?;
            Ok((
                ctx,
                MutationOutcome::Applied(WorkflowTaskMutationResponse {
                    task: view,
                    mutation,
                }),
            ))
        },
    )
    .await?;
    Ok(Json(outcome.into_response()?))
}

/// POST /api/workflow-tasks/{id}/waive — waive with a required reason.
#[utoipa::path(operation_id = "workflow_task_waive", post, path = "/api/workflow-tasks/{id}/waive", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = WaiveTaskRequest,
    responses((status = 200, body = WorkflowTaskMutationResponse), (status = 403, description = "not entitled"), (status = 404, description = "task not visible in scope"), (status = 409, description = "already closed")))]
pub async fn waive_task(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<WaiveTaskRequest>,
) -> ApiResult<Json<WorkflowTaskMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let version = req.instant.version;
    let reason = req.reason.trim().to_string();
    workflow_tasks::validate_waiver(&reason).map_err(ApiError::Validation)?;
    let fingerprint = json!({ "task_id": id, "reason": reason });
    let outcome = org_tx::with_org_tx(
        &state,
        org_id,
        user_id,
        move |mut ctx: OrgTx<'static>| async move {
            let replay = match instant::claim(
                &mut ctx,
                instant::ClaimSpec {
                    entity: "workflow_task",
                    entity_id: Some(id),
                    key: key.as_deref(),
                    fingerprint: &fingerprint,
                },
            )
            .await?
            {
                instant::InstantClaim::Replay(stored) => Some(stored),
                instant::InstantClaim::Fresh => None,
            };
            let task = core_db::workflow_tasks::get_task(&mut ctx.tx, org_id, id).await?;
            require_task_entitled(&mut ctx.tx, &authed.principal, &task).await?;
            if let Some(stored) = replay {
                return Ok((ctx, MutationOutcome::Replayed(stored)));
            }
            if task.status != TaskStatus::Open {
                return Err(ApiError::Conflict(format!(
                    "task is already {}",
                    task.status.as_str()
                )));
            }
            let now = Utc::now();
            let updated =
                core_db::workflow_tasks::waive_task(&mut ctx.tx, org_id, id, user_id, &reason, now)
                    .await
                    .map_err(|e| match e {
                        core_db::DbError::NotFound => {
                            ApiError::Conflict("task was closed by another actor".into())
                        }
                        other => other.into(),
                    })?;
            enqueue_resume(&mut ctx.tx, org_id, updated.run_id, updated.id).await?;
            ctx.emit(
                types::WORKFLOW_TASK_WAIVED,
                "workflow_task",
                Some(updated.id.to_string().as_str()),
                &json!({
                    "task_id": updated.id,
                    "run_id": updated.run_id,
                    "waived_by": user_id,
                    "reason": reason,
                }),
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &AuditEvent {
                    id: Uuid::now_v7(),
                    org_id,
                    actor: Actor::Human(user_id),
                    action: "workflow.task_waived".into(),
                    entity_type: Some("workflow_task".into()),
                    entity_id: Some(updated.id.to_string()),
                    detail: json!({
                        "run_id": updated.run_id,
                        "node_id": updated.node_id,
                        "reason": reason,
                    }),
                    ip: None,
                    occurred_at: Utc::now(),
                },
            )
            .await?;
            let view = TaskView::from(updated.clone());
            let write_seq = instant::entity_seq(
                &mut ctx,
                instant::SeqSpec {
                    entity: "workflow_task",
                    entity_id: id,
                    version,
                },
            )
            .await?;
            let write_now = Utc::now();
            let placeholder = WorkflowTaskMutationResponse {
                task: view.clone(),
                mutation: MutationMeta {
                    seq: write_seq,
                    version: write_seq,
                    updated_at: write_now,
                    before: None,
                    after: Value::Null,
                    idempotency_key: key.clone(),
                },
            };
            let mutation = instant::record(
                &mut ctx,
                instant::RecordSpec {
                    entity: "workflow_task",
                    entity_id: id,
                    op: "waive",
                    seq: write_seq,
                    before: Some(json!({ "status": "open" })),
                    after: serde_json::to_value(view.clone()).unwrap_or(Value::Null),
                    updated_at: write_now,
                    key: key.as_deref(),
                    payload: &placeholder,
                    provenance: Default::default(),
                },
            )
            .await?;
            Ok((
                ctx,
                MutationOutcome::Applied(WorkflowTaskMutationResponse {
                    task: view,
                    mutation,
                }),
            ))
        },
    )
    .await?;
    Ok(Json(outcome.into_response()?))
}
