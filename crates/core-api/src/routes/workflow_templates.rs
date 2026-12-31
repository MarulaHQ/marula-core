//! Workflow template catalogue, lifecycle and update API (issue #539).
//!
//! The shipped catalogue is code (`core_domain::workflow_templates`). This
//! surface exposes it to the studio and manages the org-owned copies:
//! use/create from template, fork, archive/restore, setup confirmation,
//! update preview/apply/reset/dismiss, and computed lifecycle readiness.
//!
//! Read endpoints are admin:view; writes require admin:create/edit and run
//! through the same org-bound transaction/event/audit pattern as the rest of
//! the workflow routes.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::org_tx;
use crate::routes::workflow_documents::{
    document_view, enrich_view_with_state, WorkflowDocumentView,
};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    http::Extensions,
    Json,
};
use chrono::Utc;
use core_db::automations::WorkflowRulePatch;
use core_domain::entities::{Actor, AuditEvent, Principal};
use core_domain::events::types;
use core_domain::policy::{Action, Module, Permission};
use core_domain::settings::WORKFLOW_DISABLED_NODE_KINDS;
use core_domain::workflow_document::{OrgNodePolicy, WorkflowDocument};
use core_domain::workflow_templates::{self, WorkflowTemplate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use utoipa::ToSchema;
use uuid::Uuid;

fn admin(action: Action) -> Permission {
    Permission::Matrix {
        module: Module::Admin,
        action,
    }
}

// ---------------------------------------------------------------------------
// Capability evaluation (shared with AI authoring tools)
// ---------------------------------------------------------------------------

/// Non-secret org capability booleans the studio/setup panel and authoring
/// agent read. No secrets or credentials ever leave this function.
pub(crate) async fn org_capability_map(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
) -> ApiResult<Map<String, Value>> {
    let mut caps = Map::new();
    let email_transport = core_db::settings::get_org_value(&mut *conn, org_id, "email.transport")
        .await?
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "none".to_string());
    let email_configured = match email_transport.as_str() {
        "postmark" => core_db::byok::get_secret_meta(&mut *conn, org_id, "mail.postmark")
            .await?
            .is_some(),
        "smtp" => core_db::byok::get_secret_meta(&mut *conn, org_id, "mail.smtp")
            .await?
            .is_some(),
        "ses" => core_db::byok::get_secret_meta(&mut *conn, org_id, "mail.ses")
            .await?
            .is_some(),
        _ => false,
    };
    caps.insert("email_transport".into(), Value::Bool(email_configured));
    caps.insert(
        "email_transport_selected".into(),
        Value::String(email_transport),
    );
    let sms = core_db::settings::get_org_value(&mut *conn, org_id, "sms.provider")
        .await?
        .is_some();
    caps.insert("sms_provider".into(), Value::Bool(sms));
    caps.insert("portal".into(), Value::Bool(true));
    let ai_enabled = core_db::settings::get_org_value(
        &mut *conn,
        org_id,
        core_domain::settings::AI_FEATURES_ENABLED,
    )
    .await?
    .and_then(|v| v.as_bool())
    .unwrap_or(false);
    caps.insert("ai_enabled".into(), Value::Bool(ai_enabled));
    let decision_ready = if ai_enabled {
        core_db::decision::has_enabled_configured_surface(&mut *conn, org_id).await?
    } else {
        false
    };
    caps.insert("ai_decision_surface".into(), Value::Bool(decision_ready));
    let completion_ready = if ai_enabled {
        let surface_enabled =
            core_db::ai_policy::get_surface_by_key(&mut *conn, org_id, "general_chat")
                .await?
                .map(|surface| surface.enabled)
                .unwrap_or(false);
        let has_grant = surface_enabled
            && core_db::ai_policy::list_grants(&mut *conn, org_id)
                .await?
                .iter()
                .any(|grant| grant.surface_key == "general_chat");
        let has_model = surface_enabled
            && core_db::ai_policy::list_catalog(&mut *conn, org_id)
                .await?
                .iter()
                .any(|entry| entry.enabled);
        has_grant && has_model
    } else {
        false
    };
    caps.insert(
        "ai_completion_surface".into(),
        Value::Bool(completion_ready),
    );
    Ok(caps)
}

