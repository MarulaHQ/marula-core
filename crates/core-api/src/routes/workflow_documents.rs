//! Workflow document authoring (the private build tracker Wave 43 lane 16,
//! `p43-workflow-canvas`).
//!
//! Purpose: admin-gated CRUD over the multi-step workflow DOCUMENTS a canvas
//! edits — the `automation_rules` rows whose `definition` is set. Reads list
//! and fetch a document; writes validate the document through core-domain
//! (`WorkflowDocument::parse`) BEFORE storage, so a stored document is always
//! runnable, and emit the config-change event in the SAME transaction, so the
//! executor sees one consistent stream.
//!
//! Non-purpose: no execution (the executor owns runs), no simple-tier rule
//! editing (that is `sla_admin`, over rows whose `definition` is NULL), and no
//! document semantics (core-domain `workflow_document` owns parsing and
//! every author-time refusal).

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::org_tx;
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    http::Extensions,
    Json,
};
use core_db::automations::{WorkflowDocumentRecord, WorkflowRulePatch};
use core_domain::automations::AutomationSubjectKind;
use core_domain::entities::Actor;
use core_domain::entities::Principal;
use core_domain::events::{is_engine_lifecycle_event, types};
use core_domain::policy::{Action, Module, Permission};
use core_domain::settings::WORKFLOW_DISABLED_NODE_KINDS;
use core_domain::workflow_document::{OrgNodePolicy, WorkflowDocument};
use core_domain::workflow_subjects::WorkflowTriggerFilter;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

/// Admin-surface permission helper, the same shape the SLA and automation
/// admin routes use: authoring is operator tooling, not a per-board read.
fn admin(action: Action) -> Permission {
    Permission::Matrix {
        module: Module::Admin,
        action,
    }
}

/// A workflow document as the canvas reads it. `revision` is the document
/// version the executor records on each run.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct WorkflowDocumentView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub name: String,
    pub enabled: bool,
    pub trigger_event: String,
    pub revision: i32,
    /// The closed subject kind the workflow runs against.
    pub subject_kind: String,
    /// Closed trigger filter: board/client/exact event payload fields.
    #[schema(value_type = Object)]
    pub trigger_filter: serde_json::Value,
    /// The workflow owner/author every node executes as.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub created_by: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub owner_user_id: Option<Uuid>,
    /// `deterministic` (no AI node) or `ai_augmented` (named AI steps).
    pub execution_mode: String,
    pub uses_ai: bool,
    /// AI steps and their required surfaces.
    pub ai_nodes: Vec<serde_json::Value>,
    #[schema(value_type = Object)]
    pub definition: serde_json::Value,
    // --- template lineage / lifecycle (#539) -----------------------------
    pub template_key: Option<String>,
    pub template_version: Option<i32>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub forked_from: Option<Uuid>,
    pub archived_at: Option<chrono::DateTime<chrono::Utc>>,
    pub paused_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Effective lifecycle state: draft/disabled, active, needs_setup,
    /// paused, update_available, blocked, or archived.
    pub lifecycle_state: String,
    pub setup_missing: Vec<String>,
    pub update_available: bool,
    pub blocked_reason: Option<String>,
    pub latest_template_version: Option<i32>,
}

pub(crate) fn document_view(rec: WorkflowDocumentRecord) -> WorkflowDocumentView {
    let meta = WorkflowDocument::parse(&rec.definition)
        .map(|doc| doc.execution_metadata())
        .unwrap_or_else(|_| json!({ "mode": "deterministic", "uses_ai": false, "ai_nodes": [] }));
    let execution_mode = meta
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("deterministic")
        .to_string();
    let uses_ai = meta
        .get("uses_ai")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ai_nodes = meta
        .get("ai_nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    WorkflowDocumentView {
        id: rec.id,
        name: rec.name,
        enabled: rec.enabled,
        trigger_event: rec.trigger_event,
        revision: rec.revision,
        subject_kind: rec.subject_kind.as_str().to_string(),
        trigger_filter: rec.trigger_filter,
        created_by: rec.created_by,
        owner_user_id: rec.created_by,
        execution_mode,
        uses_ai,
        ai_nodes,
        definition: rec.definition,
        template_key: rec.template_key,
        template_version: rec.template_version,
        forked_from: rec.forked_from,
        archived_at: rec.archived_at,
        paused_at: rec.paused_at,
        lifecycle_state: if rec.archived_at.is_some() {
            "archived".to_string()
        } else if !rec.enabled {
            if rec.paused_at.is_some() {
                "paused".to_string()
            } else {
                "draft".to_string()
            }
        } else {
            "active".to_string()
        },
        setup_missing: Vec::new(),
        update_available: false,
        blocked_reason: None,
        latest_template_version: None,
    }
}

