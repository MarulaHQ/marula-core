//! Workflow manual start, simulation and record-view applicability (issue #525).
//!
//! * `POST /api/workflows/documents/{id}/run` — operator Run now with typed
//!   inputs; validates the document, the subject and the inputs before
//!   anything is queued, records the starter and enqueues `workflow.resume`
//!   on the existing queue (the worker starts the run as the workflow owner
//!   under the owner's re-checked authority).
//! * `POST /api/workflows/documents/{id}/simulate` — side-effect-free preview
//!   of the steps/effects/tasks/AI calls (it records only the requested
//!   `workflow.simulated` event + audit row).
//! * `GET /api/workflows/applicable` — the workflows applicable to a record
//!   view (subject kind + closed trigger filter).

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::instant::{self, MutationMeta, MutationOutcome, MutationParams};
use crate::org_tx::{self, OrgTx};
use crate::routes::org_users::InviteInfo;
use crate::services::org_invites::parse_roles;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::Extensions,
    Json,
};
use core_db::automations::WorkflowDocumentRecord;
use core_domain::automations::AutomationSubjectKind;
use core_domain::entities::{Actor, AuditEvent, Principal};
use core_domain::events::types;
use core_domain::policy::{Action, Module, Permission};
use core_domain::settings::WORKFLOW_DISABLED_NODE_KINDS;
use core_domain::workflow_document::{OrgNodePolicy, WorkflowDocument};
use core_domain::workflow_runs::WORKFLOW_RESUME_JOB;
use core_domain::workflow_subjects::{descriptor, validate_inputs, WorkflowTriggerFilter};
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

async fn org_policy(conn: &mut sqlx::PgConnection, org_id: Uuid) -> ApiResult<OrgNodePolicy> {
    let raw =
        core_db::settings::get_org_value(&mut *conn, org_id, WORKFLOW_DISABLED_NODE_KINDS).await?;
    Ok(OrgNodePolicy::from_setting(raw.as_ref()))
}

