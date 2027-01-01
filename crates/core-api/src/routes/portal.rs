//! Client-portal HTTP surface (portal v1): login/refresh with a DEDICATED
//! token family, own-client ticket list/detail, and replies that always
//! create `client_visible` notes under portal-tier audit provenance.
//!
//! Purpose: the only endpoints portal users may call. Every authenticated
//! route sits behind `require_portal_auth` (kind:"portal" JWT + fresh
//! per-request user load) and every read/write is scoped to the caller's
//! client_id on top of org RLS. Comment visibility flows through
//! `core_domain::notes::visible_kinds` — the it_manager tier widens to
//! in-house updates; `internal` is unreachable from ANY portal role.
//!
//! Non-purpose: staff-side administration of portal users (that is
//! `routes::portal_admin`, behind the staff permission matrix); no MFA for
//! portal v1 (documented deferral — TOTP/WebAuthn enrollment is a staff
//! feature); no ticket creation or status changes from the portal.

use crate::auth::cookies;
use crate::auth::jwt;
use crate::auth::PortalAuthed;
use crate::client_ip::ClientIp;
use crate::error::{ApiError, ApiResult};
use crate::org_tx;
use crate::state::AppState;
use axum::{
    extract::{Extension, Path, Query, State},
    http::{header::AUTHORIZATION, Extensions},
    middleware::Next,
    response::IntoResponse,
    Json,
};
use core_domain::entities::{Actor, AuditEvent, PortalRole, TicketComment};
use core_domain::events::types;
use core_domain::policy::check_portal;
use core_domain::status::{NoteKind, TicketStatusCategory};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

/// Axum middleware for /api/portal/*: verifies the PORTAL token family and
/// loads the caller fresh per request. Staff tokens fail verification by
/// family, disabled/missing users fail the fresh load — revocation is
/// instant.
pub async fn require_portal_auth(
    State(state): State<crate::state::AppState>,
    mut request: axum::extract::Request,
    next: Next,
) -> Result<axum::response::Response, ApiError> {
    let token = request
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| ApiError::Unauthorized("missing bearer token".into()))?
        .to_string();

    let claims = jwt::verify_portal_access_token(&state.config, &token)
        .ok_or_else(|| ApiError::Unauthorized("invalid or expired token".into()))?;
    let (portal_user_id, org_id, client_id, session_id) = claims;

    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, portal_user_id)
        .await
        .map_err(ApiError::from)?;
    let user = core_db::portal::get_portal_user(&mut *tx, org_id, portal_user_id)
        .await
        .map_err(|_| ApiError::Unauthorized("portal user not found".into()))?;
    tx.commit().await.map_err(ApiError::from)?;
    if user.status != core_domain::entities::PortalUserStatus::Active {
        return Err(ApiError::Unauthorized("account disabled".into()));
    }
    // Defense in depth: the claim's client binding must match the stored row.
    if user.client_id != client_id {
        return Err(ApiError::Unauthorized("client mismatch".into()));
    }

    request.extensions_mut().insert(PortalAuthed {
        user,
        session_id: Some(session_id),
    });
    Ok(next.run(request).await)
}

fn portal_actor(role: PortalRole, id: Uuid) -> Actor {
    match role {
        PortalRole::Contact => Actor::PortalContact(id),
        PortalRole::Approver => Actor::PortalApprover(id),
        PortalRole::ItManager => Actor::PortalItManager(id),
    }
}

// --- auth ---------------------------------------------------------------------

#[derive(Debug, Deserialize, ToSchema)]
pub struct PortalLoginRequest {
    pub email: String,
    pub password: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PortalLoginResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub session_id: Uuid,
    pub expires_in: i64,
    pub portal_user: PortalProfile,
}

/// The signed-in portal identity (also served by GET /api/portal/me).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PortalProfile {
    pub id: Uuid,
    pub org_id: Uuid,
    pub client_id: Uuid,
    pub email: String,
    pub display_name: String,
    pub role: PortalRole,
}