/// The effective lifecycle label, in precedence order: an archived workflow
/// is archived, an owner who lacks authority is blocked, unmet template setup
/// needs setup, an outdated install offers an update, a disabled workflow is
/// paused or draft, and an enabled ready workflow is active.
pub(crate) fn lifecycle_state(
    archived: bool,
    blocked: bool,
    needs_setup: bool,
    update_available: bool,
    enabled: bool,
    paused: bool,
) -> &'static str {
    if archived {
        "archived"
    } else if blocked {
        "blocked"
    } else if needs_setup {
        "needs_setup"
    } else if update_available {
        "update_available"
    } else if !enabled {
        if paused {
            "paused"
        } else {
            "draft"
        }
    } else {
        "active"
    }
}

/// Whether the workflow's owner (the principal every run executes as) lacks
/// the authority its document requires, as a typed reason the lifecycle shows
/// beside the transfer-owner remedy. `Ok(None)` means the owner may run it.
pub(crate) async fn owner_blocked_reason(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    owner_id: Option<Uuid>,
    definition: &Value,
    policy: &OrgNodePolicy,
) -> ApiResult<Option<String>> {
    let Some(owner_id) = owner_id else {
        return Ok(Some("workflow has no owner/author".into()));
    };
    let user = match core_db::users::get_user(&mut *conn, org_id, owner_id).await {
        Err(_) => return Ok(Some("workflow owner is not a member of this org".into())),
        Ok(user) => user,
    };
    if !user.is_active {
        return Ok(Some("workflow owner is inactive".into()));
    }
    let roles = core_db::users::effective_roles_for_user(&mut *conn, owner_id, org_id).await?;
    let principal: Principal = crate::auth::middleware::principal_for(user, roles);
    let Ok(doc) = WorkflowDocument::parse(definition) else {
        return Ok(None);
    };
    Ok(doc
        .validate_authority(&principal.permissions, policy)
        .err()
        .map(|error| error.to_string()))
}

/// Request-scoped data shared by the workflow views in one list/detail
/// response: capability booleans, template installs and the org node policy
/// are loaded once instead of once per workflow row.
pub(crate) struct EnrichmentPreload {
    pub capabilities: Map<String, Value>,
    pub installs: Vec<core_db::workflow_templates::InstallRow>,
    pub policy: OrgNodePolicy,
    /// Exact decision-surface readiness per template `ai_requirements` key.
    pub ai_requirements: std::collections::HashMap<String, bool>,
}

impl EnrichmentPreload {
    fn install(&self, workflow_id: Uuid) -> Option<&core_db::workflow_templates::InstallRow> {
        self.installs
            .iter()
            .find(|row| row.workflow_id == workflow_id)
    }
}