async fn owner_principal(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    owner_id: Option<Uuid>,
) -> ApiResult<Principal> {
    let owner_id = owner_id.ok_or_else(|| {
        ApiError::Forbidden(
            "workflow has no owner/author; assign an owner before running it".into(),
        )
    })?;
    let user = core_db::users::get_user(&mut *conn, org_id, owner_id)
        .await
        .map_err(|_| ApiError::Forbidden("workflow owner is not a member of this org".into()))?;
    if !user.is_active {
        return Err(ApiError::Forbidden(
            "workflow owner is inactive; transfer ownership before running".into(),
        ));
    }
    let roles = core_db::users::effective_roles_for_user(&mut *conn, owner_id, org_id).await?;
    Ok(crate::auth::middleware::principal_for(user, roles))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ManualRunRequest {
    /// Subject kind; omitted defaults to the document's declared subject.
    #[serde(default)]
    pub subject_kind: Option<String>,
    /// Subject record id; omitted only for organization-wide workflows.
    #[serde(default)]
    pub subject_id: Option<Uuid>,
    /// Typed inputs validated against the document's declared inputs.
    #[serde(default)]
    pub inputs: Option<Value>,
    #[serde(flatten)]
    pub instant: MutationParams,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ManualRunResponse {
    pub workflow_id: Uuid,
    pub job_id: Option<Uuid>,
    pub status: String,
    pub subject_kind: String,
    pub subject_id: Option<Uuid>,
    /// Present when this start created a new invited user: the one-time
    /// setup token and expiry, shown once and never stored in the run ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<InviteInfo>,
    pub mutation: MutationMeta,
}

struct PreparedStart {
    record: WorkflowDocumentRecord,
    doc: WorkflowDocument,
    subject_kind: AutomationSubjectKind,
    subject_id: Option<Uuid>,
    snapshot: Value,
    inputs: std::collections::BTreeMap<String, Value>,
    invite: Option<InviteInfo>,
}

#[allow(clippy::too_many_arguments)]
async fn prepare_start(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    principal: &Principal,
    org_id: Uuid,
    workflow_id: Uuid,
    subject_kind_raw: Option<&str>,
    subject_id_raw: Option<Uuid>,
    inputs_raw: Option<&Value>,
    require_owner_authority: bool,
    create_missing_subject: bool,
    idempotency_key: Option<&str>,
) -> ApiResult<PreparedStart> {
    let record =
        core_db::automations::get_workflow_document(&mut *ctx.tx, org_id, workflow_id).await?;
    if record.archived_at.is_some() {
        return Err(ApiError::Validation(
            "archived workflows cannot be started; restore the workflow first".into(),
        ));
    }
    let doc = WorkflowDocument::parse(&record.definition)
        .map_err(|e| ApiError::Validation(format!("workflow document does not validate: {e}")))?;
    let policy = org_policy(&mut ctx.tx, org_id).await?;
    let owner = if require_owner_authority {
        let owner = owner_principal(&mut ctx.tx, org_id, record.created_by).await?;
        doc.validate_authority(&owner.permissions, &policy)
            .map_err(|e| ApiError::Forbidden(e.to_string()))?;
        Some(owner)
    } else {
        doc.validate_authority(&principal.permissions, &policy)
            .map_err(|e| ApiError::Forbidden(e.to_string()))?;
        None
    };
    let requested_kind = match subject_kind_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => AutomationSubjectKind::parse(raw)
            .ok_or_else(|| ApiError::Validation(format!("unknown subject_kind {raw:?}")))?,
        None => record.subject_kind,
    };
    if !doc.accepts_subject_kind(record.subject_kind, requested_kind) {
        return Err(ApiError::Validation(format!(
            "workflow acts on subject kind {}; got subject_kind {:?}",
            record.subject_kind.as_str(),
            requested_kind.as_str()
        )));
    }
    let subject_kind = requested_kind;
    let d = descriptor(subject_kind);
    require_permission(
        principal,
        Permission::Matrix {
            module: d.module,
            action: d.action,
        },
    )?;
    let can_create_subject = doc.allow_new_subject
        && matches!(
            subject_kind,
            AutomationSubjectKind::Client
                | AutomationSubjectKind::User
                | AutomationSubjectKind::Asset
        );
    if subject_kind == AutomationSubjectKind::User && doc.allow_new_subject {
        // New-hire workflows create or manage staff accounts; only a caller
        // who may invite/manage users can start one, and the run owner must
        // hold the same grant because the worker executes as that owner.
        require_permission(principal, Permission::ManageUsers)?;
        if let Some(owner) = &owner {
            require_permission(owner, Permission::ManageUsers)?;
        }
    }
    let mut subject_id = if d.requires_id {
        match subject_id_raw {
            Some(id) => Some(id),
            None if can_create_subject => None,
            None => {
                return Err(ApiError::Validation(
                    "subject_id is required for this subject kind".into(),
                ))
            }
        }
    } else {
        if subject_id_raw.is_some() {
            return Err(ApiError::Validation(
                "an organization-wide workflow carries no subject_id".into(),
            ));
        }
        None
    };
    let inputs = validate_inputs(&doc.inputs, inputs_raw).map_err(ApiError::Validation)?;
    let mut invite: Option<InviteInfo> = None;
    let snapshot = if subject_id.is_none() && d.requires_id {
        if create_missing_subject && subject_kind == AutomationSubjectKind::Asset {
            let Some(key) = idempotency_key.filter(|k| !k.trim().is_empty()) else {
                return Err(ApiError::Validation(
                    "starting this workflow for a new asset requires an idempotency_key so a retry cannot create a duplicate asset"
                        .into(),
                ));
            };
            let _ = key;
            let inputs_value = Value::Object(
                inputs
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
            let existing_asset = inputs
                .get("existing_asset_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty());
            if let Some(existing_raw) = existing_asset {
                let existing_id = Uuid::parse_str(existing_raw)
                    .map_err(|_| ApiError::Validation("existing_asset_id must be a UUID".into()))?;
                let expected_client = match inputs
                    .get("client_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    Some(raw) => Some(
                        Uuid::parse_str(raw)
                            .map_err(|_| ApiError::Validation("client_id must be a UUID".into()))?,
                    ),
                    None => None,
                };
                let asset = crate::services::asset_onboarding::link_existing_asset(
                    &mut ctx.tx,
                    org_id,
                    principal,
                    existing_id,
                    expected_client,
                )
                .await?;
                subject_id = Some(asset.id);
                core_db::audit::insert(
                    &mut *ctx.tx,
                    &core_domain::entities::AuditEvent {
                        id: Uuid::now_v7(),
                        org_id,
                        actor: core_domain::entities::Actor::Human(principal.user.id),
                        action: "asset.onboarding_linked".into(),
                        entity_type: Some("asset".into()),
                        entity_id: Some(asset.id.to_string()),
                        detail: json!({
                            "client_id": asset.client_id,
                            "via_workflow_start": true,
                        }),
                        ip: None,
                        occurred_at: chrono::Utc::now(),
                    },
                )
                .await?;
            } else {
                require_permission(
                    principal,
                    Permission::Matrix {
                        module: Module::Clients,
                        action: Action::Create,
                    },
                )?;
                let spec =
                    crate::services::asset_onboarding::spec_from_inputs(&inputs_value, None)?;
                let asset = crate::services::asset_onboarding::create_asset(
                    &mut ctx.tx,
                    org_id,
                    principal,
                    &spec,
                )
                .await?;
                core_db::outbox::insert_with_conn(
                    &mut ctx.tx,
                    Uuid::now_v7(),
                    org_id,
                    types::ASSET_CREATED,
                    "asset",
                    Some(&asset.id.to_string()),
                    &json!({
                        "asset_id": asset.id,
                        "client_id": asset.client_id,
                        "via_workflow_start": true,
                    }),
                )
                .await?;
                core_db::audit::insert(
                    &mut *ctx.tx,
                    &core_domain::entities::AuditEvent {
                        id: Uuid::now_v7(),
                        org_id,
                        actor: core_domain::entities::Actor::Human(principal.user.id),
                        action: "asset.created".into(),
                        entity_type: Some("asset".into()),
                        entity_id: Some(asset.id.to_string()),
                        detail: json!({
                            "client_id": asset.client_id,
                            "site_id": asset.site_id,
                            "tag": asset.tag,
                            "kind": asset.kind,
                            "via_workflow_start": true,
                        }),
                        ip: None,
                        occurred_at: chrono::Utc::now(),
                    },
                )
                .await?;
                subject_id = Some(asset.id);
            }
            let resolved = core_db::workflow_subjects::resolve_subject(
                &mut ctx.tx,
                org_id,
                subject_kind,
                subject_id,
            )
            .await
            .map_err(|_| ApiError::NotFound)?;
            resolved.snapshot
        } else if !create_missing_subject {
            json!({ "inputs": serde_json::to_value(&inputs).unwrap_or(Value::Null) })
        } else {
            let Some(key) = idempotency_key.filter(|k| !k.trim().is_empty()) else {
                let kind = match subject_kind {
                    AutomationSubjectKind::User => "user",
                    _ => "client",
                };
                return Err(ApiError::Validation(format!(
                    "starting this workflow for a new {kind} requires an idempotency_key so a retry cannot create a duplicate {kind}"
                )));
            };
            let _ = key;
            match subject_kind {
                AutomationSubjectKind::Client => {
                    require_permission(
                        principal,
                        Permission::Matrix {
                            module: Module::Clients,
                            action: Action::Create,
                        },
                    )?;
                    let name = inputs
                        .get("new_client_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ApiError::Validation(
                                "new_client_name is required when no subject_id is supplied".into(),
                            )
                        })?;
                    let notes = inputs
                        .get("new_client_notes")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty());
                    let today = chrono::Utc::now().date_naive();
                    let created = core_db::clients::create_client_started(
                        &mut *ctx.tx,
                        org_id,
                        Uuid::now_v7(),
                        name,
                        notes,
                        today,
                    )
                    .await?;
                    core_db::client_lifecycle::insert_event(
                        &mut *ctx.tx,
                        org_id,
                        created.id,
                        Uuid::now_v7(),
                        core_domain::entities::ClientLifecycleState::Active,
                        created.lifecycle_started_on,
                        None,
                        Some(principal.user.id),
                        "live",
                        created.created_at,
                    )
                    .await?;
                    let client =
                        core_db::clients::get_client(&mut *ctx.tx, org_id, created.id).await?;
                    core_db::outbox::insert_with_conn(
                        &mut ctx.tx,
                        Uuid::now_v7(),
                        org_id,
                        types::CLIENT_CREATED,
                        "client",
                        Some(&client.id.to_string()),
                        &serde_json::to_value(core_domain::events::ClientCreated {
                            client_id: client.id,
                            name: client.name.clone(),
                        })
                        .unwrap_or_default(),
                    )
                    .await?;
                    core_db::audit::insert(
                        &mut *ctx.tx,
                        &core_domain::entities::AuditEvent {
                            id: Uuid::now_v7(),
                            org_id,
                            actor: core_domain::entities::Actor::Human(principal.user.id),
                            action: "client.created".into(),
                            entity_type: Some("client".into()),
                            entity_id: Some(client.id.to_string()),
                            detail: json!({ "name": client.name, "via_workflow_start": true }),
                            ip: None,
                            occurred_at: chrono::Utc::now(),
                        },
                    )
                    .await?;
                    subject_id = Some(client.id);
                    let resolved = core_db::workflow_subjects::resolve_subject(
                        &mut ctx.tx,
                        org_id,
                        subject_kind,
                        subject_id,
                    )
                    .await
                    .map_err(|_| ApiError::NotFound)?;
                    resolved.snapshot
                }
                AutomationSubjectKind::User => {
                    let email = inputs
                        .get("employee_email")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ApiError::Validation(
                                "employee_email is required when no subject_id is supplied".into(),
                            )
                        })?;
                    let display_name = inputs
                        .get("employee_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ApiError::Validation(
                                "employee_name is required when no subject_id is supplied".into(),
                            )
                        })?;
                    let primary_role = inputs
                        .get("role")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            ApiError::Validation(
                                "role is required when no subject_id is supplied".into(),
                            )
                        })?;
                    let additional_roles = inputs.get("additional_roles").and_then(Value::as_str);
                    let roles = parse_roles(primary_role, additional_roles)?;
                    if let Some(manager_raw) = inputs
                        .get("manager_user_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let manager_id = Uuid::parse_str(manager_raw).map_err(|_| {
                            ApiError::Validation("manager_user_id must be a user UUID".into())
                        })?;
                        let manager = core_db::users::get_user(&mut *ctx.tx, org_id, manager_id)
                            .await
                            .map_err(|_| {
                                ApiError::Validation(
                                    "manager_user_id: the target user is unknown or inactive"
                                        .into(),
                                )
                            })?;
                        if !manager.is_active {
                            return Err(ApiError::Validation(
                                "manager_user_id: the target user is unknown or inactive".into(),
                            ));
                        }
                    }
                    let invited = crate::services::org_invites::invite_user(
                        ctx,
                        state,
                        org_id,
                        principal.user.id,
                        &principal.user.display_name,
                        email,
                        display_name,
                        &roles,
                    )
                    .await?;
                    let user_id = invited.entry.id;
                    invite = Some(InviteInfo {
                        setup_token: invited.setup_token,
                        expires_at: invited.expires_at,
                    });
                    core_db::audit::insert(
                        &mut *ctx.tx,
                        &core_domain::entities::AuditEvent {
                            id: Uuid::now_v7(),
                            org_id,
                            actor: core_domain::entities::Actor::Human(principal.user.id),
                            action: "workflow.new_hire_invited".into(),
                            entity_type: Some("user".into()),
                            entity_id: Some(user_id.to_string()),
                            detail: json!({
                                "workflow_id": workflow_id,
                                "email": invited.entry.email,
                                "roles": invited
                                    .roles
                                    .iter()
                                    .map(|role| role.as_str())
                                    .collect::<Vec<_>>(),
                                "requested_by": principal.user.id,
                                "invite_expires_at": invited.expires_at,
                                "invite_email_message_id": invited.email_message_id,
                                "via_workflow_start": true,
                            }),
                            ip: None,
                            occurred_at: chrono::Utc::now(),
                        },
                    )
                    .await?;
                    subject_id = Some(user_id);
                    let resolved = core_db::workflow_subjects::resolve_subject(
                        &mut ctx.tx,
                        org_id,
                        subject_kind,
                        subject_id,
                    )
                    .await
                    .map_err(|_| ApiError::NotFound)?;
                    resolved.snapshot
                }
                _ => {
                    return Err(ApiError::Validation(
                        "this subject kind cannot be created by a workflow start".into(),
                    ))
                }
            }
        }
    } else {
        let resolved = core_db::workflow_subjects::resolve_subject(
            &mut ctx.tx,
            org_id,
            subject_kind,
            subject_id,
        )
        .await
        .map_err(|_| ApiError::NotFound)?;
        if let Some(client_id) = resolved.client_id {
            crate::routes::clients::require_client_visible(
                &mut ctx.tx,
                org_id,
                client_id,
                principal,
            )
            .await?;
        }
        resolved.snapshot
    };
    if doc.refuses_duplicate_active()
        && core_db::workflow_runs::has_active_for_subject(
            &mut ctx.tx,
            org_id,
            workflow_id,
            subject_kind.as_str(),
            subject_id,
        )
        .await?
    {
        return Err(ApiError::Conflict(
            "workflow already has an active run for this subject".into(),
        ));
    }
    Ok(PreparedStart {
        record,
        doc,
        subject_kind,
        subject_id,
        snapshot,
        inputs,
        invite,
    })
}