/// POST /api/portal/login — argon2 verify against `portal_users`. No MFA in
/// portal v1 (documented deferral). Disabled accounts resolve to nothing →
/// uniform 401, never revealing which half failed.
#[utoipa::path(operation_id = "portal_login", post, path = "/api/portal/login", tag = "portal",
    request_body = PortalLoginRequest, responses(
        (status = 200, body = PortalLoginResponse),
        (status = 401, description = "bad credentials")
))]
// An ambiguous address (a live portal identity in two tenants) also resolves
// to nothing (0183). This stays in a plain comment rather than the doc block
// above: `utoipa` turns that block into the operation summary, which is the
// pinned API contract, and a behaviour note should not move `fixtures/openapi`.
pub async fn login(
    State(state): State<AppState>,
    Extension(ClientIp(client_ip)): Extension<ClientIp>,
    Json(req): Json<PortalLoginRequest>,
) -> ApiResult<axum::response::Response> {
    // Durable per-IP + per-actor deny-by-default gate BEFORE identity
    // resolution (Wave 54 lane S2a). The kind is the PORTAL's own, so the
    // rows this path reads are the rows it writes: a contact guessing a
    // password cannot arm — or clear — a staff member's sign-in gate, and a
    // locked caller pays no argon2 verify and mints no session. The answer is
    // the uniform 401 for the same reason as `/api/auth/login`: a typed
    // throttle would let an anonymous caller probe whether an address is
    // locked (threat model §A1).
    crate::auth::hardening::enforce_gate(
        &state,
        crate::auth::hardening::kinds::PORTAL_PASSWORD_LOGIN,
        &client_ip,
        crate::auth::hardening::GateSubject::Email(&req.email),
        true,
    )
    .await?;
    // Take the hash slot BEFORE any password work (Wave 58 lane `p58-hashing`,
    // same bound and same reasoning as `auth::handlers::login`). Both arms
    // below — the resolved verify and the two dummy-verify arms — run
    // argon2id, and holding the permit across the branch is what makes the
    // bound cover all of them. Acquiring before the identity read means a
    // saturated process does no DB work at all for the refused request.
    let permit = match state.config.auth_hash_gate().admit().await {
        Ok(permit) => permit,
        Err(refused) => return Ok(crate::auth::handlers::hash_slots_exhausted(refused)),
    };
    // Narrow SECURITY DEFINER bridge (migration 0021): identity only. An
    // address that is a portal identity in more than one tenant resolves to
    // nothing (0183) rather than picking one: the unresolved arm below pays
    // the same dummy verify and returns the same 401, so the refusal cannot
    // tell an anonymous caller which tenant held the mailbox.
    let resolved: Option<(Uuid, Uuid, Uuid)> =
        sqlx::query_as("SELECT portal_user_id, org_id, client_id FROM portal_resolve_login($1)")
            .bind(&req.email)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
    let (user_id, org_id, _client_id) = match resolved {
        Some(triple) => triple,
        None => {
            // Same equalisation as `/api/auth/login` (Wave 54 lane S2c): an
            // unresolved address pays one argon2 verify, so the uniform 401's
            // duration cannot answer "does this portal account exist". The
            // verify IS the bounded work here, so the slot is held until it
            // returns.
            crate::auth::password::spend_dummy_verify(req.password.clone()).await;
            drop(permit);
            return Err(ApiError::Unauthorized("invalid credentials".into()));
        }
    };

    // The credential read gets its own short transaction, committed BEFORE
    // the hash (Wave 58 lane `p58-hashing`, the shape `auth::handlers::login`
    // already uses). The old code kept this transaction open across the
    // verify, so every in-flight portal login pinned one of the app pool's
    // connections for the whole argon2 window; with the read committed first,
    // a hash never holds a connection and the pool is only rented to read.
    let creds = {
        let mut tx = state
            .pool
            .begin()
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
        core_db::set_org(&mut tx, org_id).await?;
        let creds =
            core_db::portal::find_portal_credentials_by_email(&mut *tx, org_id, &req.email).await?;
        tx.commit()
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
        creds
    };
    let creds = match creds {
        Some(creds) if creds.id == user_id => creds,
        // The bridge and the RLS-scoped lookup disagree (an identity deleted
        // or disabled between the two reads). Unreachable in the ordinary
        // path, so it pays the verify too rather than becoming a second,
        // quicker 401 anyone can aim at.
        _ => {
            crate::auth::password::spend_dummy_verify(req.password.clone()).await;
            drop(permit);
            return Err(ApiError::Unauthorized("invalid credentials".into()));
        }
    };
    let verified =
        crate::auth::password::verify_async(req.password.clone(), creds.password_hash.clone())
            .await;
    // The hash slot is released the moment the hash returns. Everything below
    // is ordinary request handling.
    drop(permit);
    if !verified {
        audit_best_effort(
            &state,
            org_id,
            portal_actor(creds.role, creds.id),
            "portal.login_failed",
            Some("portal_user"),
            Some(creds.id.to_string()),
            serde_json::json!({}),
        )
        .await;
        let _ = crate::auth::hardening::record_failure(
            &state,
            crate::auth::hardening::kinds::PORTAL_PASSWORD_LOGIN,
            &client_ip,
            crate::auth::hardening::GateSubject::Email(&req.email),
        )
        .await;
        return Err(ApiError::Unauthorized("invalid credentials".into()));
    }
    // First successful login activates an invited identity. Its own short
    // transaction: the credential read above is already closed, so this write
    // never shares a scope with the verify.
    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    core_db::set_org(&mut tx, org_id).await?;
    core_db::portal::activate_on_first_login(&mut *tx, org_id, creds.id).await?;
    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

    let identity = PortalIdentity {
        id: creds.id,
        org_id,
        client_id: creds.client_id,
        email: creds.email.clone(),
        display_name: creds.display_name.clone(),
        role: creds.role,
    };
    let response = issue_portal_tokens(&state, &identity, None).await?;
    let _ = crate::auth::hardening::record_success(
        &state,
        crate::auth::hardening::kinds::PORTAL_PASSWORD_LOGIN,
        &client_ip,
        crate::auth::hardening::GateSubject::Email(&req.email),
    )
    .await;
    audit_best_effort(
        &state,
        org_id,
        portal_actor(creds.role, creds.id),
        "portal.login",
        Some("portal_user"),
        Some(creds.id.to_string()),
        serde_json::json!({ "method": "password" }),
    )
    .await;
    let cookies_head = portal_cookie_head(&state, response.session_id, &response.refresh_token);
    Ok(portal_json_response(response, cookies_head))
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PortalRefreshRequest {
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub session_id: Option<Uuid>,
}

/// POST /api/portal/refresh — rotation within the portal session family.
/// A presented token resolves ONLY via its live session row; rotation
/// revokes that row, so replaying an old refresh token fails.
#[utoipa::path(operation_id = "portal_refresh", post, path = "/api/portal/refresh", tag = "portal",
    request_body = PortalRefreshRequest,
    responses((status = 200, body = PortalLoginResponse),
              (status = 401, description = "the refresh token is invalid, expired or revoked"),
              (status = 403, description = "the csrf double-submit check failed")))]