pub(crate) async fn preload_enrichment(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
) -> ApiResult<EnrichmentPreload> {
    let capabilities = org_capability_map(&mut *conn, org_id).await?;
    let installs = core_db::workflow_templates::list_installs(&mut *conn, org_id).await?;
    let raw_policy =
        core_db::settings::get_org_value(&mut *conn, org_id, WORKFLOW_DISABLED_NODE_KINDS).await?;
    let policy = OrgNodePolicy::from_setting(raw_policy.as_ref());
    let ai_enabled = capabilities
        .get("ai_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut ai_requirements = std::collections::HashMap::new();
    if ai_enabled {
        for template in workflow_templates::catalogue() {
            for key in &template.ai_requirements {
                if ai_requirements.contains_key(key) {
                    continue;
                }
                let ready = core_db::decision::get_surface_config(&mut *conn, org_id, key)
                    .await?
                    .map(|cfg| {
                        cfg.enabled && cfg.model_provider.is_some() && cfg.model_id.is_some()
                    })
                    .unwrap_or(false);
                ai_requirements.insert(key.clone(), ready);
            }
        }
    }
    Ok(EnrichmentPreload {
        capabilities,
        installs,
        policy,
        ai_requirements,
    })
}

/// Computes setup gaps, owner blocking, update availability and the
/// effective lifecycle state onto a document view inside an org-bound tx.
/// Convenience wrapper for one view; list handlers preload the shared context
/// once and call [`enrich_document_view_with`].
pub(crate) async fn enrich_document_view(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    view: &mut WorkflowDocumentView,
) -> ApiResult<()> {
    let preload = preload_enrichment(&mut *conn, org_id).await?;
    enrich_document_view_with(conn, org_id, view, &preload).await
}

pub(crate) async fn enrich_document_view_with(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    view: &mut WorkflowDocumentView,
    preload: &EnrichmentPreload,
) -> ApiResult<()> {
    let install = preload.install(view.id);
    let template_key = install
        .map(|i| i.template_key.clone())
        .or_else(|| view.template_key.clone());
    let template = template_key.as_deref().and_then(workflow_templates::get);
    let latest = template.as_ref().map(|t| t.version as i32);
    view.latest_template_version = latest;

    // Setup gaps: required capabilities not currently met. An explicit admin
    // confirmation clears the setup gate after they have configured them.
    let confirmation = install.and_then(|i| i.setup_confirmed_at);
    let mut missing = Vec::new();
    if let Some(t) = &template {
        for item in &t.required_setup {
            let ready = if item == "ai_decision_surface" && !t.ai_requirements.is_empty() {
                t.ai_requirements
                    .iter()
                    .all(|key| preload.ai_requirements.get(key).copied().unwrap_or(false))
            } else {
                preload
                    .capabilities
                    .get(item)
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            };
            if confirmation.is_none() && !ready {
                missing.push(item.clone());
            }
        }
    }
    view.setup_missing = missing;

    let dismissed = install
        .and_then(|i| i.dismissed_version)
        .map(|v| v == latest.unwrap_or(-1))
        .unwrap_or(false);
    view.update_available = template.is_some()
        && latest.unwrap_or(0) > view.template_version.unwrap_or(0)
        && !dismissed
        && template.as_ref().map(|t| t.document.clone()) != Some(view.definition.clone());

    // Owner authority check: a workflow runs as its owner, so an owner who
    // lacks the document's authority is a typed blocked state with a remedy
    // (transfer ownership), never a silent failure at run time.
    let blocked_reason = owner_blocked_reason(
        &mut *conn,
        org_id,
        view.created_by,
        &view.definition,
        &preload.policy,
    )
    .await?;
    view.blocked_reason = blocked_reason;

    view.lifecycle_state = lifecycle_state(
        view.archived_at.is_some(),
        view.blocked_reason.is_some(),
        !view.setup_missing.is_empty(),
        view.update_available,
        view.enabled,
        view.paused_at.is_some(),
    )
    .to_string();
    Ok(())
}

// ---------------------------------------------------------------------------
// Views
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct TemplateInstallSummary {
    pub workflow_id: Uuid,
    pub name: String,
    pub enabled: bool,
    pub lifecycle_state: String,
    pub installed_version: i32,
    pub latest_version: i32,
    pub update_available: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct WorkflowTemplateView {
    pub key: String,
    pub version: i32,
    pub name: String,
    pub description: String,
    pub category: String,
    pub tags: Vec<String>,
    pub subject_kind: String,
    pub trigger_kind: String,
    pub trigger_event: Option<String>,
    pub execution_mode: String,
    pub ai_requirements: Vec<String>,
    pub deterministic_fallback: Option<String>,
    pub required_setup: Vec<String>,
    #[schema(value_type = Vec<Object>)]
    pub inputs: Value,
    pub steps: Vec<String>,
    pub version_notes: String,
    pub install_by_default: bool,
    pub external_side_effects: bool,
    #[schema(value_type = Object)]
    pub document: Value,
    pub installed: Vec<TemplateInstallSummary>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TemplateCatalogueView {
    pub templates: Vec<WorkflowTemplateView>,
    pub catalogue_digest: String,
    #[schema(value_type = Object)]
    pub capabilities: Value,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TemplateDetailView {
    #[serde(flatten)]
    pub template: WorkflowTemplateView,
    #[schema(value_type = Object)]
    pub capabilities: Value,
}

async fn build_template_view(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    template: &WorkflowTemplate,
    preload: &EnrichmentPreload,
) -> ApiResult<WorkflowTemplateView> {
    let mut installed = Vec::new();
    for install in preload
        .installs
        .iter()
        .filter(|i| i.template_key == template.key)
    {
        let rec =
            core_db::automations::get_workflow_document(&mut *conn, org_id, install.workflow_id)
                .await
                .ok();
        let Some(rec) = rec else { continue };
        let mut view = document_view(rec.clone());
        enrich_document_view_with(&mut *conn, org_id, &mut view, preload).await?;
        installed.push(TemplateInstallSummary {
            workflow_id: view.id,
            name: view.name,
            enabled: view.enabled,
            lifecycle_state: view.lifecycle_state,
            installed_version: install.template_version,
            latest_version: template.version as i32,
            update_available: view.update_available,
        });
    }
    Ok(WorkflowTemplateView {
        key: template.key.clone(),
        version: template.version as i32,
        name: template.name.clone(),
        description: template.description.clone(),
        category: template.category.clone(),
        tags: template.tags.clone(),
        subject_kind: template.subject_kind.as_str().to_string(),
        trigger_kind: template.trigger_kind.clone(),
        trigger_event: template.trigger_event.clone(),
        execution_mode: template.execution_mode.clone(),
        ai_requirements: template.ai_requirements.clone(),
        deterministic_fallback: template.deterministic_fallback.clone(),
        required_setup: template.required_setup.clone(),
        inputs: Value::Array(template.inputs.clone()),
        steps: template.steps.clone(),
        version_notes: template.version_notes.clone(),
        install_by_default: template.install_by_default,
        external_side_effects: template.external_side_effects,
        document: template.document.clone(),
        installed,
    })
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CapabilitiesView {
    #[schema(value_type = Object)]
    pub capabilities: Value,
}

/// GET /api/workflows/capabilities — non-secret org capability booleans the
/// studio and authoring tools read (email/SMS/portal/AI readiness).
#[utoipa::path(operation_id = "workflow_capabilities", get, path = "/api/workflows/capabilities", tag = "workflows", security(("bearer" = [])),
    responses((status = 200, body = CapabilitiesView)))]
pub async fn capabilities(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<CapabilitiesView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let capabilities = Value::Object(org_capability_map(&mut tx, org_id).await?);
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(CapabilitiesView { capabilities }))
}

// ---------------------------------------------------------------------------
// Catalogue endpoints
// ---------------------------------------------------------------------------

#[utoipa::path(operation_id = "workflow_templates_list", get, path = "/api/workflows/templates", tag = "workflows", security(("bearer" = [])),
    responses((status = 200, body = TemplateCatalogueView)))]