/// The synthetic event payload a manual run passes to the executor: the
/// subject snapshot plus ids, the inputs, and a workflow.manual type.
fn manual_event(prep: &PreparedStart) -> Value {
    let mut event = prep.snapshot.clone();
    if let Some(obj) = event.as_object_mut() {
        obj.insert("subject_kind".into(), json!(prep.subject_kind.as_str()));
        obj.insert("subject_id".into(), json!(prep.subject_id));
        obj.insert("subject".into(), prep.snapshot.clone());
        obj.insert(
            "inputs".into(),
            serde_json::to_value(&prep.inputs).unwrap_or_else(|_| json!({})),
        );
    }
    event
}

/// POST /api/workflows/documents/{id}/run — operator Run now with inputs.
#[utoipa::path(operation_id = "workflow_document_run", post, path = "/api/workflows/documents/{id}/run", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = ManualRunRequest,
    responses((status = 200, body = ManualRunResponse),
              (status = 403, description = "owner/operator authority or ClientScope refusal"),
              (status = 404, description = "workflow or subject not visible in scope"),
              (status = 422, description = "invalid inputs, subject or document")))]
pub async fn run_manual(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ManualRunRequest>,
) -> ApiResult<Json<ManualRunResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "workflow_id": id,
        "subject_kind": req.subject_kind,
        "subject_id": req.subject_id,
        "inputs": req.inputs,
    });
    let invite_state = state.clone();
    let outcome = org_tx::with_org_tx(
        &state,
        org_id,
        user_id,
        move |mut ctx: OrgTx<'static>| async move {
            match instant::claim(
                &mut ctx,
                instant::ClaimSpec {
                    entity: "workflow_manual_run",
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
            let prep = prepare_start(
                &mut ctx,
                &invite_state,
                &authed.principal,
                org_id,
                id,
                req.subject_kind.as_deref(),
                req.subject_id,
                req.inputs.as_ref(),
                true,
                true,
                key.as_deref(),
            )
            .await?;
            let event = manual_event(&prep);
            let job = core_db::queue::NewJob {
                org_id,
                kind: WORKFLOW_RESUME_JOB.to_string(),
                payload: json!({
                    "op": "start",
                    "rule_id": id,
                    "trigger_kind": "manual",
                    "starter_user_id": user_id,
                    "subject_kind": prep.subject_kind.as_str(),
                    "subject_id": prep.subject_id,
                    "inputs": prep.inputs,
                    "event": event,
                    "event_type": "workflow.manual",
                    "event_entity": prep.subject_kind.as_str(),
                }),
                max_attempts: core_domain::retry::attempt_limit_i32(
                    core_domain::retry::Subsystem::Queue,
                ),
            };
            let job_id = if let Some(key) = key.as_deref() {
                let dedupe = format!("workflow.manual:{id}:{user_id}:{key}");
                core_db::queue::enqueue_deduped(&mut *ctx.tx, &job, &dedupe).await?
            } else {
                Some(core_db::queue::enqueue(&mut *ctx.tx, &job).await?)
            };
            core_db::audit::insert(
                &mut *ctx.tx,
                &AuditEvent {
                    id: Uuid::now_v7(),
                    org_id,
                    actor: Actor::Human(user_id),
                    action: "workflow.manual_run_requested".into(),
                    entity_type: Some("workflow_run".into()),
                    entity_id: Some(id.to_string()),
                    detail: json!({
                        "workflow_id": id,
                        "subject_kind": prep.subject_kind.as_str(),
                        "subject_id": prep.subject_id,
                        "job_id": job_id,
                    }),
                    ip: None,
                    occurred_at: chrono::Utc::now(),
                },
            )
            .await?;
            let response = ManualRunResponse {
                workflow_id: id,
                job_id,
                status: "queued".into(),
                subject_kind: prep.subject_kind.as_str().to_string(),
                subject_id: prep.subject_id,
                invite: prep.invite.clone(),
                mutation: MutationMeta {
                    seq: 0,
                    version: 0,
                    updated_at: chrono::Utc::now(),
                    before: None,
                    after: Value::Null,
                    idempotency_key: key.clone(),
                },
            };
            let write_seq = instant::entity_seq(
                &mut ctx,
                instant::SeqSpec {
                    entity: "workflow_manual_run",
                    entity_id: id,
                    version: req.instant.version,
                },
            )
            .await?;
            let write_now = chrono::Utc::now();
            let mutation = instant::record(
                &mut ctx,
                instant::RecordSpec {
                    entity: "workflow_manual_run",
                    entity_id: id,
                    op: "run",
                    seq: write_seq,
                    before: None,
                    after: serde_json::to_value(&response).unwrap_or(Value::Null),
                    updated_at: write_now,
                    key: key.as_deref(),
                    payload: &response,
                    provenance: Default::default(),
                },
            )
            .await?;
            Ok((
                ctx,
                MutationOutcome::Applied(ManualRunResponse {
                    mutation,
                    ..response
                }),
            ))
        },
    )
    .await?;
    Ok(Json(outcome.into_response()?))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SimulateWorkflowRequest {
    #[serde(default)]
    pub subject_kind: Option<String>,
    #[serde(default)]
    pub subject_id: Option<Uuid>,
    #[serde(default)]
    pub inputs: Option<Value>,
    /// Mark AI steps as explicitly requested in the preview metadata;
    /// simulation still never calls a model (it is side-effect-free).
    #[serde(default)]
    pub include_ai: bool,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct SimulationResponse {
    pub workflow_id: Uuid,
    pub subject_kind: String,
    pub subject_id: Option<Uuid>,
    pub mode: String,
    pub uses_ai: bool,
    #[schema(value_type = Vec<Object>)]
    pub steps: Vec<core_domain::workflow_sim::SimStep>,
    pub effects: Vec<Value>,
    pub human_tasks: Vec<Value>,
    pub ai_steps: Vec<Value>,
    pub warnings: Vec<String>,
}

/// POST /api/workflows/documents/{id}/simulate — side-effect-free preview.
#[utoipa::path(operation_id = "workflow_document_simulate", post, path = "/api/workflows/documents/{id}/simulate", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = SimulateWorkflowRequest,
    responses((status = 200, body = SimulationResponse),
              (status = 403, description = "document authority or subject visibility refusal"),
              (status = 404, description = "workflow or subject not visible in scope"),
              (status = 422, description = "invalid document, subject or inputs")))]