pub async fn refresh(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Extension(ClientIp(client_ip)): Extension<ClientIp>,
    req: Option<Json<PortalRefreshRequest>>,
) -> ApiResult<axum::response::Response> {
    if !cookies::double_submit_ok(&headers) {
        return Err(ApiError::Forbidden("csrf check failed".into()));
    }
    // Per-IP throttle BEFORE session resolution (typed 429; no account
    // identity exists yet, so the code cannot fingerprint anything).
    crate::auth::hardening::enforce_gate(
        &state,
        crate::auth::hardening::kinds::REFRESH,
        &client_ip,
        crate::auth::hardening::GateSubject::IpOnly,
        false,
    )
    .await?;
    let refresh_token: Option<(Uuid, String)> = match req {
        Some(Json(PortalRefreshRequest {
            refresh_token: Some(t),
            session_id: Some(sid),
        })) => Some((sid, t)),
        _ => cookies::portal_refresh_pair_from(&headers),
    };
    let Some((session_id, raw_refresh)) = refresh_token else {
        return Err(ApiError::Unauthorized("invalid refresh token".into()));
    };
    let hash = jwt::hash_refresh_token(&raw_refresh);
    let resolved: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT portal_user_id, org_id, client_id FROM portal_resolve_session($1, $2)",
    )
    .bind(session_id)
    .bind(hash)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;
    let (user_id, org_id, client_id) =
        resolved.ok_or_else(|| ApiError::Unauthorized("invalid refresh token".into()))?;
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut rtx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut rtx, org_id, user_id)
        .await
        .map_err(ApiError::from)?;
    let user = core_db::portal::get_portal_user(&mut *rtx, org_id, user_id)
        .await
        .map_err(|_| ApiError::Unauthorized("invalid refresh token".into()))?;
    rtx.commit().await.map_err(ApiError::from)?;
    if user.status != core_domain::entities::PortalUserStatus::Active {
        return Err(ApiError::Unauthorized("account disabled".into()));
    }

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    core_db::set_org(&mut tx, org_id).await?;
    // Retire the presented session BEFORE minting its successor.
    core_db::portal::revoke_session(&mut *tx, session_id).await?;
    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

    let identity = PortalIdentity {
        id: user.id,
        org_id: user.org_id,
        client_id,
        email: user.email.clone(),
        display_name: user.display_name.clone(),
        role: user.role,
    };
    let response = issue_portal_tokens(&state, &identity, None).await?;
    let cookies_head = portal_cookie_head(&state, response.session_id, &response.refresh_token);
    Ok(portal_json_response(response, cookies_head))
}

// --- portal magic-link sign-in (Wave 41 lane 13) ------------------------------
//
// The client's own way in, and the reason `/portal/login` leads with a link
// rather than a password: the audience is somebody who was emailed a link and
// does not think of themselves as using a system.
//
// TWO FAMILIES, NEVER CROSSED. Consuming a link resolves a PORTAL identity and
// mints portal tokens through the same `issue_portal_tokens` the password path
// uses, so a portal link cannot produce a staff session and a staff magic link
// cannot produce a portal one. The token lives in its own table with its own
// foreign key (migration 0119) because the staff one is FK-bound to `users`.
//
// ENUMERATION. Both halves answer identically for every input. The request
// side resolves the address and mints nothing unless it is a portal identity
// in good standing, and returns `{"ok":true}` either way; the confirm side
// answers one 401 for unknown, used, expired, and disabled alike. Nothing here
// tells a prober whether an address belongs to a client of this service desk.

#[derive(Debug, Deserialize, ToSchema)]
pub struct PortalMagicLinkRequest {
    pub email: String,
}

/// POST /api/portal/magic-link/request — mail a single-use sign-in link.
///
/// Throttled per address and per IP on the portal's OWN gate kind, so a run
/// against portal addresses never locks a staff member out of `/api/login`.
#[utoipa::path(operation_id = "portal_magic_link_request", post, path = "/api/portal/magic-link/request", tag = "portal",
    request_body = PortalMagicLinkRequest, responses(
        (status = 200, description = "always ok — the answer never depends on whether the address matches"),
        (status = 429, description = "too many requests"),
        (status = 422, description = "validation error")
    ))]