pub async fn list(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<TemplateCatalogueView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let preload = preload_enrichment(&mut tx, org_id).await?;
    let mut templates = Vec::new();
    for template in workflow_templates::catalogue() {
        templates.push(build_template_view(&mut tx, org_id, &template, &preload).await?);
    }
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(TemplateCatalogueView {
        templates,
        catalogue_digest: workflow_templates::catalogue_digest(),
        capabilities: Value::Object(preload.capabilities),
    }))
}

#[utoipa::path(operation_id = "workflow_templates_get", get, path = "/api/workflows/templates/{id}", tag = "workflows", security(("bearer" = [])),
    params(("id" = String, Path)), responses((status = 200, body = TemplateDetailView), (status = 404)))]
pub async fn get(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(key): Path<String>,
) -> ApiResult<Json<TemplateDetailView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    let template = workflow_templates::get(&key).ok_or_else(|| ApiError::NotFound)?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let preload = preload_enrichment(&mut tx, org_id).await?;
    let template_view = build_template_view(&mut tx, org_id, &template, &preload).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(TemplateDetailView {
        template: template_view,
        capabilities: Value::Object(preload.capabilities),
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UseTemplateRequest {
    #[serde(default)]
    pub name: Option<String>,
}

#[utoipa::path(operation_id = "workflow_template_use", post, path = "/api/workflows/templates/{key}/use", tag = "workflows", security(("bearer" = [])),
    params(("key" = String, Path)), request_body = UseTemplateRequest,
    responses((status = 200, body = WorkflowDocumentView), (status = 403), (status = 404), (status = 422)))]
pub async fn use_template(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(key): Path<String>,
    Json(req): Json<UseTemplateRequest>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Create))?;
    let template = workflow_templates::get(&key).ok_or_else(|| ApiError::NotFound)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let doc = crate::routes::workflow_documents::validate_definition(&template.document)?;
    let policy =
        crate::routes::workflow_documents::org_node_policy(&state, org_id, user_id).await?;
    crate::routes::workflow_documents::gate_authority(&doc, &authed.principal, &policy)?;
    let requested = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| template.name.clone());
    let id = Uuid::now_v7();
    let saved = org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        let name =
            core_db::workflow_templates::unique_workflow_name(&mut ctx.tx, org_id, &requested, id)
                .await?;
        let rec = core_db::workflow_templates::insert_workflow_from_catalogue(
            &mut ctx.tx,
            id,
            org_id,
            user_id,
            &name,
            &template,
            None,
        )
        .await?;
        audit_action(
            &mut ctx.tx,
            org_id,
            user_id,
            "workflow.template_used",
            rec.id,
            json!({ "template_key": template.key, "version": template.version }),
        )
        .await?;
        ctx.emit(
            "workflow.template_used",
            "workflow",
            Some(rec.id.to_string().as_str()),
            &json!({ "workflow_id": rec.id, "template_key": template.key }),
        )
        .await?;
        ctx.emit(
            types::AUTOMATION_RULE_UPDATED,
            "automation_rule",
            Some(rec.id.to_string().as_str()),
            &json!({ "rule_id": rec.id }),
        )
        .await?;
        Ok((ctx, rec))
    })
    .await?;
    let mut view = document_view(saved);
    enrich_view_with_state(&state, org_id, user_id, &mut view).await?;
    Ok(Json(view))
}