/// Loads the template readiness/lifecycle view for one workflow inside an
/// org-bound transaction.
pub(crate) async fn enrich_view(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    view: &mut WorkflowDocumentView,
) -> ApiResult<()> {
    crate::routes::workflow_templates::enrich_document_view(conn, org_id, view).await
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct WorkflowDocumentListView {
    pub documents: Vec<WorkflowDocumentView>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateWorkflowDocumentRequest {
    pub name: String,
    /// Domain event type the document is triggered by, e.g. "ticket.created".
    pub trigger_event: String,
    /// `"ticket"` or `"board"`; omitted means `"ticket"` (the simple tier's
    /// default). A board-subject document runs against events with no ticket.
    pub subject_kind: Option<String>,
    /// Closed trigger filter (board/client/exact event payload fields).
    #[serde(default)]
    pub trigger_filter: Option<serde_json::Value>,
    /// The workflow document (see WorkflowDocument schema); parsed and
    /// validated before storage.
    pub definition: serde_json::Value,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct UpdateWorkflowDocumentRequest {
    pub name: Option<String>,
    pub trigger_event: Option<String>,
    /// Replacing the document advances the revision by one.
    pub definition: Option<serde_json::Value>,
    pub enabled: Option<bool>,
    pub subject_kind: Option<String>,
    #[serde(default)]
    pub trigger_filter: Option<serde_json::Value>,
    /// Transfer ownership/authority to another active member (audited).
    #[serde(default)]
    pub owner_user_id: Option<Uuid>,
    /// Optimistic concurrency guard for document saves: refuse the write when
    /// the stored revision has moved since the editor read it.
    #[serde(default)]
    pub expected_revision: Option<i32>,
}

/// Parses and validates a document through core-domain. Every author-time
/// refusal is surfaced as a validation error rather than stored.
pub(crate) fn validate_definition(definition: &serde_json::Value) -> ApiResult<WorkflowDocument> {
    WorkflowDocument::parse(definition)
        .map_err(|e| ApiError::Validation(format!("workflow document does not validate: {e}")))
}

/// The org's node-kind switch, read from the org-scope setting
/// ([`WORKFLOW_DISABLED_NODE_KINDS`]). Defaults-first: no stored value means
/// every executable kind is enabled, exactly as the registry declares it.
pub(crate) async fn org_node_policy(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
) -> ApiResult<OrgNodePolicy> {
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, user_id)
        .await
        .map_err(ApiError::from)?;
    let raw =
        core_db::settings::get_org_value(&mut *tx, org_id, WORKFLOW_DISABLED_NODE_KINDS).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(OrgNodePolicy::from_setting(raw.as_ref()))
}

/// The publish-time authority gate (Wave 56, `p56-node-authority`): a graph may
/// only carry node kinds the org enables, and a PRIVILEGED kind — one that
/// writes a record or calls an effect — additionally needs the author to hold
/// that kind's authority. Without this, hand-picking node kinds let a document
/// carry authority its author never held, because the only gate on publish was
/// `admin:edit`.
///
/// A refusal is a 403 that names the node: the document is refused, never
/// stored half-checked. The executor re-applies the same rule at run time.
pub(crate) fn gate_authority(
    doc: &WorkflowDocument,
    principal: &Principal,
    org: &OrgNodePolicy,
) -> ApiResult<()> {
    doc.validate_authority(&principal.permissions, org)
        .map_err(|e| ApiError::Forbidden(e.to_string()))
}

/// Maps the request's `subject_kind` through the domain enum, rejecting an
/// unrecognized value rather than silently coercing it to a ticket subject
/// (the CHECK constraint admits only `ticket`/`board`).
fn subject_kind_of(raw: Option<&str>) -> ApiResult<AutomationSubjectKind> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(AutomationSubjectKind::Ticket),
        Some(value) => AutomationSubjectKind::parse(value).ok_or_else(|| {
            ApiError::Validation(format!(
                "subject_kind must be one of ticket, board, client, asset, user, invoice, contract, organization; got {value:?}"
            ))
        }),
    }
}

/// Validates a closed trigger filter, returning the JSON that is stored.
fn trigger_filter_of(raw: Option<&Value>) -> ApiResult<Value> {
    let Some(raw) = raw else {
        return Ok(json!({}));
    };
    let filter = WorkflowTriggerFilter::from_value(Some(raw)).map_err(ApiError::Validation)?;
    serde_json::to_value(filter)
        .map_err(|e| ApiError::Validation(format!("trigger_filter cannot serialize: {e}")))
}