pub async fn magic_link_request(
    State(state): State<AppState>,
    Extension(ClientIp(client_ip)): Extension<ClientIp>,
    Json(req): Json<PortalMagicLinkRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    let email = req.email.trim();
    crate::auth::hardening::enforce_gate(
        &state,
        crate::auth::hardening::kinds::PORTAL_MAGIC_LINK,
        &client_ip,
        crate::auth::hardening::GateSubject::Email(email),
        false,
    )
    .await?;

    // `portal_resolve_login` (0021) is the narrow cross-org bridge and already
    // restricts itself to `status IN ('active','invited')`, so a disabled
    // contact is never a candidate for a link. An address shared by two live
    // identities resolves to nothing (0183): no link is minted, and the caller
    // still sees the uniform `{"ok":true}` below.
    let resolved: Option<(Uuid, Uuid, Uuid)> =
        sqlx::query_as("SELECT portal_user_id, org_id, client_id FROM portal_resolve_login($1)")
            .bind(email)
            .fetch_optional(&state.pool)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;

    if let Some((portal_user_id, org_id, _client_id)) = resolved {
        issue_portal_magic_link(&state, portal_user_id, org_id, email).await?;
    }
    // Uniform regardless of what resolved above.
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// Mints the token, stores its hash, audits, and mails the link.
async fn issue_portal_magic_link(
    state: &AppState,
    portal_user_id: Uuid,
    org_id: Uuid,
    email: &str,
) -> ApiResult<()> {
    let kind = core_db::hardening::gate_kind::PORTAL_MAGIC_LINK;
    let raw = jwt::new_refresh_token();
    let token_hash = jwt::hash_refresh_token(&raw);
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(PORTAL_MAGIC_TTL_SECS);

    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, org_id).await?;
    // Asking for a fresh link retires the previous one, so a link forwarded out
    // of an old thread stops working.
    core_db::portal::invalidate_portal_one_use_tokens(&mut *tx, portal_user_id, kind).await?;
    core_db::portal::put_portal_one_use_token(
        &mut *tx,
        core_db::portal::PutPortalToken {
            id: Uuid::now_v7(),
            org_id,
            portal_user_id,
            kind,
            token_hash: &token_hash,
            expires_at,
        },
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;

    // The address rides out of the ledger rather than being re-read from
    // `users`, because this identity does not exist there.
    let mut mail_tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut mail_tx, org_id).await?;
    let link = format!(
        "{}/portal/login?token={}",
        state.config.public_base_url.trim_end_matches('/'),
        raw
    );
    crate::email::enqueue_outbound(
        &mut mail_tx,
        crate::email::OutboundEnqueue {
            mail: &state.mail,
            org_id,
            to_addresses: vec![email.to_string()],
            kind: &core_mail::outbound::OutboundKind::Templated {
                subject: "Your sign-in link".to_string(),
                body: format!(
                    "Open this single-use link to sign in (valid {PORTAL_MAGIC_TTL_SECS} \
                     seconds):\n{link}\n\nIf it wasn't you, ignore this mail."
                ),
                html: None,
            },
            in_reply_to: None,
            references: vec![],
            ticket_id: None,
            // Nobody signs it personally: the recipient may not even have
            // signed in yet, so the workspace signature closes it.
            signer: None,
            overrides: crate::email::EnvelopeOverrides::default(),
        },
    )
    .await?;
    mail_tx.commit().await.map_err(ApiError::from)?;
    Ok(())
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PortalMagicLinkConfirm {
    pub token: String,
}

/// POST /api/portal/magic-link/confirm — spend the link, get portal tokens.
///
/// One 401 for unknown, already-used, expired, and disabled alike. The claim
/// itself enforces the standing check (the UPDATE joins `portal_users`), so
/// there is no window between "may this identity sign in?" and "spend it".
#[utoipa::path(operation_id = "portal_magic_link_confirm", post, path = "/api/portal/magic-link/confirm", tag = "portal",
    request_body = PortalMagicLinkConfirm, responses(
        (status = 200, body = PortalLoginResponse),
        (status = 401, description = "the link is unknown, used, expired, or the account is disabled"),
        (status = 429, description = "too many attempts")
    ))]
pub async fn magic_link_confirm(
    State(state): State<AppState>,
    Extension(ClientIp(client_ip)): Extension<ClientIp>,
    Json(req): Json<PortalMagicLinkConfirm>,
) -> ApiResult<axum::response::Response> {
    crate::auth::hardening::enforce_gate(
        &state,
        crate::auth::hardening::kinds::PORTAL_MAGIC_LINK,
        &client_ip,
        crate::auth::hardening::GateSubject::IpOnly,
        false,
    )
    .await?;
    let presented = jwt::hash_refresh_token(req.token.trim());
    let resolution = core_db::portal::consume_portal_one_use_token(
        &state.pool,
        core_db::hardening::gate_kind::PORTAL_MAGIC_LINK,
        &presented,
    )
    .await
    .map_err(ApiError::from)?
    .ok_or_else(|| ApiError::Unauthorized("invalid or expired sign-in link".into()))?;

    // A first sign-in flips `invited` → `active`, exactly as the password path
    // does, so a link is a full first login rather than a half-state.
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, resolution.org_id).await?;
    core_db::portal::activate_on_first_login(
        &mut *tx,
        resolution.org_id,
        resolution.portal_user_id,
    )
    .await?;
    let user =
        core_db::portal::get_portal_user(&mut *tx, resolution.org_id, resolution.portal_user_id)
            .await?;
    tx.commit().await.map_err(ApiError::from)?;

    let identity = PortalIdentity {
        id: user.id,
        org_id: user.org_id,
        client_id: user.client_id,
        email: user.email.clone(),
        display_name: user.display_name.clone(),
        role: user.role,
    };
    let response = issue_portal_tokens(&state, &identity, None).await?;
    let cookies_head = portal_cookie_head(&state, response.session_id, &response.refresh_token);
    Ok(portal_json_response(response, cookies_head))
}

/// How long a portal sign-in link stays usable. The staff flow uses 15
/// minutes; the portal is a slower, less practised audience arriving from an
/// email, so it gets the same half-hour the password-reset link uses.
const PORTAL_MAGIC_TTL_SECS: i64 = 1800;

/// Cookie-trio shaper for the portal family (`marula_portal` jar).
fn portal_cookie_head(
    state: &AppState,
    session_id: Uuid,
    refresh: &str,
) -> Vec<(axum::http::HeaderName, String)> {
    let secure = state.config.public_base_url.starts_with("https");
    let csrf = cookies::new_csrf_token();
    vec![
        (
            axum::http::header::SET_COOKIE,
            cookies::portal_cookie(
                secure,
                &format!("{session_id}.{refresh}"),
                state.config.refresh_ttl_secs,
            ),
        ),
        (
            axum::http::header::SET_COOKIE,
            cookies::csrf_cookie(secure, &csrf),
        ),
    ]
}

