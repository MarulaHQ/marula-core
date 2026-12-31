//! Workflow schedules CRUD and slot ledger (issue #525).
//!
//! A schedule attaches a typed cadence (daily/weekly/monthly at a wall-clock
//! time in an IANA timezone) to one scheduled workflow document, either
//! org-wide or scoped to one subject (for example one client). The same pure
//! cadence math the worker sweep uses computes `next_run_at` here so the API
//! preview and the claim sweep can never disagree.
//!
//! Writes require the admin surface permission, validate the schedule shape
//! through core-domain, enforce ClientScope on a subject-scoped schedule,
//! audit create/update/enable/disable/delete, and take the idempotency /
//! version gate through `instant`. The sweep owns execution; this surface
//! never starts a run itself.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::instant::{self, MutationMeta, MutationOutcome, MutationParams};
use crate::org_tx::{self, OrgTx};
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::Extensions,
    Json,
};
use chrono::{DateTime, NaiveTime, Utc};
use core_domain::automations::AutomationSubjectKind;
use core_domain::entities::{Actor, AuditEvent, Principal};
use core_domain::policy::{Action, Module, Permission};
use core_domain::workflow_schedules::{
    next_run_after, ScheduleScopeKind, WorkflowScheduleSpec, WORKFLOW_SCHEDULE_TRIGGER,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

fn admin(action: Action) -> Permission {
    Permission::Matrix {
        module: Module::Admin,
        action,
    }
}

/// One schedule as the API reads it.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ScheduleView {
    pub id: Uuid,
    pub workflow_id: Uuid,
    pub name: String,
    pub cadence: String,
    /// `HH:MM:SS` wall-clock time in the schedule timezone.
    pub time_of_day: String,
    pub day_of_week: Option<i16>,
    /// 0 means the last calendar day of the month; 1..=28 is a fixed day.
    pub day_of_month: Option<i16>,
    pub timezone: String,
    pub scope_kind: String,
    pub scope_key: String,
    pub subject_kind: Option<String>,
    pub subject_id: Option<Uuid>,
    /// Typed per-schedule inputs handed to every run of this schedule.
    #[serde(default)]
    pub inputs: Value,
    pub enabled: bool,
    pub next_run_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<core_db::workflow_schedules::ScheduleRow> for ScheduleView {
    fn from(row: core_db::workflow_schedules::ScheduleRow) -> Self {
        Self {
            id: row.id,
            workflow_id: row.workflow_id,
            name: row.name,
            cadence: row.cadence,
            time_of_day: row.time_of_day.format("%H:%M:%S").to_string(),
            day_of_week: row.day_of_week,
            day_of_month: row.day_of_month,
            timezone: row.timezone,
            scope_kind: row.scope_kind,
            scope_key: row.scope_key,
            subject_kind: row.subject_kind,
            subject_id: row.subject_id,
            inputs: json!({}),
            enabled: row.enabled,
            next_run_at: row.next_run_at,
            last_run_at: row.last_run_at,
            last_error: row.last_error,
            created_by: row.created_by,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ScheduleListView {
    pub schedules: Vec<ScheduleView>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct WorkflowScheduleMutationResponse {
    pub schedule: ScheduleView,
    pub mutation: MutationMeta,
}

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct WorkflowScheduleListQuery {
    /// Only this workflow's schedules.
    #[serde(default)]
    pub workflow_id: Option<Uuid>,
    /// Only this subject kind's schedules.
    #[serde(default)]
    pub subject_kind: Option<String>,
    /// Only this subject's schedules.
    #[serde(default)]
    pub subject_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct WorkflowScheduleCreateRequest {
    pub workflow_id: Uuid,
    pub name: String,
    pub cadence: String,
    /// `HH:MM` or `HH:MM:SS` wall-clock time.
    pub time_of_day: String,
    #[serde(default)]
    pub day_of_week: Option<i16>,
    #[serde(default)]
    pub day_of_month: Option<i16>,
    pub timezone: String,
    /// `organization` (default) or `subject`.
    #[serde(default)]
    pub scope_kind: Option<String>,
    #[serde(default)]
    pub subject_kind: Option<String>,
    #[serde(default)]
    pub subject_id: Option<Uuid>,
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Typed inputs matching the workflow document's declared inputs.
    #[serde(default)]
    pub inputs: Option<Value>,
    #[serde(flatten)]
    pub instant: MutationParams,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct WorkflowScheduleUpdateRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub cadence: Option<String>,
    #[serde(default)]
    pub time_of_day: Option<String>,
    /// Present-but-null clears the day; omit to keep the stored value.
    #[serde(default, deserialize_with = "double_option")]
    pub day_of_week: Option<Option<i16>>,
    /// Present-but-null clears the day; omit to keep the stored value.
    #[serde(default, deserialize_with = "double_option")]
    pub day_of_month: Option<Option<i16>>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub scope_kind: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    pub subject_kind: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    pub subject_id: Option<Option<Uuid>>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub inputs: Option<Value>,
    #[serde(flatten)]
    pub instant: MutationParams,
}

/// Distinguishes an omitted field (`None`) from an explicit `null`
/// (`Some(None)`) so a scope change can clear a day or subject field.
fn double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

fn parse_time_of_day(raw: &str) -> Result<NaiveTime, ApiError> {
    let trimmed = raw.trim();
    NaiveTime::parse_from_str(trimmed, "%H:%M:%S")
        .or_else(|_| NaiveTime::parse_from_str(trimmed, "%H:%M"))
        .map_err(|_| ApiError::Validation(format!("time_of_day {raw:?} is not HH:MM or HH:MM:SS")))
}

fn parse_scope_kind(raw: &str) -> Result<ScheduleScopeKind, ApiError> {
    ScheduleScopeKind::parse(raw.trim()).ok_or_else(|| {
        ApiError::Validation(format!(
            "scope_kind must be organization or subject; got {raw:?}"
        ))
    })
}

fn parse_subject_kind(raw: Option<&str>) -> ApiResult<Option<AutomationSubjectKind>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(value) => AutomationSubjectKind::parse(value).map(Some).ok_or_else(|| {
            ApiError::Validation(format!(
                "subject_kind must be one of ticket, board, client, asset, user, invoice, contract, organization; got {value:?}"
            ))
        }),
    }
}

/// The workflow's declared subject must agree with the schedule's scope:
/// organization-wide workflows take organization schedules, subject
/// workflows take a subject schedule of the same kind.
pub(crate) fn scope_matches_workflow(
    workflow_subject: AutomationSubjectKind,
    spec: &WorkflowScheduleSpec,
) -> ApiResult<()> {
    match spec.scope_kind {
        ScheduleScopeKind::Organization => {
            if workflow_subject != AutomationSubjectKind::Organization {
                return Err(ApiError::Validation(format!(
                    "workflow acts on subject kind {}; schedule scope_kind must be subject with that kind",
                    workflow_subject.as_str()
                )));
            }
        }
        ScheduleScopeKind::Subject => {
            if workflow_subject == AutomationSubjectKind::Organization {
                return Err(ApiError::Validation(
                    "workflow is organization-wide; schedule scope_kind must be organization"
                        .into(),
                ));
            }
            if spec.subject_kind != Some(workflow_subject) {
                return Err(ApiError::Validation(format!(
                    "schedule subject_kind must match the workflow subject_kind {}",
                    workflow_subject.as_str()
                )));
            }
        }
    }
    Ok(())
}

async fn validate_subject_scope(
    conn: &mut sqlx::PgConnection,
    principal: &Principal,
    org_id: Uuid,
    spec: &WorkflowScheduleSpec,
    allow_missing_owner_cleanup: bool,
) -> ApiResult<()> {
    if spec.scope_kind != ScheduleScopeKind::Subject {
        return Ok(());
    }
    let kind = spec
        .subject_kind
        .ok_or_else(|| ApiError::Validation("subject kind is required".into()))?;
    let subject_id = spec
        .subject_id
        .ok_or_else(|| ApiError::Validation("subject_id is required".into()))?;
    let resolved = match core_db::workflow_subjects::resolve_subject(
        &mut *conn,
        org_id,
        kind,
        Some(subject_id),
    )
    .await
    {
        Ok(resolved) => resolved,
        Err(core_db::DbError::NotFound)
            if allow_missing_owner_cleanup && principal.is_owner_or_admin() =>
        {
            // A deleted subject leaves its schedule orphaned. Owners and
            // admins may still read, disable or delete that schedule so
            // the sweep stops firing jobs against a missing record; a
            // replacement subject still needs the normal scope check.
            return Ok(());
        }
        Err(core_db::DbError::NotFound) => return Err(ApiError::NotFound),
        Err(error) => return Err(error.into()),
    };
    if let Some(client_id) = resolved.client_id {
        crate::routes::clients::require_client_visible(&mut *conn, org_id, client_id, principal)
            .await?;
    }
    Ok(())
}

/// A scheduled job carries no operator inputs, so a workflow with a required
/// input that has no default cannot run on a schedule. Refuse to save/enable
/// a schedule that the worker would only dead-letter at its first slot.
pub(crate) fn validate_scheduled_document(
    doc: &core_domain::workflow_document::WorkflowDocument,
) -> ApiResult<()> {
    core_domain::workflow_subjects::validate_inputs(&doc.inputs, Some(&json!({}))).map_err(
        |e| {
            ApiError::Validation(format!(
                "workflow declares required inputs a scheduled run cannot supply: {e}"
            ))
        },
    )?;
    Ok(())
}

fn validate_scheduled_inputs(
    workflow: &core_db::automations::WorkflowDocumentRecord,
) -> ApiResult<()> {
    let doc = core_domain::workflow_document::WorkflowDocument::parse(&workflow.definition)
        .map_err(|e| ApiError::Validation(format!("workflow document does not validate: {e}")))?;
    validate_scheduled_document(&doc)
}

fn validate_scheduled_inputs_value(
    workflow: &core_db::automations::WorkflowDocumentRecord,
    inputs: &Value,
) -> ApiResult<()> {
    let doc = core_domain::workflow_document::WorkflowDocument::parse(&workflow.definition)
        .map_err(|e| ApiError::Validation(format!("workflow document does not validate: {e}")))?;
    if !inputs.is_object() {
        return Err(ApiError::Validation(
            "schedule inputs must be a JSON object".into(),
        ));
    }
    core_domain::workflow_subjects::validate_inputs(&doc.inputs, Some(inputs))
        .map_err(|e| ApiError::Validation(format!("schedule inputs are invalid: {e}")))?;
    Ok(())
}

/// Encodes omitted vs explicitly-null for a double-option field in an
/// idempotency fingerprint, so reusing a key with a different payload is a
/// conflict instead of a silent replay.
fn fingerprint_double_option<T: Serialize>(value: &Option<Option<T>>) -> Value {
    match value {
        None => json!({ "present": false }),
        Some(None) => json!({ "present": true, "value": null }),
        Some(Some(inner)) => json!({ "present": true, "value": inner }),
    }
}

async fn require_scheduled_workflow(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
) -> ApiResult<core_db::automations::WorkflowDocumentRecord> {
    let record = core_db::automations::get_workflow_document(&mut *conn, org_id, workflow_id)
        .await
        .map_err(|e| match e {
            core_db::DbError::NotFound => ApiError::NotFound,
            other => other.into(),
        })?;
    if record.trigger_event != WORKFLOW_SCHEDULE_TRIGGER {
        return Err(ApiError::Validation(format!(
            "workflow trigger_event must be {} to attach a schedule; got {:?}",
            WORKFLOW_SCHEDULE_TRIGGER, record.trigger_event
        )));
    }
    Ok(record)
}

fn schedule_view(row: core_db::workflow_schedules::ScheduleRow) -> ScheduleView {
    ScheduleView::from(row)
}

/// GET /api/workflows/schedules — the org's schedules, optionally filtered.
#[utoipa::path(operation_id = "workflow_schedules_list", get, path = "/api/workflows/schedules", tag = "workflows", security(("bearer" = [])),
    params(WorkflowScheduleListQuery),
    responses((status = 200, body = ScheduleListView)))]
pub async fn list(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<WorkflowScheduleListQuery>,
) -> ApiResult<Json<ScheduleListView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    let org_id = authed.principal.user.org_id;
    let subject_kind = parse_subject_kind(q.subject_kind.as_deref())?;
    let mut tx = org_tx::begin(&state, org_id, authed.principal.user.id).await?;
    let rows = match q.workflow_id {
        Some(workflow_id) => {
            core_db::workflow_schedules::list_for_workflow(&mut tx.tx, org_id, workflow_id).await?
        }
        None => core_db::workflow_schedules::list_for_org(&mut tx.tx, org_id).await?,
    };
    // A subject-scoped schedule outside the caller's ClientScope is hidden,
    // the same read rule tasks and manual runs apply.
    let mut visible = Vec::new();
    for row in rows {
        if let Some(filter_kind) = subject_kind {
            if row.subject_kind.as_deref() != Some(filter_kind.as_str()) {
                continue;
            }
        }
        if let Some(filter_id) = q.subject_id {
            if row.subject_id != Some(filter_id) {
                continue;
            }
        }
        if row.scope_kind == "subject" {
            let spec = match row.spec() {
                Ok(spec) => spec,
                Err(_) => continue,
            };
            if validate_subject_scope(&mut tx.tx, &authed.principal, org_id, &spec, true)
                .await
                .is_err()
            {
                continue;
            }
        }
        let mut view = schedule_view(row);
        view.inputs = core_db::workflow_schedules::get_inputs(&mut tx.tx, org_id, view.id)
            .await
            .unwrap_or_else(|_| json!({}));
        visible.push(view);
    }
    tx.commit().await?;
    Ok(Json(ScheduleListView { schedules: visible }))
}

/// GET /api/workflows/schedules/{id}
#[utoipa::path(operation_id = "workflow_schedules_get", get, path = "/api/workflows/schedules/{id}", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ScheduleView),
              (status = 404, description = "schedule not visible in scope")))]