// ---------------------------------------------------------------------------
// Lifecycle mutations
// ---------------------------------------------------------------------------

async fn audit_action(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    user_id: Uuid,
    action: &str,
    workflow_id: Uuid,
    detail: Value,
) -> ApiResult<()> {
    core_db::audit::insert(
        conn,
        &AuditEvent {
            id: Uuid::now_v7(),
            org_id,
            actor: Actor::Human(user_id),
            action: action.to_string(),
            entity_type: Some("automation_rule".into()),
            entity_id: Some(workflow_id.to_string()),
            detail,
            ip: None,
            occurred_at: Utc::now(),
        },
    )
    .await?;
    Ok(())
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ForkWorkflowRequest {
    #[serde(default)]
    pub name: Option<String>,
}

#[utoipa::path(operation_id = "workflow_document_fork", post, path = "/api/workflows/documents/{id}/fork", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = ForkWorkflowRequest,
    responses((status = 200, body = WorkflowDocumentView), (status = 403), (status = 404)))]
pub async fn fork(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ForkWorkflowRequest>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Create))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let policy =
        crate::routes::workflow_documents::org_node_policy(&state, org_id, user_id).await?;
    let principal = authed.principal.clone();
    let new_id = Uuid::now_v7();
    let saved = org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        let source = core_db::automations::get_workflow_document(&mut *ctx.tx, org_id, id).await?;
        let source_doc =
            crate::routes::workflow_documents::validate_definition(&source.definition)?;
        crate::routes::workflow_documents::gate_authority(&source_doc, &principal, &policy)?;
        let requested = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("{} (fork)", source.name));
        let name = core_db::workflow_templates::unique_workflow_name(
            &mut ctx.tx,
            org_id,
            &requested,
            new_id,
        )
        .await?;
        let rec = core_db::workflow_templates::insert_fork(
            &mut ctx.tx,
            new_id,
            org_id,
            user_id,
            &source,
            &name,
        )
        .await?;
        audit_action(
            &mut ctx.tx,
            org_id,
            user_id,
            "workflow.forked",
            rec.id,
            json!({ "forked_from": source.id }),
        )
        .await?;
        ctx.emit(
            "workflow.template_forked",
            "workflow",
            Some(rec.id.to_string().as_str()),
            &json!({ "workflow_id": rec.id, "forked_from": source.id }),
        )
        .await?;
        Ok((ctx, rec))
    })
    .await?;
    let mut view = document_view(saved);
    enrich_view_with_state(&state, org_id, user_id, &mut view).await?;
    Ok(Json(view))
}

#[utoipa::path(operation_id = "workflow_document_archive", post, path = "/api/workflows/documents/{id}/archive", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), responses((status = 200, body = WorkflowDocumentView), (status = 404)))]
pub async fn archive(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let saved = org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        let rec = core_db::workflow_templates::set_lifecycle(
            &mut ctx.tx,
            org_id,
            id,
            Some(false),
            Some(Some(Utc::now())),
            Some(Some(Utc::now())),
        )
        .await?;
        audit_action(
            &mut ctx.tx,
            org_id,
            user_id,
            "workflow.archived",
            id,
            json!({ "workflow_id": id }),
        )
        .await?;
        ctx.emit(
            "workflow.archived",
            "workflow",
            Some(id.to_string().as_str()),
            &json!({ "workflow_id": id }),
        )
        .await?;
        Ok((ctx, rec))
    })
    .await?;
    let mut view = document_view(saved);
    enrich_view_with_state(&state, org_id, user_id, &mut view).await?;
    Ok(Json(view))
}

#[utoipa::path(operation_id = "workflow_document_restore", post, path = "/api/workflows/documents/{id}/restore", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), responses((status = 200, body = WorkflowDocumentView), (status = 404)))]
pub async fn restore(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let saved = org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        let rec = core_db::workflow_templates::set_lifecycle(
            &mut ctx.tx,
            org_id,
            id,
            None,
            Some(Some(Utc::now())),
            Some(None),
        )
        .await?;
        audit_action(
            &mut ctx.tx,
            org_id,
            user_id,
            "workflow.restored",
            id,
            json!({ "workflow_id": id }),
        )
        .await?;
        ctx.emit(
            "workflow.restored",
            "workflow",
            Some(id.to_string().as_str()),
            &json!({ "workflow_id": id }),
        )
        .await?;
        Ok((ctx, rec))
    })
    .await?;
    let mut view = document_view(saved);
    enrich_view_with_state(&state, org_id, user_id, &mut view).await?;
    Ok(Json(view))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ConfirmSetupRequest {
    #[serde(default)]
    pub enable: bool,
}