fn portal_json_response(
    body: PortalLoginResponse,
    cookie_headers: Vec<(axum::http::HeaderName, String)>,
) -> axum::response::Response {
    let mut response = Json(body).into_response();
    for (name, value) in cookie_headers {
        if let Ok(value) = axum::http::HeaderValue::from_str(&value) {
            response.headers_mut().append(name, value);
        }
    }
    response
}

/// Everything the token issuer needs to mint both halves of the pair and
/// echo the profile back.
struct PortalIdentity {
    id: Uuid,
    org_id: Uuid,
    client_id: Uuid,
    email: String,
    display_name: String,
    role: PortalRole,
}

async fn issue_portal_tokens(
    state: &AppState,
    identity: &PortalIdentity,
    user_agent: Option<&str>,
) -> ApiResult<PortalLoginResponse> {
    let session_id = Uuid::now_v7();
    let refresh = jwt::new_refresh_token();
    let refresh_hash = jwt::hash_refresh_token(&refresh);
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(state.config.refresh_ttl_secs);
    // RLS-scoped write (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, identity.org_id, identity.id)
        .await
        .map_err(ApiError::from)?;
    core_db::portal::create_session(
        &mut *tx,
        session_id,
        identity.org_id,
        identity.id,
        &refresh_hash,
        user_agent,
        expires_at,
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    let access = jwt::issue_portal_access_token(
        &state.config,
        identity.id,
        identity.org_id,
        identity.client_id,
        session_id,
    )
    .map_err(|e| ApiError::Internal(e.into()))?;
    Ok(PortalLoginResponse {
        access_token: access,
        refresh_token: refresh,
        session_id,
        expires_in: state.config.access_ttl_secs,
        portal_user: PortalProfile {
            id: identity.id,
            org_id: identity.org_id,
            client_id: identity.client_id,
            email: identity.email.clone(),
            display_name: identity.display_name.clone(),
            role: identity.role,
        },
    })
}

pub(crate) async fn audit_best_effort(
    state: &AppState,
    org_id: Uuid,
    actor: Actor,
    action: &str,
    entity_type: Option<&str>,
    entity_id: Option<String>,
    detail: serde_json::Value,
) {
    let event = AuditEvent {
        id: Uuid::now_v7(),
        org_id,
        actor,
        action: action.into(),
        entity_type: entity_type.map(String::from),
        entity_id,
        detail,
        ip: None,
        occurred_at: chrono::Utc::now(),
    };
    // RLS-scoped write (pool carries no app.org_id GUC); best effort.
    let result = async {
        let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
        match &event.actor {
            Actor::Human(id) => {
                core_db::set_org_and_user(&mut tx, org_id, *id).await?;
            }
            _ => {
                core_db::set_org(&mut tx, org_id).await?;
            }
        }
        core_db::audit::insert(&mut *tx, &event).await?;
        tx.commit().await.map_err(ApiError::from)?;
        Ok::<(), ApiError>(())
    }
    .await;
    // Best effort, but LOUD (§6 — the audit trail is the security
    // authority): a swallowed audit failure must at least log its cause.
    if let Err(e) = result {
        tracing::error!(error = %e, action = %event.action, "portal audit insert failed");
    }
}

// --- profile ---------------------------------------------------------------

/// GET /api/portal/me — the signed-in portal identity.
#[utoipa::path(operation_id = "portal_me", get, path = "/api/portal/me", tag = "portal",
    security(("bearer" = [])), responses((status = 200, body = PortalProfile)))]
pub async fn me(extensions: Extensions) -> ApiResult<Json<PortalProfile>> {
    let authed = portal_authed(&extensions)?;
    Ok(Json(PortalProfile {
        id: authed.user.id,
        org_id: authed.user.org_id,
        client_id: authed.user.client_id,
        email: authed.user.email.clone(),
        display_name: authed.user.display_name.clone(),
        role: authed.user.role,
    }))
}

fn portal_authed(extensions: &Extensions) -> ApiResult<PortalAuthed> {
    extensions
        .get::<PortalAuthed>()
        .cloned()
        .ok_or_else(|| ApiError::Unauthorized("not authenticated".into()))
}

// --- tickets -----------------------------------------------------------------

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct PortalTicketListQuery {
    pub board_id: Option<Uuid>,
    pub category: Option<TicketStatusCategory>,
    #[serde(default = "default_limit")]
    pub limit: i64,
    #[serde(default)]
    pub offset: i64,
}

fn default_limit() -> i64 {
    50
}

/// A ticket as a CLIENT sees it.
///
/// The ticket fields are flattened exactly as they were, so the portal client
/// keeps reading the same keys; two status fields are added. `status_label`
/// is `None` when the status is not client-visible, and the client shows the
/// category word instead — which is the whole point of the per-status switch
/// in Settings: it changes what a client is told, in words, without hiding
/// where the ticket stands.
#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct PortalTicketView {
    #[serde(flatten)]
    pub ticket: core_domain::entities::Ticket,
    /// The status's own label, when the org allows clients to see it.
    pub status_label: Option<String>,
    /// The status id, so a client-side filter can group without guessing.
    pub status_id: uuid::Uuid,
}

/// GET /api/portal/tickets — the caller's client's tickets across EXPOSED
/// boards only. Unexposed boards are invisible, not empty-filtered.
#[utoipa::path(operation_id = "portal_list_tickets", get, path = "/api/portal/tickets", tag = "portal",
    security(("bearer" = [])), params(PortalTicketListQuery),
    responses((status = 200, body = [PortalTicketView])))]
