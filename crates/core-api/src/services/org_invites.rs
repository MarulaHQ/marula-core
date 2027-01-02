//! Shared org invitation path used by the team invite route and manual
//! workflow starts (new-hire onboarding).
//!
//! The invite path stays the ONLY account-creation path: the user row lands
//! inactive with an unusable password hash, one hashed single-use setup token
//! is stored, the `user.invited` event and audit row ride the same
//! transaction, and the normal invitation email is queued through the
//! outbound ledger. Callers never set a password and never bypass the
//! token/email mechanics.

use crate::auth::handlers::validate_email;
use crate::error::{ApiError, ApiResult};
use crate::org_tx::OrgTx;
use crate::state::AppState;
use chrono::{DateTime, Utc};
use core_db::org_users::OrgUserEntry;
use core_domain::entities::{Actor, AuditEvent};
use core_domain::events::types;
use core_domain::policy::BuiltinRole;
use rand::TryRng;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(crate) const INVITE_TTL_SECS: i64 = 7 * 24 * 3600;

pub(crate) fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn new_setup_token() -> ApiResult<String> {
    let mut bytes = [0u8; 32];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|error| ApiError::Internal(anyhow::anyhow!("OS CSPRNG unavailable: {error}")))?;
    Ok(hex::encode(bytes))
}

/// Parses one builtin role preset with the same rule the team invite
/// surface enforces. An unknown value is a typed 422 `invalid_org_role`.
pub fn parse_role(raw: &str) -> ApiResult<BuiltinRole> {
    let trimmed = raw.trim();
    BuiltinRole::parse_preset(trimmed).ok_or_else(|| ApiError::InvalidOrgRole {
        role: trimmed.to_string(),
    })
}

/// Parses optional comma, semicolon or newline separated additional role
/// presets, refusing any invalid one before any record is written.
pub fn parse_additional_roles(raw: Option<&str>) -> ApiResult<Vec<BuiltinRole>> {
    let mut roles = Vec::new();
    let Some(raw) = raw else {
        return Ok(roles);
    };
    for token in raw.split([',', ';', '\n', '\r']) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let role = parse_role(token)?;
        if !roles.contains(&role) {
            roles.push(role);
        }
    }
    Ok(roles)
}

/// Primary role plus optional additional presets, deduped in request order.
pub fn parse_roles(primary: &str, additional: Option<&str>) -> ApiResult<Vec<BuiltinRole>> {
    let mut roles = vec![parse_role(primary)?];
    for role in parse_additional_roles(additional)? {
        if !roles.contains(&role) {
            roles.push(role);
        }
    }
    Ok(roles)
}

/// The result of an invite inside the caller's transaction. The setup token
/// is plaintext ONLY in this return value; the database stores its sha-256.
pub struct InvitedUser {
    pub entry: OrgUserEntry,
    pub setup_token: String,
    pub expires_at: DateTime<Utc>,
    pub roles: Vec<BuiltinRole>,
    pub email_message_id: Option<Uuid>,
}

/// Creates the inactive invited user through the normal invitation path and
/// queues the invitation email in the same org-bound transaction. Duplicate
/// email (any state) refuses typed with `user_email_taken` before writing.
#[allow(clippy::too_many_arguments)]
pub async fn invite_user(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    org_id: Uuid,
    actor_id: Uuid,
    inviter_name: &str,
    email: &str,
    display_name: &str,
    roles: &[BuiltinRole],
) -> ApiResult<InvitedUser> {
    validate_email(email)?;
    let display_name = display_name.trim();
    if display_name.is_empty() {
        return Err(ApiError::Validation("display_name is required".into()));
    }
    if roles.is_empty() {
        return Err(ApiError::Validation(
            "at least one org role is required".into(),
        ));
    }
    let mut distinct = Vec::new();
    for role in roles {
        if !distinct.contains(role) {
            distinct.push(*role);
        }
    }
    if core_db::org_users::find_any_by_email(&mut *ctx.tx, org_id, email)
        .await?
        .is_some()
    {
        return Err(ApiError::UniqueConflict {
            kind: "user_email_taken",
            message: "an account with this email already exists",
        });
    }
    let entry = core_db::org_users::create_invited_user(
        &mut *ctx.tx,
        Uuid::now_v7(),
        org_id,
        email.trim(),
        display_name,
    )
    .await?;
    for role in &distinct {
        let role_id =
            core_db::org_users::find_builtin_role_id(&mut *ctx.tx, org_id, role.as_str()).await?;
        core_db::users::assign_role(&mut *ctx.tx, entry.id, role_id).await?;
    }

    let setup_token = new_setup_token()?;
    let expires_at = Utc::now() + chrono::Duration::seconds(INVITE_TTL_SECS);
    core_db::org_users::insert_invite(
        &mut *ctx.tx,
        Uuid::now_v7(),
        org_id,
        entry.id,
        &hash_token(&setup_token),
        actor_id,
        expires_at,
    )
    .await?;

    let role_names: Vec<&str> = distinct.iter().map(|role| role.as_str()).collect();
    ctx.emit(
        types::USER_INVITED,
        "user",
        Some(entry.id.to_string().as_str()),
        &serde_json::to_value(core_domain::events::UserInvited {
            user_id: entry.id,
            email: entry.email.clone(),
            display_name: entry.display_name.clone(),
            role: distinct[0].as_str().to_string(),
        })
        .unwrap_or_else(|_| serde_json::json!({})),
    )
    .await?;
    core_db::audit::insert(
        &mut *ctx.tx,
        &AuditEvent {
            id: Uuid::now_v7(),
            org_id,
            actor: Actor::Human(actor_id),
            action: "org_user.invited".into(),
            entity_type: Some("user".into()),
            entity_id: Some(entry.id.to_string()),
            detail: serde_json::json!({
                "email": entry.email,
                "role": distinct[0].as_str(),
                "roles": role_names,
                "requested_by": actor_id,
                "invite_expires_at": expires_at,
                "invite_email": "queued",
            }),
            ip: None,
            occurred_at: Utc::now(),
        },
    )
    .await?;

    let org = core_db::orgs::get_org(&mut *ctx.tx, org_id).await?;
    let invite_url = format!(
        "{}/accept-invite?token={}",
        state.config.web_base_url.trim_end_matches('/'),
        setup_token
    );
    let (email_message_id, _) = crate::email::enqueue_outbound_with_id(
        &mut ctx.tx,
        crate::email::OutboundEnqueue {
            mail: &state.mail,
            org_id,
            to_addresses: vec![entry.email.clone()],
            kind: &core_mail::outbound::OutboundKind::UserInvited {
                display_name: display_name.to_string(),
                org_name: org.name,
                inviter_name: inviter_name.to_string(),
                invite_url,
                expires_at: expires_at.format("%d %B %Y").to_string(),
            },
            in_reply_to: None,
            references: vec![],
            ticket_id: None,
            // The product writes to someone who has never signed in:
            // the workspace closes the mail, nobody signs it personally.
            signer: None,
            overrides: crate::email::EnvelopeOverrides::default(),
        },
        None,
    )
    .await?;

    Ok(InvitedUser {
        entry,
        setup_token,
        expires_at,
        roles: distinct,
        email_message_id,
    })
}