#[utoipa::path(operation_id = "workflow_document_confirm_setup", post, path = "/api/workflows/documents/{id}/setup/confirm", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = ConfirmSetupRequest,
    responses((status = 200, body = WorkflowDocumentView), (status = 403), (status = 404), (status = 422)))]
pub async fn confirm_setup(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ConfirmSetupRequest>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let policy =
        crate::routes::workflow_documents::org_node_policy(&state, org_id, user_id).await?;
    let saved = org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        core_db::workflow_templates::lock_workflow_row(&mut ctx.tx, org_id, id).await?;
        let current = core_db::automations::get_workflow_document(&mut *ctx.tx, org_id, id).await?;
        if current.archived_at.is_some() {
            return Err(ApiError::Validation(
                "archived workflows must be restored before setup can be confirmed".into(),
            ));
        }
        let _install = core_db::workflow_templates::confirm_setup(&mut ctx.tx, org_id, id).await?;
        let rec = if req.enable {
            WorkflowDocument::parse(&current.definition).map_err(|e| {
                ApiError::Validation(format!("stored document does not validate: {e}"))
            })?;
            if let Some(reason) = owner_blocked_reason(
                &mut ctx.tx,
                org_id,
                current.created_by,
                &current.definition,
                &policy,
            )
            .await?
            {
                return Err(ApiError::Forbidden(reason));
            }
            core_db::workflow_templates::set_lifecycle(
                &mut ctx.tx,
                org_id,
                id,
                Some(true),
                Some(None),
                None,
            )
            .await?
        } else {
            current
        };
        audit_action(
            &mut ctx.tx,
            org_id,
            user_id,
            "workflow.setup_confirmed",
            id,
            json!({ "workflow_id": id, "enabled": req.enable }),
        )
        .await?;
        ctx.emit(
            "workflow.setup_confirmed",
            "workflow",
            Some(id.to_string().as_str()),
            &json!({ "workflow_id": id, "enabled": req.enable }),
        )
        .await?;
        if req.enable {
            ctx.emit(
                types::AUTOMATION_RULE_UPDATED,
                "automation_rule",
                Some(id.to_string().as_str()),
                &json!({ "rule_id": id }),
            )
            .await?;
        }
        Ok((ctx, rec))
    })
    .await?;
    let mut view = document_view(saved);
    enrich_view_with_state(&state, org_id, user_id, &mut view).await?;
    Ok(Json(view))
}

// ---------------------------------------------------------------------------
// Template update preview / apply / reset / dismiss
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, ToSchema)]
pub struct TemplateUpdatePreview {
    pub workflow_id: Uuid,
    pub template_key: String,
    pub template_name: String,
    pub installed_version: i32,
    pub latest_version: i32,
    pub customized: bool,
    pub update_available: bool,
    pub dismissed: bool,
    #[schema(value_type = Vec<Object>)]
    pub diff: Vec<Value>,
    pub latest_document: Value,
    pub merge_conflicts: Vec<String>,
    /// Set when the merged document could not validate. The preview still
    /// carries template metadata so Reset and Keep mine remain available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_error: Option<String>,
}

async fn update_preview_inner(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> ApiResult<TemplateUpdatePreview> {
    let rec = core_db::automations::get_workflow_document(&mut *conn, org_id, id).await?;
    let install = core_db::workflow_templates::get_install(&mut *conn, org_id, id)
        .await?
        .ok_or_else(|| ApiError::Validation("this workflow has no template install".into()))?;
    let template = workflow_templates::get(&install.template_key).ok_or_else(|| {
        ApiError::Validation(format!(
            "template {} is no longer shipped",
            install.template_key
        ))
    })?;
    let (merged_document, merge_conflicts, merge_error) =
        match crate::routes::workflow_authoring::merge_template_update(
            &install.base_definition,
            &rec.definition,
            &template.document,
        ) {
            Ok((merged, conflicts)) => (merged, conflicts, None),
            Err(error) => (template.document.clone(), Vec::new(), Some(error)),
        };
    let diff = crate::routes::workflow_authoring::diff_documents(&rec.definition, &merged_document)
        .into_iter()
        .map(|d| serde_json::to_value(d).unwrap_or(Value::Null))
        .collect::<Vec<_>>();
    let latest = template.version as i32;
    let dismissed = install.dismissed_version == Some(latest);
    Ok(TemplateUpdatePreview {
        workflow_id: id,
        template_key: template.key.clone(),
        template_name: template.name.clone(),
        installed_version: install.template_version,
        latest_version: latest,
        customized: install.base_definition != rec.definition,
        update_available: latest > install.template_version
            && !dismissed
            && template.document != rec.definition,
        dismissed,
        diff,
        latest_document: template.document,
        merge_conflicts,
        merge_error,
    })
}

#[utoipa::path(operation_id = "workflow_document_template_update_preview", get, path = "/api/workflows/documents/{id}/template-update", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), responses((status = 200, body = TemplateUpdatePreview), (status = 404), (status = 422)))]
pub async fn update_preview(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<TemplateUpdatePreview>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::View))?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let preview = update_preview_inner(&mut tx, org_id, id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(preview))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct ApplyTemplateUpdateRequest {
    /// `apply` merges the shipped changes into local edits as a new revision;
    /// `reset` is the explicit reset-to-default overwrite. Both are diffed,
    /// audited and revisioned.
    #[serde(default)]
    pub mode: Option<String>,
}