/// GET /api/workflows/documents
#[utoipa::path(operation_id = "workflow_documents_list", get, path = "/api/workflows/documents", tag = "workflows", security(("bearer" = [])),
    responses((status = 200, body = WorkflowDocumentListView)))]
pub async fn list(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<WorkflowDocumentListView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let rows =
        core_db::automations::list_workflow_documents(&mut *tx, authed.principal.user.org_id)
            .await?;
    let org_id = authed.principal.user.org_id;
    let preload = crate::routes::workflow_templates::preload_enrichment(&mut tx, org_id).await?;
    let mut documents = Vec::with_capacity(rows.len());
    for row in rows {
        let mut view = document_view(row);
        crate::routes::workflow_templates::enrich_document_view_with(
            &mut tx, org_id, &mut view, &preload,
        )
        .await?;
        documents.push(view);
    }
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(WorkflowDocumentListView { documents }))
}

/// GET /api/workflows/documents/{id}
#[utoipa::path(operation_id = "workflow_documents_get", get, path = "/api/workflows/documents/{id}", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = WorkflowDocumentView),
              (status = 404, description = "document not visible in scope")))]
pub async fn get(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let rec =
        core_db::automations::get_workflow_document(&mut *tx, authed.principal.user.org_id, id)
            .await?;
    let mut view = document_view(rec);
    enrich_view(&mut tx, authed.principal.user.org_id, &mut view).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(view))
}

/// POST /api/workflows/documents — the document is validated before storage
/// (see [`validate_definition`]); the row is created as revision 1.
#[utoipa::path(operation_id = "workflow_documents_create", post, path = "/api/workflows/documents", tag = "workflows", security(("bearer" = [])),
    request_body = CreateWorkflowDocumentRequest,
    responses((status = 200, body = WorkflowDocumentView)))]
pub async fn create(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<CreateWorkflowDocumentRequest>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Create))?;
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::Validation(
            "workflow document name is required".into(),
        ));
    }
    let trigger_event = req.trigger_event.trim().to_string();
    if trigger_event.is_empty() {
        return Err(ApiError::Validation("trigger_event is required".into()));
    }
    if is_engine_lifecycle_event(&trigger_event) {
        return Err(ApiError::Validation(format!(
            "trigger_event {trigger_event:?} is an engine lifecycle event and cannot start a workflow"
        )));
    }
    let doc = validate_definition(&req.definition)?;
    let subject_kind = subject_kind_of(req.subject_kind.as_deref())?;
    let trigger_filter = trigger_filter_of(req.trigger_filter.as_ref())?;

    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let policy = org_node_policy(&state, org_id, user_id).await?;
    gate_authority(&doc, &authed.principal, &policy)?;
    let id = Uuid::now_v7();
    let saved = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let rec = core_db::automations::insert_workflow_with_filter(
            &mut *ctx.tx,
            id,
            org_id,
            Some(user_id),
            &name,
            &trigger_event,
            subject_kind,
            trigger_filter,
            req.definition.clone(),
        )
        .await?;
        ctx.emit(
            types::AUTOMATION_RULE_UPDATED,
            "automation_rule",
            Some(rec.id.to_string().as_str()),
            &serde_json::json!({ "rule_id": rec.id }),
        )
        .await?;
        Ok((ctx, rec))
    })
    .await?;
    let mut view = document_view(saved);
    enrich_view_with_state(&state, org_id, user_id, &mut view).await?;
    Ok(Json(view))
}

pub(crate) async fn enrich_view_with_state(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    view: &mut WorkflowDocumentView,
) -> ApiResult<()> {
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, user_id)
        .await
        .map_err(ApiError::from)?;
    enrich_view(&mut tx, org_id, view).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(())
}

/// PATCH /api/workflows/documents/{id} — replacing the document validates it
/// and advances the revision.
#[utoipa::path(operation_id = "workflow_documents_update", patch, path = "/api/workflows/documents/{id}", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = UpdateWorkflowDocumentRequest,
    responses((status = 200, body = WorkflowDocumentView),
              (status = 404, description = "document not visible in scope")))]