pub async fn get(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ScheduleView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    let org_id = authed.principal.user.org_id;
    let mut tx = org_tx::begin(&state, org_id, authed.principal.user.id).await?;
    let row = core_db::workflow_schedules::get(&mut tx.tx, org_id, id).await?;
    let spec = row
        .spec()
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?;
    validate_subject_scope(&mut tx.tx, &authed.principal, org_id, &spec, true).await?;
    let mut view = schedule_view(row);
    view.inputs = core_db::workflow_schedules::get_inputs(&mut tx.tx, org_id, view.id)
        .await
        .unwrap_or_else(|_| json!({}));
    tx.commit().await?;
    Ok(Json(view))
}

/// POST /api/workflows/schedules — create one schedule for a scheduled
/// workflow and scope; duplicate scope is a typed 409.
#[utoipa::path(operation_id = "workflow_schedules_create", post, path = "/api/workflows/schedules", tag = "workflows", security(("bearer" = [])),
    request_body = WorkflowScheduleCreateRequest,
    responses((status = 200, body = WorkflowScheduleMutationResponse),
              (status = 403, description = "subject outside ClientScope or admin permission missing"),
              (status = 404, description = "workflow or subject not found"),
              (status = 409, description = "a schedule already exists for this workflow and scope"),
              (status = 422, description = "invalid schedule shape or workflow trigger")))]