#[utoipa::path(operation_id = "workflow_document_template_update_apply", post, path = "/api/workflows/documents/{id}/template-update/apply", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = ApplyTemplateUpdateRequest,
    responses((status = 200, body = WorkflowDocumentView), (status = 403), (status = 404), (status = 422)))]
pub async fn update_apply(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ApplyTemplateUpdateRequest>,
) -> ApiResult<Json<WorkflowDocumentView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mode = req.mode.unwrap_or_else(|| "apply".to_string());
    if mode != "apply" && mode != "reset" {
        return Err(ApiError::Validation("mode must be apply or reset".into()));
    }
    let policy =
        crate::routes::workflow_documents::org_node_policy(&state, org_id, user_id).await?;
    let saved = org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        core_db::workflow_templates::lock_workflow_row(&mut ctx.tx, org_id, id).await?;
        let current = core_db::automations::get_workflow_document(&mut *ctx.tx, org_id, id).await?;
        if current.archived_at.is_some() {
            return Err(ApiError::Validation(
                "archived workflows must be restored before a template update can be applied"
                    .into(),
            ));
        }
        let install = core_db::workflow_templates::get_install(&mut ctx.tx, org_id, id)
            .await?
            .ok_or_else(|| ApiError::Validation("this workflow has no template install".into()))?;
        let template = workflow_templates::get(&install.template_key).ok_or_else(|| {
            ApiError::Validation(format!(
                "template {} is no longer shipped",
                install.template_key
            ))
        })?;
        let customized = install.base_definition != current.definition;
        // `apply` merges the shipped update into local edits; `reset` is the
        // explicit overwrite back to the shipped document.
        let (merged_document, merge_conflicts) = if mode == "reset" {
            (template.document.clone(), Vec::new())
        } else {
            crate::routes::workflow_authoring::merge_template_update(
                &install.base_definition,
                &current.definition,
                &template.document,
            )
            .map_err(ApiError::Validation)?
        };
        let doc = WorkflowDocument::parse(&merged_document).map_err(|e| {
            ApiError::Validation(format!("template document does not validate: {e}"))
        })?;
        if let Some(reason) = owner_blocked_reason(
            &mut ctx.tx,
            org_id,
            current.created_by,
            &merged_document,
            &policy,
        )
        .await?
        {
            return Err(ApiError::Forbidden(reason));
        }
        // Keep enabled schedules compatible with any trigger change (we keep
        // the workflow's trigger here, so only document-schedule input rules
        // need checking).
        let schedules =
            core_db::workflow_schedules::list_for_workflow(&mut ctx.tx, org_id, id).await?;
        if schedules.iter().any(|s| s.enabled) {
            crate::routes::workflow_schedules::validate_scheduled_document(&doc)?;
        }
        core_db::automations::update_workflow(
            &mut *ctx.tx,
            org_id,
            id,
            WorkflowRulePatch {
                name: None,
                trigger_event: None,
                definition: Some(merged_document),
                enabled: None,
                subject_kind: None,
                trigger_filter: None,
            },
        )
        .await?;
        core_db::workflow_templates::mark_applied(&mut ctx.tx, org_id, id, &template).await?;
        let rec = core_db::automations::get_workflow_document(&mut *ctx.tx, org_id, id).await?;
        let action = if mode == "reset" {
            "workflow.template_reset"
        } else {
            "workflow.template_update_applied"
        };
        let detail = json!({
            "workflow_id": id,
            "template_key": template.key,
            "version": template.version,
            "mode": mode,
            "customized": customized,
            "merge_conflicts": merge_conflicts,
        });
        audit_action(&mut ctx.tx, org_id, user_id, action, id, detail.clone()).await?;
        ctx.emit(action, "workflow", Some(id.to_string().as_str()), &detail)
            .await?;
        ctx.emit(
            types::AUTOMATION_RULE_UPDATED,
            "automation_rule",
            Some(id.to_string().as_str()),
            &json!({ "rule_id": id }),
        )
        .await?;
        Ok((ctx, rec))
    })
    .await?;
    let mut view = document_view(saved);
    enrich_view_with_state(&state, org_id, user_id, &mut view).await?;
    Ok(Json(view))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct DismissUpdateRequest {
    #[serde(default)]
    pub version: Option<i32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DismissUpdateResponse {
    pub dismissed_version: i32,
}

#[utoipa::path(operation_id = "workflow_document_template_update_dismiss", post, path = "/api/workflows/documents/{id}/template-update/dismiss", tag = "workflows", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = DismissUpdateRequest,
    responses((status = 200, body = DismissUpdateResponse), (status = 404), (status = 422)))]