pub async fn list_tickets(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<PortalTicketListQuery>,
) -> ApiResult<Json<Vec<PortalTicketView>>> {
    let authed = portal_authed(&extensions)?;
    check_portal(
        authed.user.role,
        core_domain::policy::PortalAction::ViewTickets,
    )
    .expect()
    .map_err(ApiError::Forbidden)?;
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, authed.user.org_id, authed.user.id)
        .await
        .map_err(ApiError::from)?;
    let views = core_db::portal::list_client_ticket_views(
        &mut *tx,
        authed.user.org_id,
        authed.user.client_id,
        core_db::portal::PortalTicketFilter {
            board_id: q.board_id,
            category: q.category,
            limit: q.limit.clamp(1, 200),
            offset: q.offset.max(0),
        },
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(views.into_iter().map(to_view).collect()))
}

/// GET /api/portal/tickets/{id} — detail plus comments through the
/// notes-taxonomy whitelist for the caller's tier. A ticket from another
/// client (or an unexposed board) is a 404, indistinguishable from absent.
#[utoipa::path(operation_id = "portal_get_ticket", get, path = "/api/portal/tickets/{id}", tag = "portal",
    security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = PortalTicketDetail), (status = 404)))]
pub async fn get_ticket(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<PortalTicketDetail>> {
    let authed = portal_authed(&extensions)?;
    check_portal(
        authed.user.role,
        core_domain::policy::PortalAction::ViewTickets,
    )
    .expect()
    .map_err(ApiError::Forbidden)?;
    let org_id = authed.user.org_id;
    let client_id = authed.user.client_id;
    let role = authed.user.role;

    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.user.id)
        .await
        .map_err(ApiError::from)?;
    let ticket = core_db::portal::get_client_ticket(&mut *tx, org_id, client_id, id).await?;
    let audience = audience_for(role);
    let comments = core_db::tickets::list_comments(
        &mut *tx,
        org_id,
        id,
        Some(core_domain::notes::visible_kinds(audience)),
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(PortalTicketDetail {
        ticket,
        comments,
        can_view_in_house_updates: matches!(
            audience,
            core_domain::notes::NoteAudience::PortalItManager
        ),
    }))
}

/// Portal tier → note-visibility audience. THE mapping of the v1 rule:
/// contact/approver see client-visible only; it_manager additionally sees
/// in-house updates; internal is unreachable for all three.
fn audience_for(role: PortalRole) -> core_domain::notes::NoteAudience {
    match role {
        PortalRole::Contact | PortalRole::Approver => core_domain::notes::NoteAudience::Portal,
        PortalRole::ItManager => core_domain::notes::NoteAudience::PortalItManager,
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct PortalTicketDetail {
    pub ticket: core_domain::entities::Ticket,
    /// Only the kinds this tier may read, filtered by the domain policy.
    pub comments: Vec<TicketComment>,
    pub can_view_in_house_updates: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PortalReplyRequest {
    pub body: String,
}

/// POST /api/portal/tickets/{id}/reply — ALWAYS creates a `client_visible`
/// comment regardless of tier, authored under portal audit provenance
/// (`actor_kind = portal_contact | portal_approver | portal_it_manager`;
/// `author_id` stays NULL because portal identities are not staff rows).
/// Emits the SAME `ticket.comment_added` event as staff replies so every
/// downstream notification path works unchanged.
#[utoipa::path(operation_id = "portal_reply", post, path = "/api/portal/tickets/{id}/reply", tag = "portal",
    security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = PortalReplyRequest,
    responses((status = 200, body = TicketComment), (status = 404)))]
pub async fn reply(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<PortalReplyRequest>,
) -> ApiResult<Json<TicketComment>> {
    let authed = portal_authed(&extensions)?;
    check_portal(
        authed.user.role,
        core_domain::policy::PortalAction::PostReply,
    )
    .expect()
    .map_err(ApiError::Forbidden)?;
    if req.body.trim().is_empty() {
        return Err(ApiError::Validation("reply body is required".into()));
    }
    let org_id = authed.user.org_id;
    let portal_user_id = authed.user.id;
    let client_id = authed.user.client_id;
    let role = authed.user.role;

    let comment = org_tx::with_org_tx(&state, org_id, portal_user_id, |mut ctx| async move {
        // Client+exposure scoped fetch: replying into another client's
        // ticket (or an unexposed board) is a NotFound before any write.
        let ticket =
            core_db::portal::get_client_ticket(&mut *ctx.tx, org_id, client_id, id).await?;
        let comment = core_db::tickets::insert_comment(
            &mut *ctx.tx,
            core_db::tickets::NewTicketComment {
                id: Uuid::now_v7(),
                org_id,
                ticket_id: id,
                author_id: None,
                kind: NoteKind::ClientVisible,
                body: req.body.trim(),
                workflow_meta: None,
            },
        )
        .await?;

        // Append-only provenance: WHO KIND of actor replied.
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: portal_actor(role, portal_user_id),
                action: "portal.ticket_reply".into(),
                entity_type: Some("ticket_comment".into()),
                entity_id: Some(comment.id.to_string()),
                detail: serde_json::json!({
                    "ticket_id": id,
                    "ticket_number": ticket.number.0,
                    "client_id": client_id,
                    "portal_role": role.as_str(),
                    "comment_kind": NoteKind::ClientVisible.as_str(),
                }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;

        // Normal comment event — staff notification paths unchanged.
        ctx.emit(
            types::TICKET_COMMENT_ADDED,
            "ticket_comment",
            Some(comment.id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::TicketCommentAdded {
                comment: comment.clone(),
                mentioned_user_ids: Vec::new(),
            })
            .unwrap_or_default(),
        )
        .await?;
        Ok((ctx, comment))
    })
    .await?;

    Ok(Json(comment))
}

// --- portal attachments (the private build tracker 2.14) -------------------------------------

/// Portal attachment view: metadata only (bytes stream on download).
#[derive(Debug, Serialize, ToSchema)]
pub struct PortalAttachmentView {
    pub id: Uuid,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

fn portal_attachment_visible_kinds(role: PortalRole) -> Vec<String> {
    core_domain::notes::visible_kinds(audience_for(role))
        .iter()
        .map(|k| k.as_str().to_string())
        .collect()
}

/// GET /api/portal/tickets/{id}/attachments — attachments the portal
/// caller may see: ticket-level files always; comment files only when the
/// owning note kind is visible to this tier.
#[utoipa::path(operation_id = "portal_list_attachments", get,
    path = "/api/portal/tickets/{id}/attachments", tag = "portal",
    security(("bearer" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = [PortalAttachmentView]), (status = 404)))]
pub async fn list_attachments(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<PortalAttachmentView>>> {
    let authed = portal_authed(&extensions)?;
    check_portal(
        authed.user.role,
        core_domain::policy::PortalAction::ViewTickets,
    )
    .expect()
    .map_err(ApiError::Forbidden)?;
    let org_id = authed.user.org_id;
    let client_id = authed.user.client_id;

    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.user.id)
        .await
        .map_err(ApiError::from)?;
    // Exposure + ownership gate (also 404s hidden tickets).
    core_db::portal::get_client_ticket(&mut *tx, org_id, client_id, id).await?;
    let kinds = portal_attachment_visible_kinds(authed.user.role);
    // The list applies the download door's admission rule too (Wave 55, F31):
    // a client is never offered a file the portal download would refuse.
    let items = core_db::attachments::list_portal_visible(
        &mut *tx,
        org_id,
        id,
        &kinds,
        crate::routes::attachments::scanner_installed(&state),
    )
    .await?
    .into_iter()
    .map(|a| PortalAttachmentView {
        id: a.id,
        filename: a.filename,
        content_type: a.content_type,
        size_bytes: a.size_bytes,
        sha256: a.sha256,
        created_at: a.created_at,
    })
    .collect();
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(items))
}

