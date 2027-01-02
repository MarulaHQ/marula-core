//! Org-scoped workflow action handlers shared by the internal node seam.
//!
//! Every handler runs inside the caller's org-bound transaction as the run's
//! author (`Principal` already resolved by the seam), reuses the same
//! core-db/route service paths as the interactive surface, emits the normal
//! domain events and records an audit row. No handler reads secret values.

use crate::auth::middleware::require_permission;
use crate::error::{ApiError, ApiResult};
use crate::org_tx::OrgTx;
use crate::state::AppState;
use chrono::{DateTime, NaiveDate, Utc};
use core_db::portal::PortalUserPatch;
use core_db::DbError;
use core_domain::entities::templates::TemplateKind;
use core_domain::entities::{
    Actor, AuditEvent, BillingMethod, EmailDirection, PortalRole, PortalUserStatus, Principal,
    TicketLink, TicketLinkType,
};
use core_domain::events::{
    types, ClientCreated, ContactCreated, ProjectCreated, ProjectTaskCreated, ProjectTaskUpdated,
    SiteCreated, TicketAssigned, TicketCommentAdded, UserDeactivated,
};
use core_domain::node_registry::DomainOp;
use core_domain::policy::{Action, BoardOp, Module, Permission};
use core_domain::status::NoteKind;
use core_domain::templates as tmpl;
use core_mail::outbound::OutboundKind;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

async fn audit(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor: Uuid,
    action: &str,
    entity_type: &str,
    entity_id: &str,
    detail: Value,
) -> ApiResult<()> {
    core_db::audit::insert(
        &mut *ctx.tx,
        &AuditEvent {
            id: Uuid::now_v7(),
            org_id,
            actor: Actor::Human(actor),
            action: action.into(),
            entity_type: Some(entity_type.into()),
            entity_id: Some(entity_id.into()),
            detail,
            ip: None,
            occurred_at: Utc::now(),
        },
    )
    .await?;
    Ok(())
}

fn context_id(context: &Value, path: &str) -> Option<Uuid> {
    path.split('.')
        .try_fold(context, |cur, key| cur.get(key))
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok())
}

fn context_subject_id(context: &Value, kind: &str) -> Option<Uuid> {
    if context.get("subject_kind").and_then(Value::as_str) == Some(kind) {
        if let Some(id) = context
            .get("subject_id")
            .and_then(Value::as_str)
            .and_then(|raw| Uuid::parse_str(raw).ok())
        {
            return Some(id);
        }
    }
    None
}

fn context_input<'a>(context: &'a Value, key: &str) -> Option<&'a Value> {
    context.get("inputs").and_then(|inputs| inputs.get(key))
}

fn param_uuid(params: &Value, key: &str) -> Option<Uuid> {
    params
        .get(key)
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok())
}