pub async fn create(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<WorkflowScheduleCreateRequest>,
) -> ApiResult<Json<WorkflowScheduleMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Create))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::Validation("schedule name is required".into()));
    }
    if name.chars().count() > 200 {
        return Err(ApiError::Validation(
            "schedule name must be at most 200 characters".into(),
        ));
    }
    let scope_kind = match req.scope_kind.as_deref() {
        Some(raw) => parse_scope_kind(raw)?.as_str().to_string(),
        None => "organization".to_string(),
    };
    let subject_kind = parse_subject_kind(req.subject_kind.as_deref())?;
    let spec = WorkflowScheduleSpec::new(
        &req.cadence,
        &req.time_of_day,
        req.day_of_week,
        req.day_of_month,
        &req.timezone,
        &scope_kind,
        subject_kind.map(|k| k.as_str()),
        req.subject_id,
    )
    .map_err(|e| ApiError::Validation(e.to_string()))?;
    let time_of_day = parse_time_of_day(&req.time_of_day)?;
    let enabled = req.enabled.unwrap_or(true);
    let key = req.instant.idempotency_key.clone();
    let version = req.instant.version;
    let fingerprint = json!({
        "workflow_id": req.workflow_id,
        "name": name,
        "cadence": req.cadence,
        "time_of_day": req.time_of_day,
        "day_of_week": req.day_of_week,
        "day_of_month": req.day_of_month,
        "timezone": req.timezone,
        "scope_kind": scope_kind,
        "subject_kind": req.subject_kind,
        "subject_id": req.subject_id,
        "enabled": enabled,
        "inputs": req.inputs,
    });
    let outcome = org_tx::with_org_tx(
        &state,
        org_id,
        user_id,
        move |mut ctx: OrgTx<'static>| async move {
            match instant::claim(
                &mut ctx,
                instant::ClaimSpec {
                    entity: "workflow_schedule",
                    entity_id: None,
                    key: key.as_deref(),
                    fingerprint: &fingerprint,
                },
            )
            .await?
            {
                instant::InstantClaim::Replay(stored) => {
                    return Ok((ctx, MutationOutcome::Replayed(stored)));
                }
                instant::InstantClaim::Fresh => {}
            }
            let workflow = require_scheduled_workflow(&mut ctx.tx, org_id, req.workflow_id).await?;
            scope_matches_workflow(workflow.subject_kind, &spec)?;
            let inputs = req.inputs.clone().unwrap_or_else(|| json!({}));
            validate_scheduled_inputs_value(&workflow, &inputs)?;
            validate_subject_scope(&mut ctx.tx, &authed.principal, org_id, &spec, false).await?;
            let now = Utc::now();
            let next_run_at =
                next_run_after(&spec, now).map_err(|e| ApiError::Validation(e.to_string()))?;
            let id = Uuid::now_v7();
            let fields = core_db::workflow_schedules::ScheduleFields {
                workflow_id: req.workflow_id,
                name: name.clone(),
                cadence: spec.cadence.as_str().to_string(),
                time_of_day,
                day_of_week: spec.day_of_week,
                day_of_month: spec.day_of_month,
                timezone: spec.timezone.clone(),
                scope_kind: spec.scope_kind.as_str().to_string(),
                scope_key: spec.scope_key(),
                subject_kind: spec.subject_kind.map(|k| k.as_str().to_string()),
                subject_id: spec.subject_id,
                enabled,
                next_run_at,
            };
            let row =
                core_db::workflow_schedules::insert(&mut ctx.tx, id, org_id, user_id, &fields)
                    .await?;
            if inputs.as_object().map(|m| !m.is_empty()).unwrap_or(false) {
                core_db::workflow_schedules::set_inputs(&mut ctx.tx, org_id, id, &inputs).await?;
            }
            let mut view = schedule_view(row);
            view.inputs = inputs;
            core_db::audit::insert(
                &mut *ctx.tx,
                &AuditEvent {
                    id: Uuid::now_v7(),
                    org_id,
                    actor: Actor::Human(user_id),
                    action: "workflow_schedule.created".into(),
                    entity_type: Some("workflow_schedule".into()),
                    entity_id: Some(id.to_string()),
                    detail: json!({
                        "workflow_id": req.workflow_id,
                        "cadence": view.cadence,
                        "scope_kind": view.scope_kind,
                        "scope_key": view.scope_key,
                        "next_run_at": view.next_run_at,
                    }),
                    ip: None,
                    occurred_at: now,
                },
            )
            .await?;
            let write_seq = instant::entity_seq(
                &mut ctx,
                instant::SeqSpec {
                    entity: "workflow_schedule",
                    entity_id: id,
                    version,
                },
            )
            .await?;
            let write_now = Utc::now();
            let placeholder = WorkflowScheduleMutationResponse {
                schedule: view.clone(),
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
                    entity: "workflow_schedule",
                    entity_id: id,
                    op: "create",
                    seq: write_seq,
                    before: None,
                    after: serde_json::to_value(&view).unwrap_or(Value::Null),
                    updated_at: write_now,
                    key: key.as_deref(),
                    payload: &placeholder,
                    provenance: Default::default(),
                },
            )
            .await?;
            Ok((
                ctx,
                MutationOutcome::Applied(WorkflowScheduleMutationResponse {
                    schedule: view,
                    mutation,
                }),
            ))
        },
    )
    .await?;
    Ok(Json(outcome.into_response()?))
}