pub async fn simulate(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<SimulateWorkflowRequest>,
) -> ApiResult<Json<SimulationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let sim_state = state.clone();
    let outcome = org_tx::with_org_tx(
        &state,
        org_id,
        user_id,
        move |mut ctx: OrgTx<'static>| async move {
            let prep = prepare_start(
                &mut ctx,
                &sim_state,
                &authed.principal,
                org_id,
                id,
                req.subject_kind.as_deref(),
                req.subject_id,
                req.inputs.as_ref(),
                true,
                false,
                None,
            )
            .await?;
            let event = manual_event(&prep);
            let now = chrono::Utc::now();
            let sim = core_domain::workflow_sim::simulate(
                &prep.doc,
                &event,
                &prep.snapshot,
                &prep.inputs,
                req.include_ai,
                now,
            );
            ctx.emit(
                types::WORKFLOW_SIMULATED,
                "workflow",
                Some(prep.record.id.to_string().as_str()),
                &json!({
                    "workflow_id": prep.record.id,
                    "subject_kind": prep.subject_kind.as_str(),
                    "subject_id": prep.subject_id,
                    "steps": sim.steps.len(),
                    "mode": sim.mode,
                }),
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &AuditEvent {
                    id: Uuid::now_v7(),
                    org_id,
                    actor: Actor::Human(user_id),
                    action: "workflow.simulated".into(),
                    entity_type: Some("workflow".into()),
                    entity_id: Some(prep.record.id.to_string()),
                    detail: json!({
                        "subject_kind": prep.subject_kind.as_str(),
                        "subject_id": prep.subject_id,
                        "steps": sim.steps.len(),
                        "effects": sim.effects.len(),
                        "human_tasks": sim.human_tasks.len(),
                        "ai_steps": sim.ai_steps.len(),
                        "mode": sim.mode,
                    }),
                    ip: None,
                    occurred_at: now,
                },
            )
            .await?;
            let response = SimulationResponse {
                workflow_id: prep.record.id,
                subject_kind: prep.subject_kind.as_str().to_string(),
                subject_id: prep.subject_id,
                mode: sim.mode,
                uses_ai: sim.uses_ai,
                steps: sim.steps,
                effects: sim.effects,
                human_tasks: sim.human_tasks,
                ai_steps: sim.ai_steps,
                warnings: sim.warnings,
            };
            Ok((ctx, response))
        },
    )
    .await?;
    Ok(Json(outcome))
}