pub async fn update(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateWorkflowDocumentRequest>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let policy = org_node_policy(&state, org_id, user_id).await?;
    let new_doc = match &req.definition {
        Some(definition) => {
            let doc = validate_definition(definition)?;
            gate_authority(&doc, &authed.principal, &policy)?;
            Some(doc)
        }
        None => None,
    };
    let trigger_filter = match &req.trigger_filter {
        Some(raw) => Some(trigger_filter_of(Some(raw))?),
        None => None,
    };
    let subject_kind = req
        .subject_kind
        .as_deref()
        .map(|raw| subject_kind_of(Some(raw)))
        .transpose()?;
    let trigger_event = req
        .trigger_event
        .as_ref()
        .map(|s| s.trim().to_string())
        .map(|event| {
            if is_engine_lifecycle_event(&event) {
                Err(ApiError::Validation(format!(
                    "trigger_event {event:?} is an engine lifecycle event and cannot start a workflow"
                )))
            } else {
                Ok(event)
            }
        })
        .transpose()?;

    let patch = WorkflowRulePatch {
        name: req.name.clone(),
        trigger_event,
        definition: req.definition.clone(),
        enabled: req.enabled,
        subject_kind,
        trigger_filter,
    };
    let new_owner = req.owner_user_id;
    let saved = org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        core_db::workflow_templates::lock_workflow_row(&mut ctx.tx, org_id, id).await?;
        let current = core_db::automations::get_workflow_document(&mut *ctx.tx, org_id, id).await?;
        if let Some(expected) = req.expected_revision {
            if current.revision != expected {
                return Err(ApiError::VersionConflict {
                    expected: current.revision as i64,
                    provided: expected as i64,
                });
            }
        }
        if req.enabled == Some(true) && current.archived_at.is_some() {
            return Err(ApiError::Validation(
                "archived workflows must be restored before they can be enabled".into(),
            ));
        }
        // Transferring ownership is audited, and the new owner must be able
        // to hold the document's authority or the next run would refuse.
        if let Some(owner) = new_owner {
            if Some(owner) != current.created_by {
                if owner == Uuid::nil() {
                    return Err(ApiError::Validation(
                        "owner_user_id must be a real user".into(),
                    ));
                }
                let user = core_db::users::get_user(&mut *ctx.tx, org_id, owner)
                    .await
                    .map_err(|_| {
                        ApiError::Validation("owner_user_id names no user in this org".into())
                    })?;
                if !user.is_active {
                    return Err(ApiError::Validation(
                        "owner_user_id names an inactive user".into(),
                    ));
                }
                let roles =
                    core_db::users::effective_roles_for_user(&mut *ctx.tx, owner, org_id).await?;
                let owner_principal = crate::auth::middleware::principal_for(user, roles);
                let doc = match &new_doc {
                    Some(doc) => doc.clone(),
                    None => WorkflowDocument::parse(&current.definition).map_err(|e| {
                        ApiError::Validation(format!("stored document does not validate: {e}"))
                    })?,
                };
                gate_authority(&doc, &owner_principal, &policy)?;
                core_db::automations::set_author(&mut *ctx.tx, org_id, id, owner).await?;
                core_db::audit::insert(
                    &mut *ctx.tx,
                    &core_domain::audit::AuditEvent {
                        id: Uuid::now_v7(),
                        org_id,
                        actor: Actor::Human(user_id),
                        action: "workflow.owner_transferred".into(),
                        entity_type: Some("automation_rule".into()),
                        entity_id: Some(id.to_string()),
                        detail: json!({
                            "workflow_id": id,
                            "from_owner": current.created_by,
                            "to_owner": owner,
                        }),
                        ip: None,
                        occurred_at: chrono::Utc::now(),
                    },
                )
                .await?;
            }
        }
        // A replacement document must remain runnable by every attached
        // enabled schedule: scheduled jobs receive no operator inputs, and
        // the schedule scope must still match the workflow subject kind.
        if let Some(doc) = &new_doc {
            let schedules =
                core_db::workflow_schedules::list_for_workflow(&mut ctx.tx, org_id, id).await?;
            let enabled: Vec<_> = schedules.into_iter().filter(|s| s.enabled).collect();
            if !enabled.is_empty() {
                let effective_trigger = patch
                    .trigger_event
                    .as_deref()
                    .unwrap_or(current.trigger_event.as_str());
                if effective_trigger != core_domain::workflow_schedules::WORKFLOW_SCHEDULE_TRIGGER {
                    return Err(ApiError::Validation(format!(
                        "workflow has enabled schedules; trigger_event must remain {}",
                        core_domain::workflow_schedules::WORKFLOW_SCHEDULE_TRIGGER
                    )));
                }
                let effective_subject_kind = patch.subject_kind.unwrap_or(current.subject_kind);
                crate::routes::workflow_schedules::validate_scheduled_document(doc)?;
                for schedule in &enabled {
                    let spec = schedule
                        .spec()
                        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?;
                    crate::routes::workflow_schedules::scope_matches_workflow(
                        effective_subject_kind,
                        &spec,
                    )?;
                }
            }
        }
        let enabling = patch.enabled == Some(true);
        let rec = core_db::automations::update_workflow(&mut *ctx.tx, org_id, id, patch).await?;
        if enabling {
            let mut readiness = document_view(rec.clone());
            enrich_view(&mut ctx.tx, org_id, &mut readiness).await?;
            if !readiness.setup_missing.is_empty() {
                return Err(ApiError::Validation(format!(
                    "workflow needs setup before it can be enabled: {}",
                    readiness.setup_missing.join(", ")
                )));
            }
            if let Some(reason) = readiness.blocked_reason {
                return Err(ApiError::Forbidden(reason));
            }
        }
        if req.enabled.is_some() && current.enabled != rec.enabled {
            core_db::audit::insert(
                &mut *ctx.tx,
                &core_domain::audit::AuditEvent {
                    id: Uuid::now_v7(),
                    org_id,
                    actor: Actor::Human(user_id),
                    action: if rec.enabled {
                        "workflow.enabled".into()
                    } else {
                        "workflow.disabled".into()
                    },
                    entity_type: Some("automation_rule".into()),
                    entity_id: Some(id.to_string()),
                    detail: json!({ "workflow_id": id, "enabled": rec.enabled }),
                    ip: None,
                    occurred_at: chrono::Utc::now(),
                },
            )
            .await?;
        }
        ctx.emit(
            types::AUTOMATION_RULE_UPDATED,
            "automation_rule",
            Some(rec.id.to_string().as_str()),
            &serde_json::json!({ "rule_id": rec.id }),
        )
        .await?;
        Ok((ctx, rec))
    })
    .await?;
    let mut view = document_view(saved);
    enrich_view_with_state(&state, org_id, user_id, &mut view).await?;
    Ok(Json(view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::entities::User;

    fn author(permissions: Vec<Permission>) -> Principal {
        let org_id = Uuid::now_v7();
        Principal {
            user: User {
                id: Uuid::now_v7(),
                org_id,
                email: "author@example.test".into(),
                display_name: "author".into(),
                timezone: "UTC".into(),
                is_active: true,
                mfa_totp_secret: None,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
            },
            roles: Vec::new(),
            permissions,
        }
    }

    fn matrix(module: Module, action: Action) -> Permission {
        Permission::Matrix { module, action }
    }

    /// The graph the audit record is about: a document that writes a ticket,
    /// saved by an author whose only grant is the operator one the route
    /// already requires.
    fn ticket_graph() -> WorkflowDocument {
        WorkflowDocument::parse(&serde_json::json!({
            "version": core_domain::workflow_document::DOCUMENT_VERSION,
            "nodes": [
                { "id": "a", "node_type": "ticket.update", "params": { "fields": { "priority": "p2" } } },
                { "id": "z", "node_type": "flow.stop", "params": {} }
            ],
            "edges": [{ "from": "a", "to": "z" }]
        }))
        .expect("the document is legal")
    }

    #[test]
    fn the_publish_gate_refuses_a_privileged_node_the_author_cannot_hold() {
        let doc = ticket_graph();
        let operator = author(vec![matrix(Module::Admin, Action::Edit)]);

        match gate_authority(&doc, &operator, &OrgNodePolicy::defaults()) {
            Err(ApiError::Forbidden(message)) => {
                assert!(message.contains("\"a\""), "{message}");
                assert!(message.contains("ticket.update"), "{message}");
                assert!(message.contains("tickets:edit"), "{message}");
            }
            other => panic!("expected a 403 naming the node, got {other:?}"),
        }

        // With the node's own authority the same document publishes.
        let holder = author(vec![
            matrix(Module::Admin, Action::Edit),
            matrix(Module::Tickets, Action::Edit),
        ]);
        gate_authority(&doc, &holder, &OrgNodePolicy::defaults())
            .expect("tickets:edit is the authority ticket.update needs");
    }

    #[test]
    fn the_publish_gate_refuses_a_kind_the_org_switched_off() {
        let holder = author(vec![
            matrix(Module::Admin, Action::Edit),
            matrix(Module::Tickets, Action::Edit),
        ]);
        let org = OrgNodePolicy::from_setting(Some(&serde_json::json!("[\"ticket.update\"]")));
        match gate_authority(&ticket_graph(), &holder, &org) {
            Err(ApiError::Forbidden(message)) => {
                assert!(message.contains("switched off"), "{message}");
                assert!(message.contains("ticket.update"), "{message}");
            }
            other => panic!("expected a 403 for a switched-off kind, got {other:?}"),
        }
    }
}