/// PATCH /api/workflows/schedules/{id} — update, enable or disable. A
/// schedule-defining change recomputes `next_run_at` from now; enabling a
/// disabled schedule also moves `next_run_at` forward so a stale past slot
/// is never claimed.
#[utoipa::path(operation_id = "workflow_schedules_update", patch, path = "/api/workflows/schedules/{id}", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = WorkflowScheduleUpdateRequest,
    responses((status = 200, body = WorkflowScheduleMutationResponse),
              (status = 403, description = "subject outside ClientScope or admin permission missing"),
              (status = 404, description = "schedule not visible in scope"),
              (status = 409, description = "version conflict or duplicate workflow and scope"),
              (status = 422, description = "invalid schedule shape")))]
pub async fn update(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<WorkflowScheduleUpdateRequest>,
) -> ApiResult<Json<WorkflowScheduleMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    if let Some(name) = req.name.as_deref() {
        if name.trim().is_empty() {
            return Err(ApiError::Validation("schedule name is required".into()));
        }
        if name.chars().count() > 200 {
            return Err(ApiError::Validation(
                "schedule name must be at most 200 characters".into(),
            ));
        }
    }
    let key = req.instant.idempotency_key.clone();
    let version = req.instant.version;
    let fingerprint = json!({
        "id": id,
        "name": req.name,
        "cadence": req.cadence,
        "time_of_day": req.time_of_day,
        "day_of_week": fingerprint_double_option(&req.day_of_week),
        "day_of_month": fingerprint_double_option(&req.day_of_month),
        "timezone": req.timezone,
        "scope_kind": req.scope_kind,
        "subject_kind": fingerprint_double_option(&req.subject_kind),
        "subject_id": fingerprint_double_option(&req.subject_id),
        "enabled": req.enabled,
        "inputs": req.inputs,
    });
    let outcome = org_tx::with_org_tx(
        &state,
        org_id,
        user_id,
        move |mut ctx: OrgTx<'static>| async move {
            match instant::claim(
                &mut ctx,
                instant::ClaimSpec {
                    entity: "workflow_schedule",
                    entity_id: Some(id),
                    key: key.as_deref(),
                    fingerprint: &fingerprint,
                },
            )
            .await?
            {
                instant::InstantClaim::Replay(stored) => {
                    return Ok((ctx, MutationOutcome::Replayed(stored)));
                }
                instant::InstantClaim::Fresh => {}
            }
            let current = core_db::workflow_schedules::get_for_update(&mut ctx.tx, org_id, id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
            let current_spec = current
                .spec()
                .map_err(|e| ApiError::Internal(anyhow::anyhow!("stored schedule invalid: {e}")))?;
            validate_subject_scope(&mut ctx.tx, &authed.principal, org_id, &current_spec, true)
                .await?;
            let workflow = core_db::automations::get_workflow_document(
                &mut *ctx.tx,
                org_id,
                current.workflow_id,
            )
            .await?;
            let current_inputs = core_db::workflow_schedules::get_inputs(
                &mut ctx.tx,
                org_id,
                current.id,
            )
            .await
            .unwrap_or_else(|_| json!({}));
            let inputs = req.inputs.clone().unwrap_or_else(|| current_inputs.clone());
            validate_scheduled_inputs_value(&workflow, &inputs)?;

            let name = req
                .name
                .as_deref()
                .map(str::trim)
                .map(str::to_string)
                .unwrap_or_else(|| current.name.clone());
            let cadence = req
                .cadence
                .clone()
                .unwrap_or_else(|| current.cadence.clone());
            let time_of_day_raw = req
                .time_of_day
                .clone()
                .unwrap_or_else(|| current.time_of_day.format("%H:%M:%S").to_string());
            let day_of_week = match req.day_of_week {
                Some(value) => value,
                None => current.day_of_week,
            };
            let day_of_month = match req.day_of_month {
                Some(value) => value,
                None => current.day_of_month,
            };
            let timezone = req
                .timezone
                .clone()
                .unwrap_or_else(|| current.timezone.clone());
            let scope_kind = req
                .scope_kind
                .as_deref()
                .map(parse_scope_kind)
                .transpose()?
                .map(|k| k.as_str().to_string())
                .unwrap_or_else(|| current.scope_kind.clone());
            let subject_kind = match &req.subject_kind {
                Some(value) => parse_subject_kind(value.as_deref())?,
                None => parse_subject_kind(current.subject_kind.as_deref())?,
            };
            let subject_id = match req.subject_id {
                Some(value) => value,
                None => current.subject_id,
            };
            let enabled = req.enabled.unwrap_or(current.enabled);
            let spec = WorkflowScheduleSpec::new(
                &cadence,
                &time_of_day_raw,
                day_of_week,
                day_of_month,
                &timezone,
                &scope_kind,
                subject_kind.map(|k| k.as_str()),
                subject_id,
            )
            .map_err(|e| ApiError::Validation(e.to_string()))?;
            let shape_changed = spec != current_spec;
            if enabled && (shape_changed || !current.enabled) {
                validate_scheduled_inputs(&workflow)?;
            }
            if shape_changed {
                scope_matches_workflow(workflow.subject_kind, &spec)?;
                let same_subject = spec.subject_kind == current_spec.subject_kind
                    && spec.subject_id == current_spec.subject_id;
                validate_subject_scope(&mut ctx.tx, &authed.principal, org_id, &spec, same_subject)
                    .await?;
            }
            let now = Utc::now();
            let next_run_at = if shape_changed || (!current.enabled && enabled) {
                next_run_after(&spec, now).map_err(|e| ApiError::Validation(e.to_string()))?
            } else {
                current.next_run_at
            };
            let time_of_day = parse_time_of_day(&time_of_day_raw)?;
            let fields = core_db::workflow_schedules::ScheduleFields {
                workflow_id: current.workflow_id,
                name,
                cadence: spec.cadence.as_str().to_string(),
                time_of_day,
                day_of_week: spec.day_of_week,
                day_of_month: spec.day_of_month,
                timezone: spec.timezone.clone(),
                scope_kind: spec.scope_kind.as_str().to_string(),
                scope_key: spec.scope_key(),
                subject_kind: spec.subject_kind.map(|k| k.as_str().to_string()),
                subject_id: spec.subject_id,
                enabled,
                next_run_at,
            };
            let before = serde_json::to_value(ScheduleView::from(current.clone())).ok();
            let row = core_db::workflow_schedules::update(&mut ctx.tx, org_id, id, &fields).await?;
            if req.inputs.is_some() {
                core_db::workflow_schedules::set_inputs(&mut ctx.tx, org_id, id, &inputs).await?;
            }
            let mut view = schedule_view(row);
            view.inputs = inputs;
            let action = if enabled != current.enabled {
                if enabled {
                    "workflow_schedule.enabled"
                } else {
                    "workflow_schedule.disabled"
                }
            } else {
                "workflow_schedule.updated"
            };
            core_db::audit::insert(
                &mut *ctx.tx,
                &AuditEvent {
                    id: Uuid::now_v7(),
                    org_id,
                    actor: Actor::Human(user_id),
                    action: action.into(),
                    entity_type: Some("workflow_schedule".into()),
                    entity_id: Some(id.to_string()),
                    detail: json!({
                        "workflow_id": view.workflow_id,
                        "enabled": view.enabled,
                        "shape_changed": shape_changed,
                        "next_run_at": view.next_run_at,
                    }),
                    ip: None,
                    occurred_at: now,
                },
            )
            .await?;
            let write_seq = instant::entity_seq(
                &mut ctx,
                instant::SeqSpec {
                    entity: "workflow_schedule",
                    entity_id: id,
                    version,
                },
            )
            .await?;
            let write_now = Utc::now();
            let placeholder = WorkflowScheduleMutationResponse {
                schedule: view.clone(),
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
                    entity: "workflow_schedule",
                    entity_id: id,
                    op: "update",
                    seq: write_seq,
                    before,
                    after: serde_json::to_value(&view).unwrap_or(Value::Null),
                    updated_at: write_now,
                    key: key.as_deref(),
                    payload: &placeholder,
                    provenance: Default::default(),
                },
            )
            .await?;
            Ok((
                ctx,
                MutationOutcome::Applied(WorkflowScheduleMutationResponse {
                    schedule: view,
                    mutation,
                }),
            ))
        },
    )
    .await?;
    Ok(Json(outcome.into_response()?))
}