/// GET /api/portal/tickets/{id}/attachments/{attachment_id}/download —
/// streams one visible attachment through the API. Hidden or foreign
/// attachments are plain 404s (no existence leak).
#[utoipa::path(operation_id = "portal_download_attachment", get,
    path = "/api/portal/tickets/{id}/attachments/{attachment_id}/download", tag = "portal",
    security(("bearer" = [])),
    params(("id" = Uuid, Path), ("attachment_id" = Uuid, Path)),
    responses((status = 200, body = Vec<u8>, content_type = "application/octet-stream"), (status = 404),
        (status = 409, description = "the attachment has no admission verdict, so it is not served")))]
pub async fn download_attachment(
    State(state): State<AppState>,
    extensions: Extensions,
    Path((id, attachment_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<axum::response::Response> {
    use futures_util::StreamExt;
    let authed = portal_authed(&extensions)?;
    check_portal(
        authed.user.role,
        core_domain::policy::PortalAction::ViewTickets,
    )
    .expect()
    .map_err(ApiError::Forbidden)?;
    let org_id = authed.user.org_id;
    let client_id = authed.user.client_id;

    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.user.id)
        .await
        .map_err(ApiError::from)?;
    core_db::portal::get_client_ticket(&mut *tx, org_id, client_id, id).await?;
    let kinds = portal_attachment_visible_kinds(authed.user.role);
    let Some(attachment) =
        core_db::attachments::find_portal_visible(&mut *tx, org_id, id, attachment_id, &kinds)
            .await?
    else {
        return Err(ApiError::NotFound);
    };
    // The verdict is read in the same snapshot as the row, exactly as the
    // staff door does: an escalation between the two reads cannot slip
    // through. Wave 54 lane S7 — the portal used to stream whatever the
    // visibility JOIN returned, held or never scanned.
    let admission =
        crate::routes::attachments::verdict_for(&mut tx, org_id, &attachment.sha256).await?;
    tx.commit().await.map_err(ApiError::from)?;

    // A client gets the same answer a staff downloader gets — the door's
    // typed 409 — because an unscanned or held object is not a client's
    // problem to work around, and 404 would claim the file does not exist.
    crate::routes::attachments::check_admission(
        admission,
        crate::routes::attachments::scanner_installed(&state),
    )?;

    let obj = state
        .store
        .get(&attachment.storage_key)
        .await
        .map_err(crate::routes::attachments::store_error)?;
    let content_disposition = format!(
        "attachment; filename=\"{}\"",
        attachment.filename.replace(['"', '\\'], "")
    );
    let stream = obj.stream.map(|chunk| chunk.map_err(axum::Error::new));
    axum::response::Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, obj.content_type)
        .header(axum::http::header::CONTENT_DISPOSITION, content_disposition)
        .body(axum::body::Body::from_stream(stream))
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))
}

// --- CSAT surveys on resolution -----------------------------