pub async fn update_dismiss(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<DismissUpdateRequest>,
) -> ApiResult<Json<DismissUpdateResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, admin(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let version = org_tx::with_org_tx(&state, org_id, user_id, move |mut ctx| async move {
        let install = core_db::workflow_templates::get_install(&mut ctx.tx, org_id, id)
            .await?
            .ok_or_else(|| ApiError::Validation("this workflow has no template install".into()))?;
        let template = workflow_templates::get(&install.template_key).ok_or_else(|| {
            ApiError::Validation(format!(
                "template {} is no longer shipped",
                install.template_key
            ))
        })?;
        let latest = template.version as i32;
        let version = match req.version {
            Some(requested) if requested == latest => requested,
            Some(requested) => {
                return Err(ApiError::Validation(format!(
                    "only the latest template version ({latest}) can be dismissed; got {requested}"
                )));
            }
            None => latest,
        };
        let _ =
            core_db::workflow_templates::dismiss_version(&mut ctx.tx, org_id, id, version).await?;
        audit_action(
            &mut ctx.tx,
            org_id,
            user_id,
            "workflow.template_update_dismissed",
            id,
            json!({ "workflow_id": id, "version": version }),
        )
        .await?;
        ctx.emit(
            "workflow.template_update_dismissed",
            "workflow",
            Some(id.to_string().as_str()),
            &json!({ "workflow_id": id, "version": version }),
        )
        .await?;
        Ok((ctx, version))
    })
    .await?;
    Ok(Json(DismissUpdateResponse {
        dismissed_version: version,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_precedence_is_stable() {
        assert_eq!(
            lifecycle_state(true, true, true, true, true, true),
            "archived"
        );
        assert_eq!(
            lifecycle_state(false, true, true, true, true, false),
            "blocked"
        );
        assert_eq!(
            lifecycle_state(false, false, true, true, false, true),
            "needs_setup"
        );
        assert_eq!(
            lifecycle_state(false, false, false, true, true, false),
            "update_available"
        );
        assert_eq!(
            lifecycle_state(false, false, false, false, false, true),
            "paused"
        );
        assert_eq!(
            lifecycle_state(false, false, false, false, false, false),
            "draft"
        );
        assert_eq!(
            lifecycle_state(false, false, false, false, true, false),
            "active"
        );
    }

    #[test]
    fn every_shipped_template_is_served_with_metadata() {
        let templates = workflow_templates::catalogue();
        assert!(!templates.is_empty());
        for template in templates {
            assert!(
                !template.description.trim().is_empty(),
                "{} description",
                template.key
            );
            assert!(
                !template.category.trim().is_empty(),
                "{} category",
                template.key
            );
            assert!(!template.steps.is_empty(), "{} steps", template.key);
            assert!(template.version >= 1, "{} version", template.key);
            assert!(
                template.trigger_event.is_some(),
                "{} trigger event",
                template.key
            );
            assert!(matches!(
                template.trigger_kind.as_str(),
                "event" | "schedule" | "manual"
            ));
            if template.execution_mode == "ai_augmented" {
                let fallback = template
                    .deterministic_fallback
                    .as_deref()
                    .expect("AI template names a deterministic fallback");
                let fallback_t = workflow_templates::get(fallback)
                    .expect("deterministic fallback exists in the catalogue");
                assert_eq!(fallback_t.execution_mode, "deterministic");
                assert!(!template.ai_requirements.is_empty());
            }
        }
    }
}