fn param_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn parse_instant(raw: Option<&str>) -> Option<DateTime<Utc>> {
    let raw = raw?.trim();
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
        .or_else(|| {
            NaiveDate::parse_from_str(raw, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
                .map(|d| d.and_utc())
        })
}

async fn workflow_ticket(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<core_domain::entities::Ticket> {
    let ticket_id = param_uuid(params, "ticketId")
        .or_else(|| context_subject_id(context, "ticket"))
        .or_else(|| context_id(context, "event.ticket_id"))
        .ok_or_else(|| {
            ApiError::Validation(
                "node names no ticketId and the triggering context carried no ticket".into(),
            )
        })?;
    let ticket = core_db::tickets::get_ticket(&mut *ctx.tx, org_id, ticket_id)
        .await
        .map_err(|_| ApiError::NotFound)?;
    crate::routes::tickets::require_ticket_visible(&mut ctx.tx, org_id, &ticket, principal).await?;
    Ok(ticket)
}

async fn require_user_active(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    user_id: Uuid,
    label: &str,
) -> ApiResult<core_domain::entities::User> {
    match core_db::users::get_user(&mut *ctx.tx, org_id, user_id).await {
        Ok(user) if user.is_active => Ok(user),
        _ => Err(ApiError::Validation(format!(
            "{label}: the target user is unknown or inactive"
        ))),
    }
}

/// The org-scoped handlers for the default-workflow action nodes.
#[allow(clippy::too_many_arguments)]
pub async fn execute(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    org_id: Uuid,
    principal: &Principal,
    op: DomainOp,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let actor_id = principal.user.id;
    match op {
        DomainOp::ClientCreate => client_create(ctx, org_id, actor_id, params, context).await,
        DomainOp::AssetCreate => {
            asset_create(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::ContactCreate => {
            contact_create(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::SiteCreate => {
            site_create(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::EmailSend => email_send(ctx, state, org_id, actor_id, params, context).await,
        DomainOp::CsatRequest => {
            let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
            let output =
                crate::services::csat::request_survey(ctx, state, org_id, ticket.id, params)
                    .await?;
            audit(
                ctx,
                org_id,
                actor_id,
                "workflow.csat_requested",
                "csat_survey",
                output
                    .get("surveyId")
                    .and_then(Value::as_str)
                    .unwrap_or("none"),
                json!({
                    "ticket_id": ticket.id,
                    "status": output.get("status").cloned().unwrap_or(Value::Null),
                }),
            )
            .await?;
            Ok(output)
        }
        DomainOp::TicketSendConfirmation => {
            ticket_send_confirmation(ctx, state, org_id, actor_id, principal, params, context).await
        }
        DomainOp::ProjectCreate => {
            project_create(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::ProjectTaskCreate => {
            project_task_create(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::ProjectTaskAssign => {
            project_task_assign(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::TicketSetTags => {
            ticket_set_tags(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::TicketAddChecklistItem => {
            ticket_add_checklist_item(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::TicketMoveToBoard => {
            ticket_move_to_board(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::TicketApplySla => {
            ticket_apply_sla(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::TicketVerifyFirstResponse => {
            ticket_verify_first_response(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::UserDisable => user_disable(ctx, org_id, actor_id, params, context).await,
        DomainOp::PortalUserDisable => {
            portal_user_disable(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::ApiKeyRevokeOwned => {
            api_key_revoke_owned(ctx, org_id, actor_id, params, context).await
        }
        DomainOp::UserOffboardingInventory => {
            user_offboarding_inventory(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::UserReassignOpenWork => {
            user_reassign_open_work(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::UserOnboardingStatus => {
            user_onboarding_status(ctx, org_id, actor_id, params, context).await
        }
        DomainOp::SecretRevokeOwnedShares => {
            secret_revoke_owned_shares(ctx, org_id, actor_id, params, context).await
        }
        DomainOp::BackupVerificationOpen => {
            backup_verification_open(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::BackupVerificationRecord => {
            backup_verification_record(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::IncidentAudience => {
            incident_audience(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::IncidentRecordUpdate => {
            incident_record_update(ctx, state, org_id, actor_id, principal, params, context).await
        }
        DomainOp::PatchWindowOpen => {
            patch_window_open(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::PatchWindowConfirm => {
            patch_window_confirm(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::PatchWindowNotify => {
            patch_window_notify(ctx, state, org_id, actor_id, principal, params, context).await
        }
        DomainOp::PatchWindowReviewRisks => {
            patch_window_review_risks(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::PatchWindowLineUpWork => {
            patch_window_line_up_work(ctx, org_id, actor_id, principal, params, context).await
        }
        DomainOp::PatchWindowRecordOutcome => {
            patch_window_record_outcome(ctx, org_id, actor_id, principal, params, context).await
        }
        other => Err(ApiError::Validation(format!(
            "workflow action {other:?} has no seam handler"
        ))),
    }
}

async fn asset_create(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let inputs = context.get("inputs");
    let input_uuid = |key: &str| -> Option<Uuid> {
        inputs
            .and_then(|value| value.get(key))
            .and_then(Value::as_str)
            .and_then(|raw| Uuid::parse_str(raw).ok())
    };
    let client_override = param_uuid(params, "clientId")
        .or_else(|| context_subject_id(context, "client"))
        .or_else(|| input_uuid("client_id"));
    let existing_id = param_uuid(params, "assetId")
        .or_else(|| context_subject_id(context, "asset"))
        .or_else(|| input_uuid("existing_asset_id"));
    if let Some(asset_id) = existing_id {
        let asset = crate::services::asset_onboarding::link_existing_asset(
            &mut ctx.tx,
            org_id,
            principal,
            asset_id,
            client_override,
        )
        .await?;
        audit(
            ctx,
            org_id,
            actor_id,
            "asset.onboarding_linked",
            "asset",
            &asset.id.to_string(),
            json!({
                "client_id": asset.client_id,
                "run_id": context.get("run_id").cloned().unwrap_or(Value::Null),
                "via_workflow": true,
            }),
        )
        .await?;
        return Ok(crate::services::asset_onboarding::asset_output(
            &asset, false,
        ));
    }
    let spec = crate::services::asset_onboarding::spec_from_node(params, inputs)?;
    let asset =
        crate::services::asset_onboarding::create_asset(&mut ctx.tx, org_id, principal, &spec)
            .await?;
    let write_seq = crate::instant::entity_seq(
        ctx,
        crate::instant::SeqSpec {
            entity: "asset",
            entity_id: asset.id,
            version: None,
        },
    )
    .await?;
    ctx.emit(
        types::ASSET_CREATED,
        "asset",
        Some(asset.id.to_string().as_str()),
        &json!({
            "asset_id": asset.id,
            "client_id": asset.client_id,
            "via_workflow": true,
        }),
    )
    .await?;
    crate::instant::record(
        ctx,
        crate::instant::RecordSpec {
            entity: "asset",
            entity_id: asset.id,
            op: "create",
            seq: write_seq,
            before: None,
            after: serde_json::to_value(&asset).unwrap_or(Value::Null),
            updated_at: asset.created_at,
            key: None,
            payload: &asset,
            provenance: Default::default(),
        },
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "asset.created",
        "asset",
        &asset.id.to_string(),
        json!({
            "client_id": asset.client_id,
            "site_id": asset.site_id,
            "tag": asset.tag,
            "kind": asset.kind,
            "run_id": context.get("run_id").cloned().unwrap_or(Value::Null),
            "via_workflow": true,
        }),
    )
    .await?;
    Ok(crate::services::asset_onboarding::asset_output(
        &asset, true,
    ))
}

async fn client_create(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    params: &Value,
    _context: &Value,
) -> ApiResult<Value> {
    let name = param_str(params, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("client.create: name is required".into()))?;
    let today = Utc::now().date_naive();
    let created = core_db::clients::create_client_started(
        &mut *ctx.tx,
        org_id,
        Uuid::now_v7(),
        name,
        param_str(params, "notes"),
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
        Some(actor_id),
        "live",
        created.created_at,
    )
    .await?;
    let client = core_db::clients::get_client(&mut *ctx.tx, org_id, created.id).await?;
    ctx.emit(
        types::CLIENT_CREATED,
        "client",
        Some(&client.id.to_string()),
        &serde_json::to_value(ClientCreated {
            client_id: client.id,
            name: client.name.clone(),
        })
        .unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "client.created",
        "client",
        &client.id.to_string(),
        json!({ "name": client.name, "via_workflow": true }),
    )
    .await?;
    Ok(json!({ "clientId": client.id, "name": client.name }))
}

async fn client_visible(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    principal: &Principal,
    client_id: Option<Uuid>,
) -> bool {
    match client_id {
        None => true,
        Some(client_id) => crate::routes::clients::require_client_visible(
            &mut ctx.tx,
            org_id,
            client_id,
            principal,
        )
        .await
        .is_ok(),
    }
}

async fn client_id_for(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Uuid> {
    let client_id = param_uuid(params, "clientId")
        .or_else(|| context_subject_id(context, "client"))
        .or_else(|| context_id(context, "event.client_id"))
        .ok_or_else(|| {
            ApiError::Validation("node names no clientId and context carried no client".into())
        })?;
    crate::routes::clients::require_client_visible(&mut ctx.tx, org_id, client_id, principal)
        .await?;
    Ok(client_id)
}

async fn contact_create(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let client_id = client_id_for(ctx, org_id, principal, params, context).await?;
    let name = param_str(params, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("contact.create: name is required".into()))?;
    let contact = core_db::clients::create_contact(
        &mut *ctx.tx,
        org_id,
        Uuid::now_v7(),
        client_id,
        None,
        name,
        param_str(params, "email"),
        param_str(params, "phone"),
        param_str(params, "role"),
        false,
    )
    .await?;
    ctx.emit(
        types::CONTACT_CREATED,
        "contact",
        Some(&contact.id.to_string()),
        &serde_json::to_value(ContactCreated {
            contact_id: contact.id,
            client_id: contact.client_id,
            name: contact.name.clone(),
        })
        .unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "contact.created",
        "contact",
        &contact.id.to_string(),
        json!({ "client_id": client_id, "via_workflow": true }),
    )
    .await?;
    Ok(json!({ "contactId": contact.id, "clientId": client_id }))
}

#[allow(clippy::too_many_arguments)]
async fn site_create(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let client_id = client_id_for(ctx, org_id, principal, params, context).await?;
    let name = param_str(params, "name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("site.create: name is required".into()))?;
    let address = params.get("address").and_then(Value::as_object);
    let text = |key: &str| address.and_then(|a| a.get(key)).and_then(Value::as_str);
    let site = core_db::clients::create_site(
        &mut *ctx.tx,
        org_id,
        Uuid::now_v7(),
        client_id,
        name,
        text("line1").or_else(|| text("address")),
        text("city"),
        text("region"),
        text("postalCode").or_else(|| text("postal_code")),
        text("country"),
        None,
        None,
        text("timezone"),
    )
    .await?;
    ctx.emit(
        types::SITE_CREATED,
        "site",
        Some(&site.id.to_string()),
        &serde_json::to_value(SiteCreated {
            site_id: site.id,
            client_id: site.client_id,
            name: site.name.clone(),
        })
        .unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "site.created",
        "site",
        &site.id.to_string(),
        json!({ "client_id": client_id, "via_workflow": true }),
    )
    .await?;
    Ok(json!({ "siteId": site.id, "clientId": client_id }))
}

/// Deterministic outbound Message-ID for a workflow node invocation, so a
/// retried or replayed execution settles the same ledger row.
fn workflow_rfc_message_id(org_id: Uuid, context: &Value) -> String {
    let call_scope = context
        .get("call_scope")
        .and_then(Value::as_str)
        .unwrap_or("");
    let node_key = context
        .get("node_key")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !call_scope.is_empty() && !node_key.is_empty() {
        let digest = Sha256::digest(format!("{org_id}:{call_scope}:{node_key}").as_bytes());
        format!(
            "wf-{}@{}",
            hex::encode(&digest[..16]),
            core_db::emails::OUTBOUND_ID_SUFFIX
        )
    } else {
        core_db::emails::new_outbound_message_id()
    }
}

async fn email_send(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    org_id: Uuid,
    actor_id: Uuid,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let to = param_str(params, "to")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("email.send: to is required".into()))?;
    let subject = param_str(params, "subject")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("email.send: subject is required".into()))?;
    let body = param_str(params, "body")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::Validation("email.send: body is required".into()))?;
    let ticket_id = param_uuid(params, "ticketId")
        .or_else(|| context_subject_id(context, "ticket"))
        .or_else(|| context_id(context, "event.ticket_id"));
    let caps = crate::routes::workflow_templates::org_capability_map(&mut ctx.tx, org_id).await?;
    let configured = caps
        .get("email_transport")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !configured {
        audit(
            ctx,
            org_id,
            actor_id,
            "workflow.email_not_configured",
            "email",
            "none",
            json!({ "requested_by": actor_id, "transport_configured": false }),
        )
        .await?;
        return Ok(json!({
            "status": "not_configured",
            "sent": false,
            "queued": false,
            "messageId": Value::Null,
            "to": to,
            "deliveryState": "not_configured",
        }));
    }
    let rfc_message_id = workflow_rfc_message_id(org_id, context);
    let (message_id, created) = crate::email::enqueue_rendered_outbound_with_id(
        &mut ctx.tx,
        &state.mail,
        org_id,
        to,
        subject,
        body,
        ticket_id,
        crate::email::RenderedSources::unrecorded(),
        rfc_message_id,
    )
    .await?;
    if created {
        audit(
            ctx,
            org_id,
            actor_id,
            "workflow.email_queued",
            "email_message",
            &message_id.to_string(),
            json!({ "ticket_id": ticket_id, "delivery_state": "queued" }),
        )
        .await?;
    }
    Ok(json!({
        "status": "queued",
        "sent": false,
        "queued": true,
        "messageId": message_id,
        "to": to,
        "deliveryState": "queued",
    }))
}

async fn ticket_send_confirmation(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
    let messages = core_db::emails::list_for_ticket(&mut *ctx.tx, org_id, ticket.id)
        .await
        .map_err(ApiError::from)?;
    // list_for_ticket returns newest first; the originating message is the
    // oldest inbound row linked to this ticket.
    let inbound = messages
        .into_iter()
        .rfind(|m| m.direction == EmailDirection::Inbound);
    let (to, in_reply_to, references, threaded) = match inbound {
        Some(msg) => (
            msg.from_address.clone(),
            Some(msg.rfc_message_id.clone()),
            vec![msg.rfc_message_id.clone()],
            true,
        ),
        None => {
            let Some((_, email)) =
                core_db::csat::survey_recipient_for_ticket(&mut ctx.tx, org_id, ticket.id)
                    .await
                    .map_err(ApiError::from)?
            else {
                return Ok(json!({
                    "ticketId": ticket.id,
                    "messageId": Value::Null,
                    "to": Value::Null,
                    "status": "skipped_no_recipient",
                    "threaded": false,
                }));
            };
            (email, None, Vec::new(), false)
        }
    };
    let subject = param_str(params, "subject").filter(|s| !s.trim().is_empty());
    let body = param_str(params, "body").filter(|s| !s.trim().is_empty());
    let html = param_str(params, "html").filter(|s| !s.trim().is_empty());
    // The template editor limits body/html to 64000 characters but places no
    // upper bound on subject. Preserve a migrated subject of any length; the
    // body and HTML parts keep the editor's cap.
    for (label, value) in [("body", body), ("html", html)] {
        if value.is_some_and(|text| text.chars().count() > 64_000) {
            return Err(ApiError::Validation(format!(
                "ticket.sendConfirmation: {label} is at most 64000 characters"
            )));
        }
    }
    let kind = if subject.is_some() || body.is_some() || html.is_some() {
        let (Some(subject), Some(body)) = (subject, body) else {
            return Err(ApiError::Validation(
                "ticket.sendConfirmation: provide both subject and body, or neither".into(),
            ));
        };
        let render_ctx =
            core_db::templates::ticket_render_context(&mut *ctx.tx, org_id, ticket.id, actor_id)
                .await
                .map_err(ApiError::from)?
                .to_map();
        let rendered_subject = tmpl::render(TemplateKind::Email, subject, &render_ctx)
            .map_err(|e| ApiError::Validation(format!("ticket.sendConfirmation subject: {e}")))?;
        let rendered_body = tmpl::render(TemplateKind::Email, body, &render_ctx)
            .map_err(|e| ApiError::Validation(format!("ticket.sendConfirmation body: {e}")))?;
        let rendered_html = match html {
            Some(html) => {
                let html_ctx: tmpl::RenderContext = render_ctx
                    .iter()
                    .map(|(key, value)| (key.clone(), core_mail::outbound::escape_html(value)))
                    .collect();
                Some(
                    tmpl::render(TemplateKind::Email, html, &html_ctx).map_err(|e| {
                        ApiError::Validation(format!("ticket.sendConfirmation html: {e}"))
                    })?,
                )
            }
            None => None,
        };
        OutboundKind::Templated {
            subject: rendered_subject,
            body: rendered_body,
            html: rendered_html,
        }
    } else {
        OutboundKind::TicketCreatedConfirmation {
            ticket_number: ticket.number.0.clone(),
            ticket_title: ticket.title.clone(),
        }
    };
    let rfc_message_id = workflow_rfc_message_id(org_id, context);
    let (message_id, created) = crate::email::enqueue_outbound_with_id(
        &mut ctx.tx,
        crate::email::OutboundEnqueue {
            mail: &state.mail,
            org_id,
            to_addresses: vec![to.clone()],
            kind: &kind,
            in_reply_to,
            references,
            ticket_id: Some(ticket.id),
            // The confirmation is the product writing back to the sender of an
            // inbound message: nobody in the org composed it, so no personal
            // signature applies and the workspace/board block closes it.
            signer: None,
            overrides: crate::email::EnvelopeOverrides::default(),
        },
        Some(rfc_message_id),
    )
    .await?;
    if created {
        if let Some(message_id) = message_id {
            audit(
                ctx,
                org_id,
                actor_id,
                "workflow.confirmation_queued",
                "email_message",
                &message_id.to_string(),
                json!({
                    "ticket_id": ticket.id,
                    "to": to,
                    "threaded": threaded,
                }),
            )
            .await?;
        }
    }
    Ok(json!({
        "ticketId": ticket.id,
        "messageId": message_id,
        "to": to,
        "status": if created { "queued" } else { "already_queued" },
        "threaded": threaded,
    }))
}

async fn project_create(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let name = param_str(params, "name")
        .or_else(|| param_str(params, "title"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("project.create: name is required".into()))?;
    let client_id =
        param_uuid(params, "clientId").or_else(|| context_subject_id(context, "client"));
    if let Some(client_id) = client_id {
        crate::routes::clients::require_client_visible(&mut ctx.tx, org_id, client_id, principal)
            .await?;
    }
    let parse_date = |key: &str, raw: Option<&str>| -> ApiResult<Option<NaiveDate>> {
        let Some(raw) = raw else { return Ok(None) };
        let head = raw.get(..10).ok_or_else(|| {
            ApiError::Validation(format!("project.create: {key} must be YYYY-MM-DD"))
        })?;
        NaiveDate::parse_from_str(head, "%Y-%m-%d")
            .map(Some)
            .map_err(|_| ApiError::Validation(format!("project.create: {key} must be YYYY-MM-DD")))
    };
    let start_date = parse_date("startsAt", param_str(params, "startsAt"))?;
    let due_date = parse_date("dueDate", param_str(params, "dueDate"))?;
    if params
        .get("reuseExisting")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        if let Some(existing) =
            core_db::projects::find_project_by_name(&mut *ctx.tx, org_id, name).await?
        {
            if existing.client_id != client_id {
                return Err(ApiError::Conflict(
                    "project.create: that project name belongs to another client".into(),
                ));
            }
            return Ok(json!({ "projectId": existing.id, "name": existing.name, "reused": true }));
        }
    }
    let project = core_db::projects::insert_project(
        &mut *ctx.tx,
        core_db::projects::NewProject {
            id: Uuid::now_v7(),
            org_id,
            client_id,
            name,
            description: param_str(params, "description"),
            billing_method: BillingMethod::NonBillable,
            budget_minor: None,
            currency: None,
            start_date,
            due_date,
            billing_contract_id: None,
        },
    )
    .await?;
    ctx.emit(
        types::PROJECT_CREATED,
        "project",
        Some(&project.id.to_string()),
        &serde_json::to_value(core_domain::events::ProjectCreated {
            project: project.clone(),
        })
        .unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "project.created",
        "project",
        &project.id.to_string(),
        json!({ "client_id": client_id, "via_workflow": true }),
    )
    .await?;
    Ok(json!({ "projectId": project.id, "name": project.name }))
}

async fn project_task_create(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    _context: &Value,
) -> ApiResult<Value> {
    let project_id = param_uuid(params, "projectId")
        .ok_or_else(|| ApiError::Validation("projectTask.create: projectId is required".into()))?;
    let project = core_db::projects::get_project(&mut *ctx.tx, org_id, project_id).await?;
    if let Some(client_id) = project.client_id {
        crate::routes::clients::require_client_visible(&mut ctx.tx, org_id, client_id, principal)
            .await?;
    }
    let phase_id = param_uuid(params, "phaseId");
    if let Some(phase_id) = phase_id {
        let phase = core_db::projects::get_phase(&mut *ctx.tx, org_id, phase_id).await?;
        if phase.project_id != project_id {
            return Err(ApiError::Validation(
                "phaseId belongs to a different project".into(),
            ));
        }
    }
    let title = param_str(params, "name")
        .or_else(|| param_str(params, "title"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("projectTask.create: name is required".into()))?;
    let assignee_id = param_uuid(params, "assigneeId");
    if let Some(assignee_id) = assignee_id {
        require_user_active(ctx, org_id, assignee_id, "projectTask.create").await?;
    }
    let due_at = parse_instant(param_str(params, "dueAt"));
    let task = core_db::projects::insert_task(
        &mut *ctx.tx,
        core_db::projects::NewTask {
            id: Uuid::now_v7(),
            org_id,
            project_id,
            phase_id,
            title,
            description: param_str(params, "description"),
            assignee_id,
            sort_order: 0,
            is_milestone: false,
            milestone_amount_minor: None,
            milestone_currency: None,
            due_at,
            start_at: None,
            duration_minutes: None,
            effort_estimate_minutes: None,
            effort_remaining_minutes: None,
            work_type: None,
            priority: None,
            role_key: None,
            required_skills: &[],
            is_critical: false,
            external_owner: None,
            calendar_pin: None,
        },
    )
    .await?;
    ctx.emit(
        types::PROJECT_TASK_CREATED,
        "project_task",
        Some(&task.id.to_string()),
        &serde_json::to_value(ProjectTaskCreated { task: task.clone() }).unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "project.task_created",
        "project_task",
        &task.id.to_string(),
        json!({ "project_id": project_id, "assignee_id": assignee_id, "via_workflow": true }),
    )
    .await?;
    Ok(json!({
        "taskId": task.id,
        "projectId": project_id,
        "assigneeId": assignee_id,
        "dueAt": due_at,
    }))
}

async fn project_task_assign(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    _context: &Value,
) -> ApiResult<Value> {
    let task_id = param_uuid(params, "taskId")
        .ok_or_else(|| ApiError::Validation("projectTask.assign: taskId is required".into()))?;
    let assignee_id = param_uuid(params, "assigneeId")
        .ok_or_else(|| ApiError::Validation("projectTask.assign: assigneeId is required".into()))?;
    let task = core_db::projects::get_task(&mut *ctx.tx, org_id, task_id)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let project = core_db::projects::get_project(&mut *ctx.tx, org_id, task.project_id).await?;
    if let Some(client_id) = project.client_id {
        crate::routes::clients::require_client_visible(&mut ctx.tx, org_id, client_id, principal)
            .await?;
    }
    require_user_active(ctx, org_id, assignee_id, "projectTask.assign").await?;
    let updated = core_db::projects::update_task(
        &mut *ctx.tx,
        org_id,
        task_id,
        core_db::projects::TaskPatch {
            assignee_id: Some(Some(assignee_id)),
            ..Default::default()
        },
    )
    .await?;
    ctx.emit(
        types::PROJECT_TASK_UPDATED,
        "project_task",
        Some(&updated.id.to_string()),
        &serde_json::to_value(ProjectTaskUpdated {
            task_id: updated.id,
            project_id: updated.project_id,
        })
        .unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "project.task_assigned",
        "project_task",
        &updated.id.to_string(),
        json!({ "assignee_id": assignee_id, "previous_assignee_id": task.assignee_id, "via_workflow": true }),
    )
    .await?;
    Ok(json!({ "taskId": updated.id, "assigneeId": assignee_id }))
}

async fn ticket_set_tags(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
    let requested: Vec<String> = params
        .get("tags")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut wanted: Vec<core_domain::entities::Tag> = Vec::new();
    for name in &requested {
        let tag = core_db::tags::get_tag_by_name(&mut *ctx.tx, org_id, name)
            .await
            .map_err(|_| {
                ApiError::Validation(format!(
                    "ticket.setTags: tag {name:?} does not exist in this org"
                ))
            })?;
        if !wanted.iter().any(|t| t.id == tag.id) {
            wanted.push(tag);
        }
    }
    let current = core_db::tags::list_ticket_tags(&mut *ctx.tx, org_id, ticket.id).await?;
    for tag in &current {
        if !wanted.iter().any(|t| t.id == tag.id) {
            core_db::tags::remove_tag(&mut *ctx.tx, org_id, ticket.id, tag.id).await?;
            ctx.emit(
                types::TICKET_TAGS_CHANGED,
                "ticket",
                Some(&ticket.id.to_string()),
                &serde_json::to_value(core_domain::events::TicketTagsChanged {
                    ticket_id: ticket.id,
                    board_id: ticket.board_id,
                    tag_id: tag.id,
                    applied: false,
                    changed_by: Some(actor_id),
                })
                .unwrap_or_default(),
            )
            .await?;
        }
    }
    for tag in &wanted {
        if !current.iter().any(|t| t.id == tag.id) {
            core_db::tags::apply_tag(&mut *ctx.tx, org_id, ticket.id, tag.id, Some(actor_id))
                .await?;
            ctx.emit(
                types::TICKET_TAGS_CHANGED,
                "ticket",
                Some(&ticket.id.to_string()),
                &serde_json::to_value(core_domain::events::TicketTagsChanged {
                    ticket_id: ticket.id,
                    board_id: ticket.board_id,
                    tag_id: tag.id,
                    applied: true,
                    changed_by: Some(actor_id),
                })
                .unwrap_or_default(),
            )
            .await?;
        }
    }
    audit(
        ctx,
        org_id,
        actor_id,
        "ticket.tags_set",
        "ticket",
        &ticket.id.to_string(),
        json!({ "tags": requested, "via_workflow": true }),
    )
    .await?;
    Ok(json!({
        "ticketId": ticket.id,
        "tags": wanted.iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
    }))
}

async fn ticket_add_checklist_item(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
    let text = param_str(params, "text")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("ticket.addChecklistItem: text is required".into()))?;
    if text.chars().count() > 500 {
        return Err(ApiError::Validation(
            "ticket.addChecklistItem: text is at most 500 characters".into(),
        ));
    }
    let existing = core_db::tickets::list_checklist(&mut *ctx.tx, org_id, ticket.id)
        .await
        .map_err(ApiError::from)?;
    let item_id = Uuid::now_v7();
    core_db::tickets::add_checklist_item(
        &mut *ctx.tx,
        item_id,
        org_id,
        ticket.id,
        text,
        existing.len() as i32,
    )
    .await
    .map_err(ApiError::from)?;
    let (items, _) = core_db::checklists::view(&mut ctx.tx, org_id, ticket.id)
        .await
        .map_err(ApiError::from)?;
    let mut payload = serde_json::to_value(core_domain::events::TicketChecklistUpdated {
        ticket_id: ticket.id,
        board_id: ticket.board_id,
        items,
        updated_by: Some(actor_id),
    })
    .unwrap_or_default();
    payload["via_automation"] = json!(true);
    ctx.emit(
        types::TICKET_CHECKLIST_UPDATED,
        "ticket",
        Some(ticket.id.to_string().as_str()),
        &payload,
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "ticket.checklist_item_added",
        "checklist_item",
        &item_id.to_string(),
        json!({ "ticket_id": ticket.id, "via_workflow": true }),
    )
    .await?;
    Ok(json!({ "ticketId": ticket.id, "itemId": item_id }))
}

async fn ticket_move_to_board(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
    let target_board_id = param_uuid(params, "boardId")
        .ok_or_else(|| ApiError::Validation("ticket.moveToBoard: boardId is required".into()))?;
    if target_board_id == ticket.board_id {
        return Err(ApiError::Validation(
            "the ticket is already on that board".into(),
        ));
    }
    let target_board = core_db::boards::get_board(&mut *ctx.tx, org_id, target_board_id).await?;
    crate::routes::board_access::authorize_board_op(
        &mut ctx.tx,
        principal,
        ticket.board_id,
        BoardOp::WorkTicket,
    )
    .await?;
    crate::routes::board_access::authorize_board_op(
        &mut ctx.tx,
        principal,
        target_board_id,
        BoardOp::CreateTicket,
    )
    .await?;
    let statuses = core_db::boards::list_statuses(&mut *ctx.tx, target_board_id).await?;
    let target = if let Some(pinned) =
        param_str(params, "statusId").and_then(|raw| Uuid::parse_str(raw).ok())
    {
        statuses
            .iter()
            .find(|s| s.id == pinned)
            .cloned()
            .ok_or_else(|| {
                ApiError::Validation("statusId does not belong to the target board".into())
            })?
    } else if let Some(name) = param_str(params, "status") {
        statuses
            .iter()
            .find(|s| s.name == name)
            .cloned()
            .ok_or_else(|| {
                ApiError::Validation(format!("target board has no status named {name:?}"))
            })?
    } else {
        statuses
            .iter()
            .find(|s| s.category == ticket.category)
            .cloned()
            .ok_or_else(|| {
                ApiError::Validation(
                    "target board has no status in the ticket's semantic category; name one explicitly"
                        .into(),
                )
            })?
    };
    if target.category == core_domain::status::TicketStatusCategory::Closed {
        crate::routes::board_access::authorize_board_op(
            &mut ctx.tx,
            principal,
            target_board_id,
            BoardOp::CloseTicket,
        )
        .await?;
    }
    core_db::tickets::move_to_board(&mut *ctx.tx, org_id, ticket.id, target_board_id, target.id)
        .await?;
    let instantiated =
        core_db::checklists::instantiate_missing(&mut ctx.tx, org_id, target_board_id, ticket.id)
            .await?;
    if instantiated > 0 {
        let checklist = core_db::tickets::list_checklist(&mut *ctx.tx, org_id, ticket.id).await?;
        ctx.emit(
            types::TICKET_CHECKLIST_UPDATED,
            "ticket",
            Some(&ticket.id.to_string()),
            &serde_json::to_value(core_domain::events::TicketChecklistUpdated {
                ticket_id: ticket.id,
                board_id: target_board_id,
                items: checklist,
                updated_by: Some(actor_id),
            })
            .unwrap_or_default(),
        )
        .await?;
    }
    let after = core_db::tickets::get_ticket(&mut *ctx.tx, org_id, ticket.id).await?;
    ctx.emit(
        types::TICKET_BOARD_MOVED,
        "ticket",
        Some(&after.id.to_string()),
        &json!({
            "ticket_id": after.id,
            "number": after.number.0,
            "from_board_id": ticket.board_id,
            "to_board_id": after.board_id,
            "from_status": ticket.status_id,
            "to_status": target.name,
            "to_status_id": target.id,
            "from_category": ticket.category.as_str(),
            "to_category": target.category.as_str(),
            "sla_reset": false,
            "moved_by": actor_id,
            "occurred_at": Utc::now(),
            "via_automation": true,
        }),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "ticket.board_move",
        "ticket",
        &after.id.to_string(),
        json!({
            "from_board_id": ticket.board_id,
            "to_board_id": after.board_id,
            "from_status_id": ticket.status_id,
            "to_status_id": target.id,
            "via_workflow": true,
        }),
    )
    .await?;
    Ok(json!({
        "ticketId": after.id,
        "boardId": target_board.id,
        "status": target.name,
    }))
}

async fn ticket_apply_sla(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
    let policy = if let Some(policy_id) = param_uuid(params, "policyId") {
        core_db::sla::get_policy_by_id(&mut ctx.tx, org_id, policy_id)
            .await
            .map_err(|_| {
                ApiError::Validation("ticket.applySla: policyId is not a policy in this org".into())
            })?
    } else {
        core_db::sla::get_default_policy(&mut *ctx.tx, org_id)
            .await
            .map_err(|_| {
                ApiError::Validation("ticket.applySla: this org has no default SLA policy".into())
            })?
    };
    let existing = core_db::sla::get_ticket_state(&mut *ctx.tx, ticket.id)
        .await
        .ok()
        .flatten();
    let mut state = core_domain::entities::TicketSlaState::init(
        org_id,
        ticket.id,
        &policy,
        ticket.priority,
        ticket.created_at,
    );
    if let Some(existing) = existing {
        state.first_responded_at = existing.first_responded_at;
        state.paused_business_secs = existing.paused_business_secs;
        state.paused_since = existing.paused_since;
        state.breached = existing.breached;
    }
    core_db::sla::upsert_ticket_state(&mut *ctx.tx, &state).await?;
    ctx.emit(
        types::TICKET_UPDATED,
        "ticket",
        Some(&ticket.id.to_string()),
        &json!({
            "ticket_id": ticket.id,
            "board_id": ticket.board_id,
            "sla_policy_id": policy.id,
            "priority": ticket.priority.as_str(),
            "via_automation": true,
        }),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "ticket.sla_applied",
        "ticket",
        &ticket.id.to_string(),
        json!({
            "policy_id": policy.id,
            "priority": ticket.priority.as_str(),
            "first_response_due": state.first_response_due,
            "resolution_due": state.resolution_due,
            "via_workflow": true,
        }),
    )
    .await?;
    Ok(json!({
        "ticketId": ticket.id,
        "policyId": policy.id,
        "priority": ticket.priority.as_str(),
        "firstResponseDue": state.first_response_due,
        "resolutionDue": state.resolution_due,
        "recalculated": true,
    }))
}

async fn ticket_verify_first_response(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
    let Some((comment_id, responded_at)) =
        core_db::tickets::earliest_staff_comment(&mut ctx.tx, org_id, ticket.id).await?
    else {
        return Err(ApiError::Validation(format!(
            "ticket.verifyFirstResponse: ticket {} has no real staff-authored response to link",
            ticket.id
        )));
    };
    core_db::sla::mark_first_response(&mut *ctx.tx, ticket.id, responded_at).await?;
    let state = core_db::sla::get_ticket_state(&mut *ctx.tx, ticket.id)
        .await
        .ok()
        .flatten();
    ctx.emit(
        types::TICKET_UPDATED,
        "ticket",
        Some(&ticket.id.to_string()),
        &json!({
            "ticket_id": ticket.id,
            "board_id": ticket.board_id,
            "first_response_comment_id": comment_id,
            "first_responded_at": responded_at,
            "via_automation": true,
        }),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "ticket.first_response_verified",
        "ticket",
        &ticket.id.to_string(),
        json!({
            "comment_id": comment_id,
            "responded_at": responded_at,
            "via_workflow": true,
        }),
    )
    .await?;
    Ok(json!({
        "ticketId": ticket.id,
        "commentId": comment_id,
        "respondedAt": responded_at,
        "firstResponseDue": state.and_then(|s| s.first_response_due),
        "verified": true,
    }))
}

async fn user_disable(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let target_id = param_uuid(params, "userId")
        .or_else(|| context_subject_id(context, "user"))
        .ok_or_else(|| ApiError::Validation("user.disable: userId is required".into()))?;
    if target_id == actor_id {
        return Err(ApiError::Validation(
            "user.disable: you cannot deactivate your own account".into(),
        ));
    }
    core_db::org_users::lock_owner_guard(&mut ctx.tx, org_id).await?;
    let before = core_db::org_users::get_entry(&mut *ctx.tx, org_id, target_id)
        .await
        .map_err(|e| match e {
            DbError::NotFound => ApiError::NotFound,
            other => other.into(),
        })?;
    if !before.is_active {
        return Ok(json!({
            "userId": before.id,
            "email": before.email,
            "deactivatedAt": Value::Null,
            "sessionsRevoked": 0,
            "alreadyInactive": true,
        }));
    }
    let role = before.org_role.as_deref();
    if matches!(role, Some("owner")) {
        let owners =
            core_db::org_users::count_active_with_builtin_role(&mut *ctx.tx, org_id, "owner")
                .await?;
        if owners <= 1 {
            return Err(ApiError::Conflict(
                "user.disable: cannot deactivate the last active owner".into(),
            ));
        }
    }
    if matches!(role, Some("owner") | Some("admin")) {
        let owners =
            core_db::org_users::count_active_with_builtin_role(&mut *ctx.tx, org_id, "owner")
                .await?;
        let admins =
            core_db::org_users::count_active_with_builtin_role(&mut *ctx.tx, org_id, "admin")
                .await?;
        if owners + admins <= 1 {
            return Err(ApiError::Conflict(
                "user.disable: cannot deactivate the last active owner or admin".into(),
            ));
        }
    }
    let after = core_db::org_users::set_active(&mut *ctx.tx, org_id, target_id, false).await?;
    let sessions = core_db::org_users::revoke_all_sessions(&mut *ctx.tx, target_id).await?;
    ctx.emit(
        types::USER_DEACTIVATED,
        "user",
        Some(&target_id.to_string()),
        &serde_json::to_value(UserDeactivated { user_id: target_id }).unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "org_user.deactivated",
        "user",
        &target_id.to_string(),
        json!({ "email": after.email, "sessions_revoked": sessions, "via_workflow": true }),
    )
    .await?;
    Ok(json!({
        "userId": target_id,
        "email": after.email,
        "deactivatedAt": Utc::now(),
        "sessionsRevoked": sessions,
        "alreadyInactive": false,
    }))
}

async fn portal_user_disable(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let portal_user = if let Some(id) = param_uuid(params, "portalUserId") {
        core_db::portal::get_portal_user(&mut *ctx.tx, org_id, id)
            .await
            .map_err(|_| ApiError::NotFound)?
    } else {
        let client_id = param_uuid(params, "clientId")
            .or_else(|| context_subject_id(context, "client"))
            .ok_or_else(|| {
                ApiError::Validation(
                    "portalUser.disable: portalUserId or clientId/email is required".into(),
                )
            })?;
        let email = param_str(params, "email")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::Validation(
                    "portalUser.disable: portalUserId or clientId + email is required".into(),
                )
            })?;
        let users =
            core_db::portal::list_portal_users(&mut *ctx.tx, org_id, Some(client_id)).await?;
        users
            .into_iter()
            .find(|u| u.email.eq_ignore_ascii_case(email))
            .ok_or_else(|| ApiError::NotFound)?
    };
    crate::routes::clients::require_client_visible(
        &mut ctx.tx,
        org_id,
        portal_user.client_id,
        principal,
    )
    .await?;
    let updated = core_db::portal::update_portal_user(
        &mut *ctx.tx,
        org_id,
        portal_user.id,
        PortalUserPatch {
            display_name: None,
            role: None::<PortalRole>,
            status: Some(PortalUserStatus::Disabled),
            password_hash: None,
        },
    )
    .await?;
    ctx.emit(
        types::PORTAL_USER_UPDATED,
        "portal_user",
        Some(&updated.id.to_string()),
        &json!({
            "portal_user_id": updated.id,
            "client_id": updated.client_id,
            "role": updated.role.as_str(),
            "status": updated.status.as_str(),
            "via_automation": true,
        }),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "portal.user_updated",
        "portal_user",
        &updated.id.to_string(),
        json!({
            "status_changed": true,
            "status": updated.status.as_str(),
            "client_id": updated.client_id,
            "via_workflow": true,
        }),
    )
    .await?;
    Ok(json!({
        "portalUserId": updated.id,
        "clientId": updated.client_id,
        "status": updated.status.as_str(),
        "disabledAt": updated.updated_at,
    }))
}

async fn api_key_revoke_owned(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let target_id = param_uuid(params, "userId")
        .or_else(|| context_subject_id(context, "user"))
        .ok_or_else(|| ApiError::Validation("apiKey.revokeOwned: userId is required".into()))?;
    let keys = core_db::webhooks::list_api_keys(&mut *ctx.tx, org_id).await?;
    let owned: Vec<_> = keys
        .into_iter()
        .filter(|k| k.created_by == Some(target_id) && k.revoked_at.is_none())
        .collect();
    let mut revoked = Vec::new();
    for key in owned {
        if core_db::webhooks::revoke_api_key(&mut *ctx.tx, org_id, key.id)
            .await
            .is_ok()
        {
            revoked.push(key.id.to_string());
            ctx.emit(
                "api_key.revoked",
                "api_key",
                Some(&key.id.to_string()),
                &json!({
                    "key_id": key.id,
                    "name": key.name,
                    "prefix": key.prefix,
                    "created_by": target_id,
                    "revoked_by": actor_id,
                    "via_automation": true,
                }),
            )
            .await?;
            audit(
                ctx,
                org_id,
                actor_id,
                "apikey.revoked",
                "api_key",
                &key.id.to_string(),
                json!({ "name": key.name, "created_by": target_id, "via_workflow": true }),
            )
            .await?;
        }
    }
    Ok(json!({
        "userId": target_id,
        "revokedIds": revoked,
        "count": revoked.len(),
    }))
}

async fn user_offboarding_inventory(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let target_id = param_uuid(params, "userId")
        .or_else(|| context_subject_id(context, "user"))
        .ok_or_else(|| {
            ApiError::Validation("user.offboardingInventory: userId is required".into())
        })?;
    let user = core_db::users::get_user(&mut *ctx.tx, org_id, target_id)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let keys = core_db::webhooks::list_api_keys(&mut *ctx.tx, org_id).await?;
    let api_keys: Vec<Value> = keys
        .into_iter()
        .filter(|k| k.created_by == Some(target_id) && k.revoked_at.is_none())
        .map(|k| {
            json!({
                "id": k.id,
                "name": k.name,
                "prefix": k.prefix,
                "scopes": k.scopes,
                "created_at": k.created_at,
            })
        })
        .collect();
    let tickets = core_db::tickets::open_for_assignee(&mut ctx.tx, org_id, target_id).await?;
    let ticket_ids: Vec<Uuid> = tickets.iter().map(|t| t.id).collect();
    let visible_tickets = crate::routes::board_access::visible_ticket_ids(
        &mut ctx.tx,
        principal,
        org_id,
        &ticket_ids,
    )
    .await?;
    let mut open_tickets = Vec::new();
    for t in tickets {
        if !visible_tickets.contains(&t.id)
            || !client_visible(ctx, org_id, principal, t.client_id).await
        {
            continue;
        }
        open_tickets.push(json!({
            "id": t.id,
            "number": t.number,
            "title": t.title,
            "board_id": t.board_id,
            "priority": t.priority.as_str(),
            "client_id": t.client_id,
            "due_at": t.due_at,
        }));
    }
    let tasks = core_db::projects::open_tasks_for_assignee(&mut ctx.tx, org_id, target_id).await?;
    let mut project_tasks = Vec::new();
    for t in tasks {
        let client_id = core_db::projects::get_project(&mut *ctx.tx, org_id, t.project_id)
            .await
            .ok()
            .and_then(|project| project.client_id);
        if !client_visible(ctx, org_id, principal, client_id).await {
            continue;
        }
        project_tasks.push(json!({
            "id": t.id,
            "project_id": t.project_id,
            "title": t.title,
            "status": t.status.as_str(),
            "due_at": t.due_at,
        }));
    }
    let checkouts = core_db::tools::list_checkouts(
        &mut ctx.tx,
        org_id,
        &core_db::tools::CheckoutFilter {
            status: Some("open"),
            holder_user_id: Some(target_id),
            kit_id: None,
            overdue_only: false,
            limit: 100,
        },
    )
    .await?;
    let tool_checkouts: Vec<Value> = checkouts
        .into_iter()
        .map(|c| {
            json!({
                "id": c.id,
                "kit_id": c.kit_id,
                "due_at": c.due_at,
                "status": c.status,
            })
        })
        .collect();
    let shares =
        core_db::share_links::list_active_created_by(&mut ctx.tx, org_id, target_id).await?;
    let share_links: Vec<Value> = shares
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "subject_kind": s.subject_kind.as_str(),
                "subject_id": s.subject_id,
                "label": s.label,
                "expires_at": s.expires_at,
                "created_at": s.created_at,
            })
        })
        .collect();
    audit(
        ctx,
        org_id,
        actor_id,
        "workflow.offboarding_inventory_listed",
        "user",
        &target_id.to_string(),
        json!({
            "api_keys": api_keys.len(),
            "open_tickets": open_tickets.len(),
            "project_tasks": project_tasks.len(),
            "tool_checkouts": tool_checkouts.len(),
            "share_links": share_links.len(),
            "via_workflow": true,
        }),
    )
    .await?;
    Ok(json!({
        "userId": user.id,
        "email": user.email,
        "apiKeys": api_keys,
        "openTickets": open_tickets,
        "projectTasks": project_tasks,
        "toolCheckouts": tool_checkouts,
        "shareLinks": share_links,
    }))
}

async fn user_onboarding_status(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let target_id = param_uuid(params, "userId")
        .or_else(|| context_subject_id(context, "user"))
        .ok_or_else(|| ApiError::Validation("user.onboardingStatus: userId is required".into()))?;
    let user = core_db::users::get_user(&mut *ctx.tx, org_id, target_id)
        .await
        .map_err(|_| ApiError::NotFound)?;
    let roles = core_db::users::effective_roles_for_user(&mut *ctx.tx, target_id, org_id).await?;
    let role_names: Vec<String> = roles
        .into_iter()
        .map(|role| match role.builtin {
            Some(builtin) => builtin.as_str().to_string(),
            None => role.name,
        })
        .collect();
    let invite_state = if user.is_active { "active" } else { "pending" };
    let checkouts = core_db::tools::list_checkouts(
        &mut ctx.tx,
        org_id,
        &core_db::tools::CheckoutFilter {
            status: None,
            holder_user_id: Some(target_id),
            kit_id: None,
            overdue_only: false,
            limit: 50,
        },
    )
    .await?;
    let tool_checkouts: Vec<Value> = checkouts
        .into_iter()
        .map(|checkout| {
            json!({
                "id": checkout.id,
                "kitId": checkout.kit_id,
                "fromLocationId": checkout.from_location_id,
                "dueAt": checkout.due_at,
                "status": checkout.status,
            })
        })
        .collect();
    let serials = core_db::tools::serial_whereabouts(
        &mut ctx.tx,
        org_id,
        &core_db::tools::WhereaboutsFilter {
            stock_item_id: None,
            location_id: None,
            status: None,
            holder_user_id: Some(target_id),
            is_tool: None,
            overdue_only: false,
            limit: 100,
        },
    )
    .await?;
    let equipment_serials: Vec<Value> = serials
        .into_iter()
        .map(|unit| {
            json!({
                "serialId": unit.id,
                "stockItemId": unit.stock_item_id,
                "itemName": unit.item_name,
                "serialNumber": unit.serial_number,
                "isTool": unit.is_tool,
                "status": unit.status,
                "checkoutId": unit.checkout_id,
                "loanId": unit.loan_id,
                "dueAt": unit.due_at,
                "expectedReturnAt": unit.expected_return_at,
                "locationId": unit.location_id,
                "locationName": unit.location_name,
                "clientId": unit.serial_client_id,
            })
        })
        .collect();
    let locations =
        core_db::stock::list_stock_locations(&mut ctx.tx, org_id, None, true, 200).await?;
    let assigned: Vec<_> = locations
        .into_iter()
        .filter(|location| location.assigned_user_id == Some(target_id))
        .collect();
    let assigned_ids: Vec<Uuid> = assigned.iter().map(|location| location.id).collect();
    let assigned_locations: Vec<Value> = assigned
        .into_iter()
        .map(|location| {
            json!({
                "id": location.id,
                "name": location.name,
                "kind": location.kind,
                "code": location.code,
            })
        })
        .collect();
    audit(
        ctx,
        org_id,
        actor_id,
        "workflow.onboarding_status_read",
        "user",
        &target_id.to_string(),
        json!({
            "active": user.is_active,
            "invite_state": invite_state,
            "roles": role_names,
            "tool_checkouts": tool_checkouts.len(),
            "equipment_serials": equipment_serials.len(),
            "assigned_locations": assigned_locations.len(),
            "via_workflow": true,
        }),
    )
    .await?;
    Ok(json!({
        "userId": user.id,
        "email": user.email,
        "displayName": user.display_name,
        "isActive": user.is_active,
        "inviteState": invite_state,
        "roles": role_names,
        "toolCheckouts": tool_checkouts,
        "equipmentSerials": equipment_serials,
        "assignedStockLocationIds": assigned_ids,
        "assignedStockLocations": assigned_locations,
    }))
}

async fn user_reassign_open_work(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let from_id = param_uuid(params, "fromUserId")
        .or_else(|| context_subject_id(context, "user"))
        .ok_or_else(|| {
            ApiError::Validation("user.reassignOpenWork: fromUserId is required".into())
        })?;
    let to_id = param_uuid(params, "toUserId").ok_or_else(|| {
        ApiError::Validation("user.reassignOpenWork: toUserId is required".into())
    })?;
    if from_id == to_id {
        return Err(ApiError::Validation(
            "user.reassignOpenWork: source and target user are the same".into(),
        ));
    }
    require_user_active(ctx, org_id, to_id, "user.reassignOpenWork").await?;
    let include_tickets = params
        .get("includeTickets")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let include_tasks = params
        .get("includeProjectTasks")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut ticket_ids = Vec::new();
    if include_tickets {
        let tickets = core_db::tickets::open_for_assignee(&mut ctx.tx, org_id, from_id).await?;
        let candidate_ticket_ids: Vec<Uuid> = tickets.iter().map(|ticket| ticket.id).collect();
        let visible_tickets = crate::routes::board_access::visible_ticket_ids(
            &mut ctx.tx,
            principal,
            org_id,
            &candidate_ticket_ids,
        )
        .await?;
        for ticket in tickets {
            if !visible_tickets.contains(&ticket.id)
                || !client_visible(ctx, org_id, principal, ticket.client_id).await
            {
                continue;
            }
            crate::routes::board_access::authorize_board_op(
                &mut ctx.tx,
                principal,
                ticket.board_id,
                BoardOp::WorkTicket,
            )
            .await?;
            core_db::tickets::update_ticket(
                &mut *ctx.tx,
                org_id,
                ticket.id,
                core_db::tickets::TicketPatch {
                    title: None,
                    body: None,
                    priority: None,
                    assignee_id: Some(Some(to_id)),
                    client_id: None,
                    site_id: None,
                    contact_id: None,
                    due_at: None,
                    type_id: None,
                    category_id: None,
                },
            )
            .await?;
            ctx.emit(
                types::TICKET_ASSIGNED,
                "ticket",
                Some(&ticket.id.to_string()),
                &serde_json::to_value(TicketAssigned {
                    ticket_id: ticket.id,
                    board_id: ticket.board_id,
                    assignee_id: Some(to_id),
                    assigned_by: Some(actor_id),
                })
                .unwrap_or_default(),
            )
            .await?;
            ticket_ids.push(ticket.id.to_string());
        }
    }
    let mut task_ids = Vec::new();
    if include_tasks {
        require_permission(
            principal,
            Permission::Matrix {
                module: Module::Projects,
                action: Action::Edit,
            },
        )?;
        let tasks =
            core_db::projects::open_tasks_for_assignee(&mut ctx.tx, org_id, from_id).await?;
        for task in tasks {
            let client_id = core_db::projects::get_project(&mut *ctx.tx, org_id, task.project_id)
                .await
                .ok()
                .and_then(|project| project.client_id);
            if !client_visible(ctx, org_id, principal, client_id).await {
                continue;
            }
            let updated = core_db::projects::update_task(
                &mut *ctx.tx,
                org_id,
                task.id,
                core_db::projects::TaskPatch {
                    assignee_id: Some(Some(to_id)),
                    ..Default::default()
                },
            )
            .await?;
            ctx.emit(
                types::PROJECT_TASK_UPDATED,
                "project_task",
                Some(&updated.id.to_string()),
                &serde_json::to_value(ProjectTaskUpdated {
                    task_id: updated.id,
                    project_id: updated.project_id,
                })
                .unwrap_or_default(),
            )
            .await?;
            task_ids.push(updated.id.to_string());
        }
    }
    audit(
        ctx,
        org_id,
        actor_id,
        "workflow.open_work_reassigned",
        "user",
        &from_id.to_string(),
        json!({
            "to_user_id": to_id,
            "tickets": ticket_ids.len(),
            "project_tasks": task_ids.len(),
            "via_workflow": true,
        }),
    )
    .await?;
    Ok(json!({
        "fromUserId": from_id,
        "toUserId": to_id,
        "reassignedTicketIds": ticket_ids,
        "reassignedProjectTaskIds": task_ids,
        "tickets": ticket_ids.len(),
        "projectTasks": task_ids.len(),
    }))
}

async fn secret_revoke_owned_shares(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let target_id = param_uuid(params, "userId")
        .or_else(|| context_subject_id(context, "user"))
        .ok_or_else(|| {
            ApiError::Validation("secret.revokeOwnedShares: userId is required".into())
        })?;
    let links =
        core_db::share_links::list_active_created_by(&mut ctx.tx, org_id, target_id).await?;
    let mut revoked = Vec::new();
    for link in links {
        core_db::share_links::revoke(&mut ctx.tx, org_id, link.id).await?;
        revoked.push(link.id.to_string());
        audit(
            ctx,
            org_id,
            actor_id,
            "share_link.revoked",
            "share_link",
            &link.id.to_string(),
            json!({
                "created_by": target_id,
                "subject_kind": link.subject_kind.as_str(),
                "subject_id": link.subject_id,
                "via_workflow": true,
            }),
        )
        .await?;
    }
    Ok(json!({
        "userId": target_id,
        "revokedShareIds": revoked,
        "count": revoked.len(),
    }))
}

async fn backup_verification_open(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let run_id = context_id(context, "run_id").ok_or_else(|| {
        ApiError::Validation("backupVerification.open: the run context carries no run_id".into())
    })?;
    let run = core_db::workflow_runs::get_run(&mut ctx.tx, org_id, run_id).await?;
    let workflow_id = run.rule_id.ok_or_else(|| {
        ApiError::Validation("backupVerification.open: the run has no workflow id".into())
    })?;
    let client_id = run
        .subject_id
        .filter(|_| run.subject_kind.as_deref() == Some("client"))
        .ok_or_else(|| {
            ApiError::Validation("backupVerification.open: the run subject is not a client".into())
        })?;
    crate::routes::clients::require_client_visible(&mut ctx.tx, org_id, client_id, principal)
        .await?;
    let slot = run.schedule_slot;
    let fallback_key = slot.unwrap_or_else(Utc::now).format("%Y-%m-%d").to_string();
    let period_key = param_str(params, "periodKey")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            context_input(context, "period_key")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or(fallback_key);
    let due_at = parse_instant(param_str(params, "dueAt"))
        .or_else(|| {
            context_input(context, "due_at")
                .and_then(Value::as_str)
                .and_then(|raw| parse_instant(Some(raw)))
        })
        .unwrap_or_else(|| {
            slot.map(|s| s + chrono::Duration::hours(24))
                .unwrap_or_else(|| Utc::now() + chrono::Duration::hours(24))
        });
    let restore_every_n = params
        .get("restoreEveryN")
        .and_then(Value::as_i64)
        .or_else(|| context_input(context, "restore_check_every_n").and_then(Value::as_i64))
        .unwrap_or(4)
        .clamp(1, 365);
    let (period, created) = core_db::backup_verification::open_period(
        &mut ctx.tx,
        org_id,
        workflow_id,
        Some(run_id),
        client_id,
        &period_key,
        slot,
        due_at,
        restore_every_n,
    )
    .await?;
    if created {
        ctx.emit(
            "workflow.verification_opened",
            "workflow_verification_result",
            Some(&period.id.to_string()),
            &json!({
                "period_id": period.id,
                "client_id": client_id,
                "workflow_id": workflow_id,
                "run_id": run_id,
                "period_key": period_key,
                "restore_due": period.restore_due,
                "due_at": period.due_at,
            }),
        )
        .await?;
        audit(
            ctx,
            org_id,
            actor_id,
            "workflow.verification_opened",
            "workflow_verification_result",
            &period.id.to_string(),
            json!({ "client_id": client_id, "period_key": period_key, "restore_due": period.restore_due }),
        )
        .await?;
    }
    let previous_restore_at = core_db::backup_verification::latest_restore_at(
        &mut ctx.tx,
        org_id,
        workflow_id,
        client_id,
    )
    .await?;
    Ok(json!({
        "periodId": period.id,
        "clientId": client_id,
        "periodKey": period.period_key,
        "dueAt": period.due_at,
        "restoreDue": period.restore_due,
        "previousRestoreAt": previous_restore_at,
    }))
}

async fn backup_verification_record(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let kind = param_str(params, "kind").ok_or_else(|| {
        ApiError::Validation("backupVerification.record: kind is required".into())
    })?;
    let result = param_str(params, "result").ok_or_else(|| {
        ApiError::Validation("backupVerification.record: result is required".into())
    })?;
    let run_id = context_id(context, "run_id");
    let run = match run_id {
        Some(id) => Some(core_db::workflow_runs::get_run(&mut ctx.tx, org_id, id).await?),
        None => None,
    };
    let period = if let Some(period_id) = param_uuid(params, "periodId") {
        core_db::backup_verification::get_period(&mut ctx.tx, org_id, period_id)
            .await
            .map_err(|_| ApiError::NotFound)?
    } else {
        let client_id = run
            .as_ref()
            .and_then(|r| r.subject_id)
            .or_else(|| context_subject_id(context, "client"))
            .ok_or_else(|| {
                ApiError::Validation(
                    "backupVerification.record: periodId or client subject is required".into(),
                )
            })?;
        let workflow_id = run.as_ref().and_then(|r| r.rule_id).ok_or_else(|| {
            ApiError::Validation("backupVerification.record: run has no workflow id".into())
        })?;
        let slot = run.as_ref().and_then(|r| r.schedule_slot);
        let period_key = context_input(context, "period_key")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| slot.unwrap_or_else(Utc::now).format("%Y-%m-%d").to_string());
        core_db::backup_verification::find_period(
            &mut ctx.tx,
            org_id,
            workflow_id,
            client_id,
            &period_key,
        )
        .await?
        .ok_or_else(|| {
            ApiError::Validation(
                "backupVerification.record: open the verification period before recording a result"
                    .into(),
            )
        })?
    };
    crate::routes::clients::require_client_visible(
        &mut ctx.tx,
        org_id,
        period.client_id,
        principal,
    )
    .await?;
    let completed_by = param_uuid(params, "completedBy").unwrap_or(actor_id);
    let completed_at = parse_instant(param_str(params, "completedAt")).unwrap_or_else(Utc::now);
    let assignee = context_input(context, "escalation_assignee_id")
        .or_else(|| context_input(context, "escalation_assignee"))
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok());
    let fallback = match (kind, result) {
        ("verification", "fail") => "Backup verification failed",
        ("restore", "fail") => "Restore check failed",
        _ => "Backup verification result recorded",
    };
    let outcome = core_db::backup_verification::record_result(
        &mut ctx.tx,
        org_id,
        period.id,
        kind,
        result,
        param_str(params, "notes"),
        param_str(params, "evidence"),
        Some(completed_by),
        completed_at,
        run_id,
        fallback,
        assignee,
    )
    .await?;
    let ticket_id = outcome.opened_followup.as_ref().and_then(|f| f.ticket_id);
    let followup_id = outcome.opened_followup.as_ref().map(|f| f.id);
    ctx.emit(
        "workflow.verification_recorded",
        "workflow_verification_result",
        Some(&outcome.period.id.to_string()),
        &json!({
            "period_id": outcome.period.id,
            "client_id": outcome.period.client_id,
            "period_key": outcome.period.period_key,
            "kind": kind,
            "result": result,
            "recorded_by": completed_by,
            "followup_id": followup_id,
            "ticket_id": ticket_id,
            "resolved_followups": outcome.resolved_followups,
        }),
    )
    .await?;
    if outcome.resolved_followups > 0 {
        ctx.emit(
            "workflow.verification_followup_resolved",
            "workflow_verification_result",
            Some(&outcome.period.id.to_string()),
            &json!({
                "client_id": outcome.period.client_id,
                "period_key": outcome.period.period_key,
                "kind": kind,
                "resolved": outcome.resolved_followups,
                "run_id": run_id,
            }),
        )
        .await?;
    }
    audit(
        ctx,
        org_id,
        completed_by,
        "workflow.verification_recorded",
        "workflow_verification_result",
        &outcome.period.id.to_string(),
        json!({
            "kind": kind,
            "result": result,
            "client_id": outcome.period.client_id,
            "period_key": outcome.period.period_key,
            "followup_created": followup_id.is_some(),
            "resolved_followups": outcome.resolved_followups,
        }),
    )
    .await?;
    Ok(json!({
        "periodId": outcome.period.id,
        "periodKey": outcome.period.period_key,
        "kind": kind,
        "result": result,
        "followUpId": followup_id,
        "ticketId": ticket_id,
        "resolvedFollowUps": outcome.resolved_followups,
    }))
}

fn split_tokens(raw: &str) -> Vec<String> {
    raw.split(|c: char| c == ',' || c == ';' || c == '\n' || c == '\r')
        .flat_map(|part| part.split_whitespace())
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_recipients(raw: &str) -> ApiResult<Vec<String>> {
    let mut out = Vec::new();
    for token in split_tokens(raw) {
        let lower = token.to_ascii_lowercase();
        if matches!(lower.as_str(), "none" | "no" | "no-email" | "no_email") {
            continue;
        }
        if token.len() > 320 || !token.contains('@') || token.contains(char::is_whitespace) {
            return Err(ApiError::Validation(format!(
                "incident.recordUpdate: {token:?} is not a valid recipient email address"
            )));
        }
        if !out
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&token))
        {
            out.push(token);
        }
    }
    Ok(out)
}

fn incident_message_id(org_id: Uuid, context: &Value, recipient: &str) -> String {
    let call_scope = context
        .get("call_scope")
        .and_then(Value::as_str)
        .unwrap_or("");
    let node_key = context
        .get("node_key")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !call_scope.is_empty() && !node_key.is_empty() {
        let digest = Sha256::digest(
            format!(
                "{org_id}:{call_scope}:{node_key}:{}",
                recipient.to_ascii_lowercase()
            )
            .as_bytes(),
        );
        format!(
            "wf-{}@{}",
            hex::encode(&digest[..16]),
            core_db::emails::OUTBOUND_ID_SUFFIX
        )
    } else {
        core_db::emails::new_outbound_message_id()
    }
}

fn incident_invocation_key(context: &Value) -> Option<String> {
    let call_scope = context.get("call_scope").and_then(Value::as_str)?;
    let node_key = context.get("node_key").and_then(Value::as_str)?;
    if call_scope.is_empty() || node_key.is_empty() {
        return None;
    }
    Some(format!("{call_scope}:{node_key}"))
}

async fn incident_audience(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
    let member_input = param_str(params, "memberTicketIds")
        .or_else(|| context_input(context, "member_ticket_ids").and_then(Value::as_str))
        .unwrap_or("");
    let mut requested: Vec<Uuid> = Vec::new();
    for token in split_tokens(member_input) {
        if matches!(token.to_ascii_lowercase().as_str(), "none" | "no") {
            continue;
        }
        let id = Uuid::parse_str(&token).map_err(|_| {
            ApiError::Validation(format!(
                "incident.audience: member_ticket_ids entry {token:?} is not a ticket UUID"
            ))
        })?;
        if id != ticket.id && !requested.contains(&id) {
            requested.push(id);
        }
    }

    let mut existing =
        core_db::ticket_links::list_links_to(&mut *ctx.tx, org_id, ticket.id).await?;
    let mut existing_members: Vec<Uuid> = existing
        .iter()
        .filter(|link| link.link_type == TicketLinkType::MajorIncident)
        .map(|link| link.from_ticket_id)
        .collect();
    let mut linked_new = 0usize;
    for member_id in &requested {
        let member = core_db::tickets::get_ticket(&mut *ctx.tx, org_id, *member_id)
            .await
            .map_err(|_| {
                ApiError::Validation(format!(
                    "incident.audience: member ticket {member_id} is not in this organisation"
                ))
            })?;
        crate::routes::tickets::require_ticket_visible(&mut ctx.tx, org_id, &member, principal)
            .await
            .map_err(|_| {
                ApiError::Validation(format!(
                    "incident.audience: member ticket {member_id} is outside your client scope"
                ))
            })?;
        crate::routes::board_access::authorize_board_op(
            &mut ctx.tx,
            principal,
            member.board_id,
            BoardOp::WorkTicket,
        )
        .await?;
        if existing_members.contains(member_id) {
            continue;
        }
        let link = TicketLink {
            id: Uuid::now_v7(),
            org_id,
            from_ticket_id: *member_id,
            to_ticket_id: ticket.id,
            link_type: TicketLinkType::MajorIncident,
            created_by: Some(actor_id),
            created_at: Utc::now(),
        };
        core_db::ticket_links::insert_link(&mut *ctx.tx, &link).await?;
        let payload = json!({
            "from_ticket_id": link.from_ticket_id,
            "to_ticket_id": link.to_ticket_id,
            "link_type": link.link_type.as_str(),
            "linked": true,
            "changed_by": actor_id,
            "ticket_id": ticket.id,
            "member_ticket_id": member_id,
        });
        ctx.emit(
            types::TICKET_LINKED,
            "ticket",
            Some(ticket.id.to_string().as_str()),
            &payload,
        )
        .await?;
        audit(
            ctx,
            org_id,
            actor_id,
            "ticket.link_created",
            "ticket",
            &ticket.id.to_string(),
            json!({
                "from_ticket_id": member_id,
                "to_ticket_id": ticket.id,
                "link_type": "major_incident",
                "via_workflow": true,
            }),
        )
        .await?;
        existing_members.push(*member_id);
        linked_new += 1;
    }
    if linked_new > 0 {
        existing = core_db::ticket_links::list_links_to(&mut *ctx.tx, org_id, ticket.id).await?;
        existing_members = existing
            .iter()
            .filter(|link| link.link_type == TicketLinkType::MajorIncident)
            .map(|link| link.from_ticket_id)
            .collect();
    }

    let mut members: Vec<Value> = Vec::new();
    let mut visible_members: Vec<Uuid> = Vec::new();
    let mut clients: std::collections::BTreeMap<Uuid, Value> = std::collections::BTreeMap::new();
    let mut contacts: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    for member_id in &existing_members {
        let Ok(member) = core_db::tickets::get_ticket(&mut *ctx.tx, org_id, *member_id).await
        else {
            continue;
        };
        if !client_visible(ctx, org_id, principal, member.client_id).await {
            continue;
        }
        visible_members.push(member.id);
        let mut member_out = json!({
            "ticketId": member.id,
            "number": member.number.0,
            "title": member.title,
            "clientId": member.client_id,
        });
        if let Some(client_id) = member.client_id {
            let client = core_db::clients::get_client(&mut *ctx.tx, org_id, client_id).await?;
            member_out["clientName"] = json!(client.name);
            if !clients.contains_key(&client_id) {
                let mut client_contacts = Vec::new();
                for contact in
                    core_db::clients::list_contacts(&mut *ctx.tx, org_id, client_id).await?
                {
                    client_contacts.push(json!({
                        "contactId": contact.id,
                        "name": contact.name,
                        "email": contact.email,
                        "isPrimary": contact.is_primary,
                    }));
                    if let Some(email) = contact.email.as_deref().map(str::trim) {
                        if !email.is_empty() {
                            let key = email.to_ascii_lowercase();
                            contacts.entry(key).or_insert_with(|| {
                                json!({
                                    "contactId": contact.id,
                                    "clientId": client_id,
                                    "clientName": client.name,
                                    "name": contact.name,
                                    "email": email,
                                })
                            });
                        }
                    }
                }
                if let Some(contact_id) = member.contact_id {
                    if let Ok(contact) =
                        core_db::clients::get_contact(&mut *ctx.tx, org_id, contact_id).await
                    {
                        if let Some(email) = contact.email.as_deref().map(str::trim) {
                            if !email.is_empty() {
                                contacts
                                    .entry(email.to_ascii_lowercase())
                                    .or_insert_with(|| {
                                        json!({
                                            "contactId": contact.id,
                                            "clientId": client_id,
                                            "clientName": client.name,
                                            "name": contact.name,
                                            "email": email,
                                        })
                                    });
                            }
                        }
                    }
                }
                clients.insert(
                    client_id,
                    json!({
                        "clientId": client_id,
                        "clientName": client.name,
                        "contacts": client_contacts,
                    }),
                );
            }
        }
        members.push(member_out);
    }

    let text_input = |key: &str| -> Option<String> {
        context_input(context, key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    let affected_clients: Vec<String> = match text_input("affected_clients") {
        Some(raw) if !matches!(raw.to_ascii_lowercase().as_str(), "none" | "no") => {
            split_tokens(&raw)
        }
        _ => {
            let mut names: Vec<String> = clients
                .values()
                .filter_map(|c| {
                    c.get("clientName")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect();
            names.sort();
            names
        }
    };
    let override_contacts = text_input("client_contacts")
        .filter(|raw| !matches!(raw.to_ascii_lowercase().as_str(), "none" | "no"));
    let final_contacts: Vec<Value> = if let Some(raw) = override_contacts {
        let mut list = Vec::new();
        for email in parse_recipients(&raw)? {
            let contact =
                core_db::clients::find_contact_by_email(&mut *ctx.tx, org_id, &email).await?;
            if let Some(contact) = contact {
                crate::routes::clients::require_client_visible(
                    &mut *ctx.tx,
                    org_id,
                    contact.client_id,
                    principal,
                )
                .await
                .map_err(|_| {
                    ApiError::Validation(format!(
                        "incident.audience: contact {email} is outside your client scope"
                    ))
                })?;
                let client =
                    core_db::clients::get_client(&mut *ctx.tx, org_id, contact.client_id).await?;
                list.push(json!({
                    "contactId": contact.id,
                    "clientId": contact.client_id,
                    "clientName": client.name,
                    "name": contact.name,
                    "email": email,
                }));
            } else {
                list.push(json!({
                    "contactId": Value::Null,
                    "clientId": Value::Null,
                    "clientName": Value::Null,
                    "name": email,
                    "email": email,
                }));
            }
        }
        list
    } else {
        contacts.values().cloned().collect()
    };
    let contact_emails: Vec<String> = final_contacts
        .iter()
        .filter_map(|c| c.get("email").and_then(Value::as_str).map(str::to_string))
        .collect();

    let incident_summary = text_input("incident_summary")
        .unwrap_or_else(|| "No incident summary was supplied at start.".into());
    let impact_summary = text_input("impact_summary")
        .unwrap_or_else(|| "No impact summary was supplied at start.".into());
    let affected_services = text_input("affected_services").unwrap_or_default();
    let internal_responders = text_input("internal_responders").unwrap_or_default();
    let update_cadence = text_input("update_cadence").unwrap_or_else(|| "Not set at start.".into());
    let next_update_at = text_input("next_update_at").unwrap_or_default();
    let incident_lead = text_input("incident_lead").unwrap_or_default();
    let mut summary = String::new();
    summary.push_str(&format!(
        "Incident #{}: {}\n",
        ticket.number.0, ticket.title
    ));
    summary.push_str(&format!("Summary: {incident_summary}\n"));
    summary.push_str(&format!("Impact: {impact_summary}\n"));
    if members.is_empty() {
        summary.push_str(
            "Member tickets: none linked yet. Add members through the ticket Links panel or member_ticket_ids and rerun this step if the incident has linked work.\n",
        );
    } else {
        let list: Vec<String> = members
            .iter()
            .map(|m| {
                let client = m
                    .get("clientName")
                    .and_then(Value::as_str)
                    .unwrap_or("no client");
                format!(
                    "{} {} ({client})",
                    m["number"].as_str().unwrap_or(""),
                    m["title"].as_str().unwrap_or("")
                )
            })
            .collect();
        summary.push_str(&format!(
            "Member tickets ({}): {}\n",
            members.len(),
            list.join("; ")
        ));
    }
    if affected_clients.is_empty() {
        summary.push_str("Affected clients: none derived from linked members.\n");
    } else {
        summary.push_str(&format!(
            "Affected clients: {}\n",
            affected_clients.join(", ")
        ));
    }
    if contact_emails.is_empty() {
        summary.push_str("Client contacts: none derived from linked members.\n");
    } else {
        let list: Vec<String> = final_contacts
            .iter()
            .map(|c| {
                format!(
                    "{} <{}>",
                    c["name"].as_str().unwrap_or(""),
                    c["email"].as_str().unwrap_or("")
                )
            })
            .collect();
        summary.push_str(&format!("Client contacts: {}\n", list.join("; ")));
    }
    if !affected_services.is_empty() {
        summary.push_str(&format!("Affected services: {affected_services}\n"));
    }
    if !internal_responders.is_empty() {
        summary.push_str(&format!("Internal responders: {internal_responders}\n"));
    }
    summary.push_str(&format!("Update cadence: {update_cadence}\n"));
    if !next_update_at.is_empty() {
        summary.push_str(&format!("Next update due: {next_update_at}\n"));
    }
    if !incident_lead.is_empty() {
        summary.push_str(&format!(
            "Incident lead from start inputs: {incident_lead}\n"
        ));
    }
    summary.push_str(
        "Restricted member tickets or clients outside your scope are omitted. Confirm or edit the audience before any notice is sent.",
    );

    audit(
        ctx,
        org_id,
        actor_id,
        "incident.audience_derived",
        "ticket",
        &ticket.id.to_string(),
        json!({
            "member_count": members.len(),
            "client_count": clients.len(),
            "contact_count": contact_emails.len(),
            "linked_new_members": linked_new,
            "via_workflow": true,
        }),
    )
    .await?;

    Ok(json!({
        "ticketId": ticket.id,
        "memberTicketIds": visible_members,
        "memberCount": members.len(),
        "members": members,
        "clients": clients.values().cloned().collect::<Vec<_>>(),
        "contacts": final_contacts,
        "contactEmails": contact_emails,
        "affectedClients": affected_clients,
        "affectedServices": affected_services,
        "summary": summary,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn incident_record_update(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let ticket = workflow_ticket(ctx, org_id, principal, params, context).await?;
    let audience_raw = param_str(params, "audience").ok_or_else(|| {
        ApiError::Validation("incident.recordUpdate: audience is required".into())
    })?;
    let kind = match audience_raw {
        "internal" => NoteKind::Internal,
        "in_house_update" => NoteKind::InHouseUpdate,
        "client_visible" => NoteKind::ClientVisible,
        other => {
            return Err(ApiError::Validation(format!(
                "incident.recordUpdate: unknown audience {other:?}"
            )))
        }
    };
    let phase = param_str(params, "phase")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("status");
    if !matches!(
        phase,
        "initial" | "status" | "handoff" | "resolution" | "review"
    ) {
        return Err(ApiError::Validation(format!(
            "incident.recordUpdate: unknown phase {phase:?}"
        )));
    }
    let body = param_str(params, "body")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::Validation("incident.recordUpdate: body is required".into()))?;
    if body.chars().count() > 20_000 {
        return Err(ApiError::Validation(
            "incident.recordUpdate: body is at most 20000 characters".into(),
        ));
    }
    let author_id = param_uuid(params, "authorId").unwrap_or(actor_id);
    require_user_active(ctx, org_id, author_id, "incident.recordUpdate author").await?;
    let recipients = parse_recipients(param_str(params, "emailTo").unwrap_or(""))?;
    if !recipients.is_empty() && kind != NoteKind::ClientVisible {
        return Err(ApiError::Validation(
            "incident.recordUpdate: only client_visible updates may notify contacts; internal and in-house updates stay on the staff/portal note path"
                .into(),
        ));
    }
    for recipient in &recipients {
        if let Some(contact) =
            core_db::clients::find_contact_by_email(&mut *ctx.tx, org_id, recipient).await?
        {
            crate::routes::clients::require_client_visible(
                &mut *ctx.tx,
                org_id,
                contact.client_id,
                principal,
            )
            .await
            .map_err(|_| {
                ApiError::Validation(format!(
                    "incident.recordUpdate: recipient {recipient} is outside your client scope"
                ))
            })?;
        }
    }
    let invocation_key = incident_invocation_key(context);
    if let Some(key) = invocation_key.as_deref() {
        let existing =
            core_db::tickets::list_comments(&mut *ctx.tx, org_id, ticket.id, None).await?;
        if let Some(comment) = existing.into_iter().find(|comment| {
            comment.workflow_meta.as_ref().is_some_and(|meta| {
                meta.get("kind").and_then(Value::as_str) == Some("incident_comms")
                    && meta.get("invocation_key").and_then(Value::as_str) == Some(key)
            })
        }) {
            let meta = comment.workflow_meta.clone().unwrap_or_else(|| json!({}));
            return Ok(json!({
                "ticketId": ticket.id,
                "commentId": comment.id,
                "audience": meta.get("audience").cloned().unwrap_or(json!(kind.as_str())),
                "kind": comment.kind.as_str(),
                "phase": meta.get("phase").cloned().unwrap_or(json!(phase)),
                "deliveryState": meta.get("delivery_state").cloned().unwrap_or(json!("not_requested")),
                "recipients": meta.get("recipients").cloned().unwrap_or(json!([])),
                "messageIds": meta.get("message_ids").cloned().unwrap_or(json!([])),
                "duplicate": true,
            }));
        }
    }

    let mut delivery_state = "not_requested".to_string();
    let mut message_ids: Vec<Uuid> = Vec::new();
    if !recipients.is_empty() {
        let caps =
            crate::routes::workflow_templates::org_capability_map(&mut ctx.tx, org_id).await?;
        if caps.get("email_transport").and_then(Value::as_bool) != Some(true) {
            delivery_state = "not_configured".to_string();
        } else {
            let render_ctx = core_db::templates::ticket_render_context(
                &mut *ctx.tx,
                org_id,
                ticket.id,
                author_id,
            )
            .await?
            .to_map();
            let subject_template = param_str(params, "emailSubject")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Incident update");
            let rendered_subject = tmpl::render(TemplateKind::Email, subject_template, &render_ctx)
                .map_err(|e| {
                    ApiError::Validation(format!("incident.recordUpdate email subject: {e}"))
                })?;
            let email_body = param_str(params, "emailBody")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(body);
            for recipient in &recipients {
                let rfc_message_id = incident_message_id(org_id, context, recipient);
                let (message_id, created) = crate::email::enqueue_rendered_outbound_with_id(
                    &mut ctx.tx,
                    &state.mail,
                    org_id,
                    recipient,
                    &rendered_subject,
                    email_body,
                    Some(ticket.id),
                    crate::email::RenderedSources::unrecorded(),
                    rfc_message_id,
                )
                .await?;
                let _ = created;
                message_ids.push(message_id);
            }
            delivery_state = "queued".to_string();
        }
    }
    let meta = json!({
        "kind": "incident_comms",
        "auto": true,
        "workflow": "major-incident-comms",
        "phase": phase,
        "audience": kind.as_str(),
        "invocation_key": invocation_key,
        "delivery_state": delivery_state,
        "recipients": recipients,
        "message_ids": message_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
    });
    let comment = core_db::tickets::insert_comment(
        &mut *ctx.tx,
        core_db::tickets::NewTicketComment {
            id: Uuid::now_v7(),
            org_id,
            ticket_id: ticket.id,
            author_id: Some(author_id),
            kind,
            body,
            workflow_meta: Some(&meta),
        },
    )
    .await?;
    let mut payload = serde_json::to_value(TicketCommentAdded {
        comment: comment.clone(),
        mentioned_user_ids: vec![],
    })
    .unwrap_or_default();
    payload["via_automation"] = json!(true);
    ctx.emit(
        types::TICKET_COMMENT_ADDED,
        "ticket_comment",
        Some(comment.id.to_string().as_str()),
        &payload,
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "incident.comms_update_recorded",
        "ticket_comment",
        &comment.id.to_string(),
        json!({
            "ticket_id": ticket.id,
            "audience": kind.as_str(),
            "phase": phase,
            "author_id": author_id,
            "delivery_state": delivery_state,
            "recipient_count": recipients.len(),
            "message_ids": message_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
            "via_workflow": true,
        }),
    )
    .await?;
    if !recipients.is_empty() {
        let action = if delivery_state == "queued" {
            "workflow.incident_email_queued"
        } else {
            "workflow.incident_email_not_configured"
        };
        audit(
            ctx,
            org_id,
            actor_id,
            action,
            "ticket",
            &ticket.id.to_string(),
            json!({
                "ticket_id": ticket.id,
                "phase": phase,
                "recipient_count": recipients.len(),
                "delivery_state": delivery_state,
                "message_ids": message_ids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
                "via_workflow": true,
            }),
        )
        .await?;
    }
    Ok(json!({
        "ticketId": ticket.id,
        "commentId": comment.id,
        "audience": kind.as_str(),
        "kind": comment.kind.as_str(),
        "phase": phase,
        "deliveryState": delivery_state,
        "recipients": recipients,
        "messageIds": message_ids,
        "duplicate": false,
    }))
}

// ---------------------------------------------------------------------------
// Patch-window preparation actions (issue #416)
// ---------------------------------------------------------------------------

const DEFAULT_PATCH_NOTICE_SUBJECT: &str =
    "Upcoming patch window for {{client.name}}: {{patch.window_start}}";
const DEFAULT_PATCH_NOTICE_BODY: &str = "Hello {{contact.name}},\n\nWe have scheduled a patch window for {{client.name}} from {{patch.window_start}} to {{patch.window_end}} ({{patch.timezone}}).\n\nScope: {{patch.scope}}\n{{patch.note}}\n\nReply to this message if this time does not work for you.\n\n{{org.name}}";

fn context_string(context: &Value, key: &str) -> Option<String> {
    context_input(context, key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn context_i64(context: &Value, key: &str) -> Option<i64> {
    context_input(context, key).and_then(Value::as_i64)
}

fn context_bool(context: &Value, key: &str) -> Option<bool> {
    context_input(context, key).and_then(Value::as_bool)
}

fn bounded_patch_text(value: Option<String>, label: &str, max: usize) -> ApiResult<Option<String>> {
    match value {
        Some(text) if text.chars().count() > max => Err(ApiError::Validation(format!(
            "{label} may be at most {max} characters"
        ))),
        other => Ok(other),
    }
}

async fn patch_window_for(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<core_db::patch_window::PatchWindowRow> {
    let window = if let Some(id) = param_uuid(params, "windowId") {
        core_db::patch_window::get_window_for_update(&mut ctx.tx, org_id, id)
            .await
            .map_err(|_| ApiError::NotFound)?
    } else {
        let run_id = context_id(context, "run_id").ok_or_else(|| {
            ApiError::Validation("patch window action needs windowId or a run context".into())
        })?;
        core_db::patch_window::find_window_for_run_for_update(&mut ctx.tx, org_id, run_id)
            .await?
            .ok_or_else(|| {
                ApiError::Validation("patch window action: open the window before this step".into())
            })?
    };
    crate::routes::clients::require_client_visible(
        &mut ctx.tx,
        org_id,
        window.client_id,
        principal,
    )
    .await?;
    Ok(window)
}

fn summarize_patch_risks(conflicts: &[Value], risks: &[Value], note: Option<&str>) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(note) = note.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("Maintenance or blackout note: {note}"));
    }
    if conflicts.is_empty() && risks.is_empty() {
        lines.push("No conflicting appointments, calendar exclusions, maintenance periods or open high-priority tickets were found for this window.".into());
    }
    if !conflicts.is_empty() {
        lines.push(format!("Conflicts ({}):", conflicts.len()));
        for item in conflicts {
            let kind = item
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("conflict");
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Record");
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            let starts = item.get("starts_at").and_then(Value::as_str).unwrap_or("");
            let ends = item.get("ends_at").and_then(Value::as_str).unwrap_or("");
            lines.push(format!("- {kind}: {title} ({id}) {starts} to {ends}"));
        }
    }
    if !risks.is_empty() {
        lines.push(format!("Open risks ({}):", risks.len()));
        for item in risks {
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            let number = item.get("number").and_then(Value::as_str).unwrap_or("");
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Ticket");
            let priority = item.get("priority").and_then(Value::as_str).unwrap_or("");
            let status = item.get("status").and_then(Value::as_str).unwrap_or("");
            let due = item
                .get("due_at")
                .and_then(Value::as_str)
                .unwrap_or("no due date");
            lines.push(format!(
                "- ticket {number}: {title} ({id}) priority {priority}, status {status}, due {due}"
            ));
        }
    }
    let mut text = lines.join("\n");
    if text.chars().count() > 6000 {
        text = text.chars().take(6000).collect();
    }
    text
}

async fn patch_work_project(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    client_id: Uuid,
    client_name: &str,
) -> ApiResult<core_domain::entities::Project> {
    let name = format!("Patch windows — {client_name}");
    if let Some(existing) =
        core_db::projects::find_project_by_name(&mut *ctx.tx, org_id, &name).await?
    {
        if existing.client_id != Some(client_id) {
            return Err(ApiError::Conflict(
                "patch window work project name belongs to another client".into(),
            ));
        }
        return Ok(existing);
    }
    let project = core_db::projects::insert_project(
        &mut *ctx.tx,
        core_db::projects::NewProject {
            id: Uuid::now_v7(),
            org_id,
            client_id: Some(client_id),
            name: &name,
            description: Some(
                "Pre-window and follow-up work created by the patch-window preparation workflow.",
            ),
            billing_method: BillingMethod::NonBillable,
            budget_minor: None,
            currency: None,
            start_date: Some(Utc::now().date_naive()),
            due_date: None,
            billing_contract_id: None,
        },
    )
    .await?;
    ctx.emit(
        types::PROJECT_CREATED,
        "project",
        Some(&project.id.to_string()),
        &serde_json::to_value(ProjectCreated {
            project: project.clone(),
        })
        .unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "project.created",
        "project",
        &project.id.to_string(),
        json!({ "client_id": client_id, "via_workflow": true, "patch_window": true }),
    )
    .await?;
    Ok(project)
}

#[allow(clippy::too_many_arguments)]
async fn create_patch_work_task(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    project_id: Uuid,
    title: &str,
    description: &str,
    due_at: DateTime<Utc>,
    assignee_id: Option<Uuid>,
    responsible_team: Option<&str>,
) -> ApiResult<core_domain::entities::ProjectTask> {
    let task = core_db::projects::insert_task(
        &mut *ctx.tx,
        core_db::projects::NewTask {
            id: Uuid::now_v7(),
            org_id,
            project_id,
            phase_id: None,
            title,
            description: Some(description),
            assignee_id,
            sort_order: 0,
            is_milestone: false,
            milestone_amount_minor: None,
            milestone_currency: None,
            due_at: Some(due_at),
            start_at: None,
            duration_minutes: None,
            effort_estimate_minutes: None,
            effort_remaining_minutes: None,
            work_type: None,
            priority: Some(core_domain::status::Priority::P2),
            role_key: responsible_team,
            required_skills: &[],
            is_critical: false,
            external_owner: None,
            calendar_pin: None,
        },
    )
    .await?;
    ctx.emit(
        types::PROJECT_TASK_CREATED,
        "project_task",
        Some(&task.id.to_string()),
        &serde_json::to_value(ProjectTaskCreated { task: task.clone() }).unwrap_or_default(),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "project.task_created",
        "project_task",
        &task.id.to_string(),
        json!({
            "project_id": project_id,
            "assignee_id": assignee_id,
            "via_workflow": true,
            "patch_window": true,
        }),
    )
    .await?;
    Ok(task)
}

async fn active_patch_assignee(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    window: &core_db::patch_window::PatchWindowRow,
) -> Option<Uuid> {
    let id = window.responsible_user_id?;
    core_db::users::get_user(&mut *ctx.tx, org_id, id)
        .await
        .ok()
        .filter(|user| user.is_active)
        .map(|user| user.id)
}

async fn patch_window_open(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    _params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let run_id = context_id(context, "run_id").ok_or_else(|| {
        ApiError::Validation("patchWindow.open: the run context carries no run_id".into())
    })?;
    let run = core_db::workflow_runs::get_run(&mut ctx.tx, org_id, run_id).await?;
    let client_id = run
        .subject_id
        .filter(|_| run.subject_kind.as_deref() == Some("client"))
        .ok_or_else(|| {
            ApiError::Validation("patchWindow.open: the run subject is not a client".into())
        })?;
    crate::routes::clients::require_client_visible(&mut ctx.tx, org_id, client_id, principal)
        .await?;
    let client = core_db::clients::get_client(&mut *ctx.tx, org_id, client_id).await?;
    let mut timezone = context_string(context, "timezone");
    if timezone.is_none() {
        if let Some(schedule_id) = run.schedule_id {
            if let Ok(schedule) =
                core_db::workflow_schedules::get(&mut ctx.tx, org_id, schedule_id).await
            {
                timezone = Some(schedule.timezone);
            }
        }
    }
    let timezone = match timezone {
        Some(tz) => tz,
        None => core_db::settings::get_org_value(
            &mut *ctx.tx,
            org_id,
            core_domain::settings::GENERAL_DEFAULT_TIMEZONE,
        )
        .await?
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "UTC".to_string()),
    };
    let lead_time_hours = context_i64(context, "lead_time_hours").unwrap_or(72);
    let duration_hours = context_i64(context, "duration_hours").unwrap_or(2);
    let window_key = context_string(context, "window_key");
    let resolved = core_domain::patch_window::resolve_window(
        run.schedule_slot,
        context_string(context, "window_start").as_deref(),
        context_string(context, "window_end").as_deref(),
        lead_time_hours,
        duration_hours,
        &timezone,
        window_key.as_deref(),
        Utc::now(),
    )
    .map_err(ApiError::Validation)?;

    let mut site_ids = Vec::new();
    if let Some(raw) = context_string(context, "site_ids") {
        for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let id = Uuid::parse_str(part).map_err(|_| {
                ApiError::Validation(format!("site_ids entry {part:?} is not a UUID"))
            })?;
            let site = core_db::clients::get_site(&mut *ctx.tx, org_id, id)
                .await
                .map_err(|_| ApiError::Validation(format!("site {id} does not exist")))?;
            if site.client_id != client_id {
                return Err(ApiError::Validation(format!(
                    "site {id} does not belong to this client"
                )));
            }
            site_ids.push(json!(id));
        }
    }
    let responsible_user_id = match context_string(context, "responsible_user_id") {
        Some(raw) => {
            let id = Uuid::parse_str(&raw).map_err(|_| {
                ApiError::Validation("responsible_user_id must be a user UUID".into())
            })?;
            require_user_active(ctx, org_id, id, "patchWindow.open").await?;
            Some(id)
        }
        None => None,
    };
    let responsible_team = bounded_patch_text(
        context_string(context, "responsible_team"),
        "responsible_team",
        200,
    )?;
    let maintenance_note = bounded_patch_text(
        context_string(context, "maintenance_note"),
        "maintenance_note",
        4000,
    )?;
    let scope = bounded_patch_text(context_string(context, "scope"), "scope", 2000)?;
    let conflicts = core_db::patch_window::conflicts_for_window(
        &mut ctx.tx,
        org_id,
        client_id,
        responsible_user_id,
        resolved.window_start,
        resolved.window_end,
    )
    .await?;
    let risks = core_db::patch_window::open_risks_for_window(
        &mut ctx.tx,
        org_id,
        client_id,
        resolved.window_end,
    )
    .await?;
    let has_conflicts = !conflicts.is_empty();
    let new_window = core_db::patch_window::NewPatchWindow {
        id: Uuid::now_v7(),
        org_id,
        workflow_id: run.rule_id,
        run_id: Some(run_id),
        client_id,
        window_key: resolved.window_key.clone(),
        slot: resolved.slot,
        window_start: resolved.window_start,
        window_end: resolved.window_end,
        timezone: resolved.timezone.clone(),
        lead_time_hours: resolved.lead_time_hours as i32,
        scope: scope.clone(),
        site_ids: json!(site_ids),
        responsible_user_id,
        responsible_team: responsible_team.clone(),
        maintenance_note: maintenance_note.clone(),
        conflicts: json!(conflicts),
        risks: json!(risks),
        has_conflicts,
        created_by: Some(actor_id),
    };
    let (window, created) = core_db::patch_window::open_window(&mut ctx.tx, &new_window).await?;
    let conflicts_value = window.conflicts.clone();
    let risks_value = window.risks.clone();
    let conflicts_list = conflicts_value.as_array().cloned().unwrap_or_default();
    let risks_list = risks_value.as_array().cloned().unwrap_or_default();
    let risk_summary = summarize_patch_risks(
        &conflicts_list,
        &risks_list,
        window.maintenance_note.as_deref(),
    );
    if created {
        ctx.emit(
            "workflow.patch_window_opened",
            "patch_window",
            Some(&window.id.to_string()),
            &json!({
                "window_id": window.id,
                "client_id": client_id,
                "workflow_id": run.rule_id,
                "run_id": run_id,
                "window_key": window.window_key,
                "window_start": window.window_start,
                "window_end": window.window_end,
                "has_conflicts": window.has_conflicts,
            }),
        )
        .await?;
        audit(
            ctx,
            org_id,
            actor_id,
            "workflow.patch_window_opened",
            "patch_window",
            &window.id.to_string(),
            json!({
                "client_id": client_id,
                "window_key": window.window_key,
                "has_conflicts": window.has_conflicts,
                "conflict_count": conflicts_list.len(),
                "risk_count": risks_list.len(),
            }),
        )
        .await?;
    }
    let work_due_at =
        core_domain::patch_window::prep_due_at(window.window_start, window.created_at);
    let followup_due_at =
        core_domain::patch_window::followup_due_at(window.window_end, window.created_at);
    Ok(json!({
        "windowId": window.id,
        "clientId": client_id,
        "clientName": client.name,
        "windowKey": window.window_key,
        "windowStart": window.window_start.to_rfc3339(),
        "windowEnd": window.window_end.to_rfc3339(),
        "timezone": window.timezone,
        "hasConflicts": window.has_conflicts,
        "conflictCount": conflicts_list.len(),
        "conflicts": conflicts_value,
        "risks": risks_value,
        "riskSummary": risk_summary,
        "workDueAt": work_due_at.to_rfc3339(),
        "followupDueAt": followup_due_at.to_rfc3339(),
    }))
}

async fn patch_window_confirm(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let window = patch_window_for(ctx, org_id, principal, params, context).await?;
    let acknowledged = params
        .get("conflictAcknowledged")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if window.has_conflicts && !acknowledged {
        return Err(ApiError::Conflict(
            "patchWindow.confirm: this window conflicts with existing records; acknowledge the conflicts explicitly to continue".into(),
        ));
    }
    let notes = bounded_patch_text(
        param_str(params, "notes")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        "notes",
        8000,
    )?;
    let notes = notes.as_deref();
    let was_confirmed = window.schedule_confirmed_at.is_some();
    let updated = core_db::patch_window::confirm_window(
        &mut ctx.tx,
        org_id,
        window.id,
        actor_id,
        acknowledged && window.has_conflicts,
        notes,
    )
    .await?;
    if !was_confirmed {
        ctx.emit(
            "workflow.patch_window_confirmed",
            "patch_window",
            Some(&updated.id.to_string()),
            &json!({
                "window_id": updated.id,
                "client_id": updated.client_id,
                "has_conflicts": updated.has_conflicts,
                "conflict_acknowledged": updated.conflict_acknowledged,
            }),
        )
        .await?;
        audit(
            ctx,
            org_id,
            actor_id,
            "workflow.patch_window_confirmed",
            "patch_window",
            &updated.id.to_string(),
            json!({
                "client_id": updated.client_id,
                "has_conflicts": updated.has_conflicts,
                "conflict_acknowledged": updated.conflict_acknowledged,
            }),
        )
        .await?;
    }
    Ok(json!({
        "windowId": updated.id,
        "confirmed": updated.schedule_confirmed_at.is_some(),
        "conflictAcknowledged": updated.conflict_acknowledged,
        "hasConflicts": updated.has_conflicts,
    }))
}

fn patch_notice_message_id(org_id: Uuid, window_id: Uuid, email: &str) -> String {
    let digest =
        Sha256::digest(format!("{org_id}:{window_id}:{}", email.to_lowercase()).as_bytes());
    format!(
        "pw-{}@{}",
        hex::encode(&digest[..16]),
        core_db::emails::OUTBOUND_ID_SUFFIX
    )
}

#[allow(clippy::too_many_arguments)]
async fn patch_window_notify(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let window = patch_window_for(ctx, org_id, principal, params, context).await?;
    let client = core_db::clients::get_client(&mut *ctx.tx, org_id, window.client_id).await?;
    let org = core_db::orgs::get_org(&mut *ctx.tx, org_id).await?;
    let actor = core_db::users::get_user(&mut *ctx.tx, org_id, actor_id)
        .await
        .ok();
    let contacts = core_db::clients::list_contacts(&mut *ctx.tx, org_id, window.client_id).await?;
    let selected_ids: Vec<Uuid> = context_string(context, "notify_contact_ids")
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|part| {
                    Uuid::parse_str(part).map_err(|_| {
                        ApiError::Validation(format!(
                            "notify_contact_ids entry {part:?} is not a UUID"
                        ))
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    let mut recipients: Vec<(Option<Uuid>, String, String)> = Vec::new();
    if !selected_ids.is_empty() {
        for id in selected_ids {
            let contact = contacts.iter().find(|c| c.id == id).ok_or_else(|| {
                ApiError::Validation(format!(
                    "notify_contact_ids entry {id} is not a contact on this client"
                ))
            })?;
            let email = contact
                .email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ApiError::Validation(format!(
                        "contact {} has no email address to notify",
                        contact.name
                    ))
                })?;
            if email.chars().count() > 320 || !email.contains('@') {
                return Err(ApiError::Validation(format!(
                    "contact {} has an invalid email address",
                    contact.name
                )));
            }
            recipients.push((Some(contact.id), email.to_string(), contact.name.clone()));
        }
    } else {
        for contact in &contacts {
            if let Some(email) = contact
                .email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if email.chars().count() > 320 || !email.contains('@') {
                    return Err(ApiError::Validation(format!(
                        "contact {} has an invalid email address",
                        contact.name
                    )));
                }
                recipients.push((Some(contact.id), email.to_string(), contact.name.clone()));
            }
        }
    }
    if let Some(raw) = context_string(context, "notify_emails") {
        for email in raw
            .split([',', '\n', ';', ' '])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !email.contains('@') || email.chars().count() > 320 {
                return Err(ApiError::Validation(format!(
                    "notify_emails entry {email:?} is not a valid email address"
                )));
            }
            recipients.push((None, email.to_string(), String::new()));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    recipients.retain(|(_, email, _)| seen.insert(email.to_lowercase()));
    if recipients.is_empty() {
        let updated = core_db::patch_window::set_notice_state(
            &mut ctx.tx,
            org_id,
            window.id,
            "held",
            Some("no_contacts"),
        )
        .await?;
        audit(
            ctx,
            org_id,
            actor_id,
            "workflow.patch_window_notified",
            "patch_window",
            &updated.id.to_string(),
            json!({ "client_id": updated.client_id, "state": "held", "detail": "no_contacts" }),
        )
        .await?;
        return Ok(json!({
            "windowId": updated.id,
            "state": "held",
            "queued": 0,
            "held": 0,
            "failed": 0,
            "recipients": [],
        }));
    }
    let caps = crate::routes::workflow_templates::org_capability_map(&mut ctx.tx, org_id).await?;
    let configured = caps
        .get("email_transport")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let template =
        core_db::templates::find_org_template(&mut *ctx.tx, org_id, "email", "patch_window_notice")
            .await?;
    let template_subject = template
        .as_ref()
        .and_then(|t| t.subject.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_PATCH_NOTICE_SUBJECT.to_string());
    let template_body = template
        .as_ref()
        .map(|t| t.body.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_PATCH_NOTICE_BODY.to_string());
    let template_html = template.as_ref().and_then(|t| t.html.clone());
    let mut base_ctx: core_domain::templates::RenderContext = std::collections::BTreeMap::new();
    base_ctx.insert("org.name".into(), org.name.clone());
    if let Some(actor) = actor.as_ref() {
        base_ctx.insert("user.name".into(), actor.display_name.clone());
    }
    base_ctx.insert("client.name".into(), client.name.clone());
    base_ctx.insert(
        "patch.window_start".into(),
        core_domain::patch_window::format_local(window.window_start, &window.timezone),
    );
    base_ctx.insert(
        "patch.window_end".into(),
        core_domain::patch_window::format_local(window.window_end, &window.timezone),
    );
    base_ctx.insert("patch.timezone".into(), window.timezone.clone());
    base_ctx.insert(
        "patch.scope".into(),
        window
            .scope
            .clone()
            .unwrap_or_else(|| "Client-wide patch window".into()),
    );
    base_ctx.insert(
        "patch.note".into(),
        window.maintenance_note.clone().unwrap_or_default(),
    );

    let render_copy = |ctx: &core_domain::templates::RenderContext| {
        let subject = core_domain::templates::render(TemplateKind::Email, &template_subject, ctx)
            .unwrap_or_else(|_| {
                core_domain::templates::render(
                    TemplateKind::Email,
                    DEFAULT_PATCH_NOTICE_SUBJECT,
                    ctx,
                )
                .unwrap_or_else(|_| "Upcoming patch window".to_string())
            });
        let body = core_domain::templates::render(TemplateKind::Email, &template_body, ctx)
            .unwrap_or_else(|_| {
                core_domain::templates::render(TemplateKind::Email, DEFAULT_PATCH_NOTICE_BODY, ctx)
                    .unwrap_or_else(|_| "A patch window is scheduled for your organisation.".into())
            });
        let html = template_html.as_deref().and_then(|html| {
            let escaped: core_domain::templates::RenderContext = ctx
                .iter()
                .map(|(k, v)| (k.clone(), core_mail::outbound::escape_html(v)))
                .collect();
            core_domain::templates::render(TemplateKind::Email, html, &escaped).ok()
        });
        (subject, body, html)
    };

    let mut queued = 0_i64;
    let mut held = 0_i64;
    let mut failed = 0_i64;
    let mut entries = Vec::new();
    for (contact_id, email, contact_name) in &recipients {
        let email_lower = email.to_ascii_lowercase();
        if let Some(existing) =
            core_db::patch_window::get_notification(&mut ctx.tx, org_id, window.id, &email_lower)
                .await?
        {
            if existing.status == "queued" {
                queued += 1;
                entries.push(json!({
                    "email": email_lower,
                    "contactId": contact_id,
                    "status": "already_queued",
                    "messageId": existing.email_message_id,
                }));
                continue;
            }
        }
        if !configured {
            core_db::patch_window::upsert_notification(
                &mut ctx.tx,
                Uuid::now_v7(),
                org_id,
                window.id,
                *contact_id,
                &email_lower,
                "held",
                None,
                Some("email_transport_not_configured"),
            )
            .await?;
            held += 1;
            entries.push(json!({
                "email": email_lower,
                "contactId": contact_id,
                "status": "held",
                "detail": "email_transport_not_configured",
            }));
            continue;
        }
        let mut ctx_map = base_ctx.clone();
        ctx_map.insert("contact.name".into(), contact_name.clone());
        ctx_map.insert("contact.email".into(), email_lower.clone());
        let (subject, body, html) = render_copy(&ctx_map);
        let kind = core_mail::outbound::OutboundKind::Templated {
            subject,
            body,
            html,
        };
        let rfc_message_id = patch_notice_message_id(org_id, window.id, email);
        let result = crate::email::enqueue_outbound_with_id(
            &mut ctx.tx,
            crate::email::OutboundEnqueue {
                mail: &state.mail,
                org_id,
                to_addresses: vec![email_lower.clone()],
                kind: &kind,
                in_reply_to: None,
                references: vec![],
                ticket_id: None,
                signer: None,
                overrides: crate::email::EnvelopeOverrides::default(),
            },
            Some(rfc_message_id),
        )
        .await;
        match result {
            Ok((message_id, created)) => {
                core_db::patch_window::upsert_notification(
                    &mut ctx.tx,
                    Uuid::now_v7(),
                    org_id,
                    window.id,
                    *contact_id,
                    &email_lower,
                    "queued",
                    message_id,
                    if created {
                        None
                    } else {
                        Some("already_queued")
                    },
                )
                .await?;
                queued += 1;
                entries.push(json!({
                    "email": email_lower,
                    "contactId": contact_id,
                    "status": if created { "queued" } else { "already_queued" },
                    "messageId": message_id,
                }));
            }
            Err(error) => {
                tracing::warn!(
                    window_id = %window.id,
                    %error,
                    "patch window notice enqueue failed for one recipient"
                );
                core_db::patch_window::upsert_notification(
                    &mut ctx.tx,
                    Uuid::now_v7(),
                    org_id,
                    window.id,
                    *contact_id,
                    &email_lower,
                    "failed",
                    None,
                    Some("enqueue_failed"),
                )
                .await?;
                failed += 1;
                entries.push(json!({
                    "email": email_lower,
                    "contactId": contact_id,
                    "status": "failed",
                    "detail": "enqueue_failed",
                }));
            }
        }
    }
    let (state_label, detail) = if failed > 0 {
        ("failed", Some("one_or_more_recipients_failed"))
    } else if held > 0 {
        ("held", Some("email_transport_not_configured"))
    } else {
        ("queued", None)
    };
    let updated = core_db::patch_window::set_notice_state(
        &mut ctx.tx,
        org_id,
        window.id,
        state_label,
        detail,
    )
    .await?;
    ctx.emit(
        "workflow.patch_window_notified",
        "patch_window",
        Some(&updated.id.to_string()),
        &json!({
            "window_id": updated.id,
            "client_id": updated.client_id,
            "state": state_label,
            "queued": queued,
            "held": held,
            "failed": failed,
        }),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "workflow.patch_window_notified",
        "patch_window",
        &updated.id.to_string(),
        json!({
            "client_id": updated.client_id,
            "state": state_label,
            "queued": queued,
            "held": held,
            "failed": failed,
        }),
    )
    .await?;
    Ok(json!({
        "windowId": updated.id,
        "state": state_label,
        "queued": queued,
        "held": held,
        "failed": failed,
        "recipients": entries,
    }))
}

async fn patch_window_review_risks(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let window = patch_window_for(ctx, org_id, principal, params, context).await?;
    let notes = bounded_patch_text(
        param_str(params, "notes")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        "notes",
        8000,
    )?;
    let links = bounded_patch_text(
        param_str(params, "links")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        "links",
        8000,
    )?;
    let notes = notes.as_deref();
    let links = links.as_deref();
    if notes.is_none() && links.is_none() {
        return Err(ApiError::Validation(
            "patchWindow.reviewRisks: record review notes or record links".into(),
        ));
    }
    let updated =
        core_db::patch_window::review_risks(&mut ctx.tx, org_id, window.id, actor_id, notes, links)
            .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "workflow.patch_window_risks_reviewed",
        "patch_window",
        &updated.id.to_string(),
        json!({
            "client_id": updated.client_id,
            "risk_count": updated.risks.as_array().map(|a| a.len()).unwrap_or(0),
            "has_links": links.is_some(),
        }),
    )
    .await?;
    Ok(json!({
        "windowId": updated.id,
        "risksReviewed": updated.risks_reviewed_at.is_some(),
        "riskCount": updated.risks.as_array().map(|a| a.len()).unwrap_or(0),
    }))
}

async fn patch_window_line_up_work(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let window = patch_window_for(ctx, org_id, principal, params, context).await?;
    let existing_ids = window.work_task_ids.as_array().cloned().unwrap_or_default();
    let due_at = core_domain::patch_window::prep_due_at(window.window_start, Utc::now());
    if let Some(project_id) = window.work_project_id {
        if !existing_ids.is_empty() {
            return Ok(json!({
                "windowId": window.id,
                "projectId": project_id,
                "taskIds": window.work_task_ids,
                "dueAt": due_at.to_rfc3339(),
                "created": false,
            }));
        }
    }
    let client = core_db::clients::get_client(&mut *ctx.tx, org_id, window.client_id).await?;
    let project = patch_work_project(ctx, org_id, actor_id, window.client_id, &client.name).await?;
    let assignee = active_patch_assignee(ctx, org_id, &window).await;
    let local_start =
        core_domain::patch_window::format_local(window.window_start, &window.timezone);
    let local_end = core_domain::patch_window::format_local(window.window_end, &window.timezone);
    let scope = window
        .scope
        .as_deref()
        .unwrap_or("Client-wide patch window");
    let note = window
        .maintenance_note
        .as_deref()
        .map(|n| format!("\nMaintenance or blackout note: {n}"))
        .unwrap_or_default();
    let work = [
        (
            format!("Prepare patch window {}: patch list and rollback plan", window.window_key),
            format!(
                "Prepare the patch list, known issues and rollback plan for {client_name}'s patch window {key} ({start} to {end}, {tz}). Scope: {scope}.{note}",
                client_name = client.name,
                key = window.window_key,
                start = local_start,
                end = local_end,
                tz = window.timezone,
            ),
        ),
        (
            format!("Prepare patch window {}: confirm maintenance window and access", window.window_key),
            format!(
                "Confirm the maintenance window, maintenance-period conflicts and technician access for {client_name}'s patch window {key} ({start} to {end}, {tz}). Scope: {scope}.{note}",
                client_name = client.name,
                key = window.window_key,
                start = local_start,
                end = local_end,
                tz = window.timezone,
            ),
        ),
    ];
    let mut task_ids = Vec::new();
    for (title, description) in work {
        let task = create_patch_work_task(
            ctx,
            org_id,
            actor_id,
            project.id,
            &title,
            &description,
            due_at,
            assignee,
            window.responsible_team.as_deref(),
        )
        .await?;
        task_ids.push(json!(task.id));
    }
    let task_ids_value = json!(task_ids);
    let updated = core_db::patch_window::record_work(
        &mut ctx.tx,
        org_id,
        window.id,
        actor_id,
        project.id,
        &task_ids_value,
    )
    .await?;
    ctx.emit(
        "workflow.patch_window_work_lined_up",
        "patch_window",
        Some(&updated.id.to_string()),
        &json!({
            "window_id": updated.id,
            "client_id": updated.client_id,
            "project_id": project.id,
            "task_ids": task_ids_value,
            "assignee_id": assignee,
            "due_at": due_at,
        }),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "workflow.patch_window_work_lined_up",
        "patch_window",
        &updated.id.to_string(),
        json!({
            "client_id": updated.client_id,
            "project_id": project.id,
            "task_count": updated.work_task_ids.as_array().map(|a| a.len()).unwrap_or(0),
            "assignee_id": assignee,
        }),
    )
    .await?;
    Ok(json!({
        "windowId": updated.id,
        "projectId": project.id,
        "taskIds": updated.work_task_ids,
        "dueAt": due_at.to_rfc3339(),
        "created": true,
    }))
}

async fn patch_window_record_outcome(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    actor_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let window = patch_window_for(ctx, org_id, principal, params, context).await?;
    let outcome_raw = param_str(params, "outcome").ok_or_else(|| {
        ApiError::Validation("patchWindow.recordOutcome: outcome is required".into())
    })?;
    let outcome =
        core_domain::patch_window::validate_outcome(outcome_raw).map_err(ApiError::Validation)?;
    if let Some(existing) = window.outcome.as_deref() {
        if existing == outcome {
            return Ok(json!({
                "windowId": window.id,
                "outcome": existing,
                "followUpNeeded": window.follow_up_needed,
                "followUpTaskId": window.follow_up_task_id,
            }));
        }
        return Err(ApiError::Conflict(
            "patchWindow.recordOutcome: an outcome is already recorded for this window".into(),
        ));
    }
    let notes = param_str(params, "notes")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::Validation("patchWindow.recordOutcome: notes are required".into())
        })?;
    if notes.chars().count() > 8000 {
        return Err(ApiError::Validation(
            "patchWindow.recordOutcome: notes may be at most 8000 characters".into(),
        ));
    }
    let evidence = bounded_patch_text(
        param_str(params, "evidence")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        "evidence",
        4000,
    )?;
    let evidence = evidence.as_deref();
    let explicit_follow_up = params
        .get("followUpNeeded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let follow_up_from_input = context_bool(context, "followup_on_incomplete").unwrap_or(true);
    let follow_up_needed = explicit_follow_up || (outcome != "went_ahead" && follow_up_from_input);
    let mut follow_up_task_id = None;
    if follow_up_needed && window.follow_up_task_id.is_none() {
        let client = core_db::clients::get_client(&mut *ctx.tx, org_id, window.client_id).await?;
        let project = match window.work_project_id {
            Some(project_id) => {
                core_db::projects::get_project(&mut *ctx.tx, org_id, project_id).await?
            }
            None => {
                patch_work_project(ctx, org_id, actor_id, window.client_id, &client.name).await?
            }
        };
        let due_at = core_domain::patch_window::followup_due_at(window.window_end, Utc::now());
        let assignee = active_patch_assignee(ctx, org_id, &window).await;
        let title = format!(
            "Follow up patch window {}: {}",
            window.window_key,
            outcome.replace('_', " ")
        );
        let description = format!(
            "The patch window for {} ended as {}. Notes: {}{}",
            client.name,
            outcome.replace('_', " "),
            notes,
            evidence
                .map(|e| format!(" Evidence: {e}"))
                .unwrap_or_default()
        );
        let task = create_patch_work_task(
            ctx,
            org_id,
            actor_id,
            project.id,
            &title,
            &description,
            due_at,
            assignee,
            window.responsible_team.as_deref(),
        )
        .await?;
        follow_up_task_id = Some(task.id);
    }
    let updated = core_db::patch_window::record_outcome(
        &mut ctx.tx,
        org_id,
        window.id,
        outcome,
        notes,
        evidence,
        follow_up_needed,
        follow_up_task_id,
        actor_id,
        Utc::now(),
    )
    .await?;
    ctx.emit(
        "workflow.patch_window_outcome_recorded",
        "patch_window",
        Some(&updated.id.to_string()),
        &json!({
            "window_id": updated.id,
            "client_id": updated.client_id,
            "outcome": updated.outcome,
            "follow_up_needed": updated.follow_up_needed,
            "follow_up_task_id": updated.follow_up_task_id,
            "recorded_by": updated.outcome_recorded_by,
        }),
    )
    .await?;
    audit(
        ctx,
        org_id,
        actor_id,
        "workflow.patch_window_outcome_recorded",
        "patch_window",
        &updated.id.to_string(),
        json!({
            "client_id": updated.client_id,
            "window_key": updated.window_key,
            "outcome": updated.outcome,
            "follow_up_needed": updated.follow_up_needed,
            "follow_up_task_id": updated.follow_up_task_id,
        }),
    )
    .await?;
    Ok(json!({
        "windowId": updated.id,
        "outcome": updated.outcome,
        "followUpNeeded": updated.follow_up_needed,
        "followUpTaskId": updated.follow_up_task_id,
    }))
}

/// Shared validation helper for `ticket.comment`: the existing seam arm
/// inserts a comment as `author_id: None`; the triage template records a real
/// staff response through the comment route. This function is kept for callers
/// that need to know whether a staff response exists.
pub async fn has_staff_response(
    ctx: &mut OrgTx<'_>,
    org_id: Uuid,
    ticket_id: Uuid,
) -> ApiResult<bool> {
    Ok(
        core_db::tickets::earliest_staff_comment(&mut ctx.tx, org_id, ticket_id)
            .await?
            .is_some(),
    )
}