/// Portal CSAT survey state as the in-app response route sees it.
#[derive(Debug, Serialize, ToSchema)]
pub struct PortalCsatView {
    pub ticket_id: Uuid,
    pub ticket_number: String,
    pub ticket_subject: String,
    /// `valid` renders the form; `responded` renders the thank-you state.
    pub status: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct PortalCsatSubmit {
    /// 1 (poor) – 5 (excellent).
    pub score: i16,
    #[serde(default)]
    pub comment: Option<String>,
}

fn csat_token_hash(raw: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(raw.as_bytes()))
}

/// GET /api/portal/csat/{token} — validity check for the in-app response
/// view. Scoped TWICE: the survey row must belong to the caller's client,
/// and the token must be live (sent, unexpired). Read-only — rendering the
/// form never burns the single-use token.
#[utoipa::path(operation_id = "portal_csat_view", get,
    path = "/api/portal/csat/{token}", tag = "portal",
    security(("bearer" = [])), params(("token" = String, Path)),
    responses((status = 200, body = PortalCsatView), (status = 404)))]
pub async fn csat_view(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(token): Path<String>,
) -> ApiResult<Json<PortalCsatView>> {
    let authed = portal_authed(&extensions)?;
    let org_id = authed.user.org_id;
    let client_id = authed.user.client_id;
    // RLS-scoped: peek + ticket read ride an org-bound tx like every other
    // tenant read (pool sessions carry no app.org_id GUC).
    let view = org_tx::with_org_tx(&state, org_id, authed.user.id, |mut ctx| async move {
        let survey = core_db::csat::peek(
            &mut *ctx.tx,
            &csat_token_hash(&token),
            org_id,
            client_id,
            chrono::Utc::now(),
        )
        .await?
        .ok_or(ApiError::NotFound)?;
        let ticket =
            core_db::portal::get_client_ticket(&mut *ctx.tx, org_id, client_id, survey.ticket_id)
                .await
                .map_err(|_| ApiError::NotFound)?;
        Ok((
            ctx,
            PortalCsatView {
                ticket_id: survey.ticket_id,
                ticket_number: ticket.number.0,
                ticket_subject: ticket.title,
                status: if survey.responded_at.is_some() {
                    "responded".to_string()
                } else {
                    "valid".to_string()
                },
                expires_at: survey.token_expires_at,
            },
        ))
    })
    .await?;
    Ok(Json(view))
}

/// POST /api/portal/csat/{token} — the single-use consume + score record.
/// The consume UPDATE wins exactly once per token; the event (and the
/// audit row) ride the same transaction, so `csat.response_recorded`
/// never fires for a replayed or expired link.
#[utoipa::path(operation_id = "portal_csat_submit", post,
    path = "/api/portal/csat/{token}", tag = "portal",
    security(("bearer" = [])), params(("token" = String, Path)),
    request_body = PortalCsatSubmit,
    responses((status = 200, body = PortalCsatView), (status = 404)))]
pub async fn csat_submit(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(token): Path<String>,
    Json(req): Json<PortalCsatSubmit>,
) -> ApiResult<Json<PortalCsatView>> {
    let authed = portal_authed(&extensions)?;
    let org_id = authed.user.org_id;
    let client_id = authed.user.client_id;
    let portal_user_id = authed.user.id;
    let role = authed.user.role;
    if !(1..=5).contains(&req.score) {
        return Err(ApiError::Validation("score must be 1-5".into()));
    }
    let comment = req
        .comment
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(|c| c.to_string());
    let hash = csat_token_hash(&token);

    let view = org_tx::with_org_tx(&state, org_id, portal_user_id, |mut ctx| async move {
        let attempt =
            core_db::csat::consume(&mut *ctx.tx, &hash, org_id, client_id, chrono::Utc::now())
                .await?
                .ok_or(ApiError::NotFound)?;
        let ticket_id = core_db::csat::record_response(
            &mut *ctx.tx,
            org_id,
            attempt.survey_id,
            req.score,
            comment.as_deref(),
        )
        .await?
        .ok_or(ApiError::NotFound)?;
        let assignee_id = core_db::csat::ticket_assignee(&mut *ctx.tx, org_id, ticket_id).await?;

        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: portal_actor(role, portal_user_id),
                action: "portal.csat_response".into(),
                entity_type: Some("csat_survey".into()),
                entity_id: Some(attempt.survey_id.to_string()),
                detail: serde_json::json!({
                    "ticket_id": ticket_id,
                    "client_id": client_id,
                    "score": req.score,
                }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;

        // Automation low-score triggers key on this event.
        ctx.emit(
            types::CSAT_RESPONSE_RECORDED,
            "csat_survey",
            Some(attempt.survey_id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::CsatResponseRecorded {
                ticket_id,
                client_id: Some(client_id),
                assignee_id: assignee_id.flatten(),
                score: req.score,
                occurred_at: chrono::Utc::now(),
            })
            .unwrap_or_default(),
        )
        .await?;

        let ticket = core_db::portal::get_client_ticket(&mut *ctx.tx, org_id, client_id, ticket_id)
            .await
            .map_err(|_| ApiError::NotFound)?;
        Ok((
            ctx,
            PortalCsatView {
                ticket_id,
                ticket_number: ticket.number.0,
                ticket_subject: ticket.title,
                status: "responded".to_string(),
                expires_at: attempt.token_expires_at,
            },
        ))
    })
    .await?;
    Ok(Json(view))
}

/// Client-facing view of one ticket: the staff label only when the org allows
/// it, otherwise nothing (the client falls back to the category word).
fn to_view(view: core_db::portal::ClientTicketView) -> PortalTicketView {
    PortalTicketView {
        status_id: view.ticket.status_id,
        status_label: view.status_client_visible.then_some(view.status_name),
        ticket: view.ticket,
    }
}