/// DELETE /api/workflows/schedules/{id} — audited removal; the ledger rows
/// cascade with the schedule.
#[utoipa::path(operation_id = "workflow_schedules_delete", delete, path = "/api/workflows/schedules/{id}", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = serde_json::Value),
              (status = 404, description = "schedule not visible in scope")))]
pub async fn delete(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        let current = core_db::workflow_schedules::get_for_update(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let current_spec = current
            .spec()
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("stored schedule invalid: {e}")))?;
        validate_subject_scope(&mut ctx.tx, &authed.principal, org_id, &current_spec, true).await?;
        core_db::workflow_schedules::delete(&mut ctx.tx, org_id, id).await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: "workflow_schedule.deleted".into(),
                entity_type: Some("workflow_schedule".into()),
                entity_id: Some(id.to_string()),
                detail: json!({
                    "workflow_id": current.workflow_id,
                    "scope_key": current.scope_key,
                }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;
        Ok((ctx, json!({ "deleted": true, "id": id })))
    })
    .await
    .map(Json)
}

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct ScheduleRunsQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ScheduleRunsResponse {
    /// Per-slot ledger rows, newest slot first.
    pub runs: Vec<Value>,
}

/// GET /api/workflows/schedules/{id}/runs — the per-slot ledger.
#[utoipa::path(operation_id = "workflow_schedules_runs", get, path = "/api/workflows/schedules/{id}/runs", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path), ScheduleRunsQuery),
    responses((status = 200, body = ScheduleRunsResponse),
              (status = 404, description = "schedule not visible in scope")))]
pub async fn list_runs(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Query(q): Query<ScheduleRunsQuery>,
) -> ApiResult<Json<ScheduleRunsResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    let org_id = authed.principal.user.org_id;
    let mut tx = org_tx::begin(&state, org_id, authed.principal.user.id).await?;
    let schedule = core_db::workflow_schedules::get(&mut tx.tx, org_id, id).await?;
    let spec = schedule
        .spec()
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?;
    validate_subject_scope(&mut tx.tx, &authed.principal, org_id, &spec, true).await?;
    let runs =
        core_db::workflow_schedules::list_slot_runs(&mut tx.tx, org_id, id, q.limit.unwrap_or(50))
            .await?;
    tx.commit().await?;
    Ok(Json(ScheduleRunsResponse { runs }))
}