#[derive(Debug, Deserialize, IntoParams, ToSchema)]
pub struct ApplicableQuery {
    pub subject_kind: String,
    #[serde(default)]
    pub subject_id: Option<Uuid>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ApplicableWorkflowInputView {
    pub key: String,
    pub label: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub required: bool,
    pub description: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub default: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ApplicableWorkflowView {
    pub id: Uuid,
    pub name: String,
    pub trigger_event: String,
    pub subject_kind: String,
    pub trigger_filter: Value,
    pub execution_mode: String,
    pub uses_ai: bool,
    pub ai_nodes: Vec<Value>,
    /// Declared run inputs so a record panel can collect required values
    /// before invoking POST /run instead of submitting a request the handler
    /// must refuse.
    pub inputs: Vec<ApplicableWorkflowInputView>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ApplicableWorkflowsResponse {
    pub workflows: Vec<ApplicableWorkflowView>,
}

/// GET /api/workflows/applicable?subject_kind=&subject_id= — the enabled
/// workflows a record view may offer for this subject.
#[utoipa::path(operation_id = "workflow_applicable", get, path = "/api/workflows/applicable", tag = "workflows", security(("bearer" = [])),
    params(ApplicableQuery),
    responses((status = 200, body = ApplicableWorkflowsResponse),
              (status = 403, description = "subject visibility or permission refusal"),
              (status = 404, description = "subject not visible in scope")))]
pub async fn applicable(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<ApplicableQuery>,
) -> ApiResult<Json<ApplicableWorkflowsResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let kind = AutomationSubjectKind::parse(&q.subject_kind).ok_or_else(|| {
        ApiError::Validation(format!("unknown subject_kind {:?}", q.subject_kind))
    })?;
    let d = descriptor(kind);
    require_permission(
        &authed.principal,
        Permission::Matrix {
            module: d.module,
            action: Action::View,
        },
    )?;
    let mut tx = org_tx::begin(&state, org_id, user_id).await?;
    let resolved =
        core_db::workflow_subjects::resolve_subject(&mut tx.tx, org_id, kind, q.subject_id)
            .await
            .map_err(|_| ApiError::NotFound)?;
    if let Some(client_id) = resolved.client_id {
        crate::routes::clients::require_client_visible(
            &mut tx.tx,
            org_id,
            client_id,
            &authed.principal,
        )
        .await?;
    }
    let rows = core_db::automations::list_workflow_documents(&mut *tx.tx, org_id).await?;
    let mut workflows = Vec::new();
    for row in rows {
        if !row.enabled {
            continue;
        }
        let doc = match WorkflowDocument::parse(&row.definition) {
            Ok(doc) => doc,
            Err(_) => continue,
        };
        if !doc.accepts_subject_kind(row.subject_kind, kind) {
            continue;
        }
        let filter = match WorkflowTriggerFilter::from_value(Some(&row.trigger_filter)) {
            Ok(filter) => filter,
            Err(_) => continue,
        };
        if !filter.matches(kind, &resolved.snapshot) {
            continue;
        }
        let meta = doc.execution_metadata();
        workflows.push(ApplicableWorkflowView {
            id: row.id,
            name: row.name,
            trigger_event: row.trigger_event,
            subject_kind: kind.as_str().to_string(),
            trigger_filter: row.trigger_filter,
            execution_mode: meta
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("deterministic")
                .to_string(),
            uses_ai: meta
                .get("uses_ai")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            ai_nodes: meta
                .get("ai_nodes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            inputs: doc
                .inputs
                .iter()
                .map(|input| ApplicableWorkflowInputView {
                    key: input.key.clone(),
                    label: input.label.clone(),
                    kind: input.kind.as_str().to_string(),
                    required: input.required,
                    description: input.description.clone(),
                    options: input.options.clone(),
                    default: input.default.clone(),
                })
                .collect(),
        });
    }
    tx.commit().await?;
    Ok(Json(ApplicableWorkflowsResponse { workflows }))
}
