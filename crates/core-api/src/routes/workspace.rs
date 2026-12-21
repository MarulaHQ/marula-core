//! The workspace bootstrap read model: one conditional GET for the shell.
//!
//! The web shell used to discover its own state through a fan of small reads
//! (`/me`, settings, board nav, groups, notification count, timer set, three
//! ticket counts) before the ledger's first row could arrive. This route is
//! that state in one body, keyed by the org's monotonic bootstrap revision so
//! a second load revalidates with `If-None-Match` and takes a `304`.
//!
//! The snapshot is caller-scoped (principal, user settings, unread count,
//! working timer), which is why the validator derives from the caller's id as
//! well as the org revision: a tag minted for one member must never answer
//! another member's conditional request from a shared cache.
//!
//! Non-purpose: custom fields do not live here — they belong to the page read
//! (`GET /api/v1/tickets?...`), not the shell.

use crate::auth::handlers::{role_keys, MeResponse};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::{
    extract::{Query, State},
    http::{header, Extensions, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use core_domain::entities::{BoardGroup, Principal, TimerSession};
use core_domain::policy::{Action, BoardOp, Module, Permission};
use core_domain::settings::SettingScope;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::board_access::BoardNavEntry;
use super::settings::{OrgProfileResponse, ValueView};

/// The caller's own identity, settings, and shell projections.
#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceBootstrapResponse {
    /// The org's monotonic bootstrap revision. Moves on any committed write
    /// in the org (outbox insert), so a client can key a cache and revalidate
    /// with `If-None-Match`.
    pub version: i64,
    pub principal: MeResponse,
    pub org: OrgProfileResponse,
    pub org_settings: Vec<ValueView>,
    pub user_settings: Vec<ValueView>,
    pub brand: WorkspaceBrand,
    pub boards: Vec<BoardNavEntry>,
    pub board_groups: Vec<BoardGroup>,
    pub staff: WorkspaceStaffDirectory,
    pub clients: WorkspaceClientDirectory,
    pub counters: WorkspaceCounters,
    pub working_timer: Vec<TimerSession>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceBrand {
    pub name: String,
    #[schema(nullable = true)]
    pub logo_url: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceStaffEntry {
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceStaffDirectory {
    pub items: Vec<WorkspaceStaffEntry>,
    /// True when the org has more active staff than one bounded page carries.
    pub truncated: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceClientEntry {
    pub id: Uuid,
    pub name: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceClientDirectory {
    pub items: Vec<WorkspaceClientEntry>,
    pub limit: i64,
    pub offset: i64,
    /// Pass back as `clients_offset` to read the next page; `null` at the end.
    #[schema(nullable = true)]
    pub next_offset: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WorkspaceCounters {
    /// Open + in-progress + waiting tickets the caller can see; `null` when the
    /// caller lacks ticket view permission (the badge stays hidden).
    #[schema(nullable = true)]
    pub open_tickets: Option<i64>,
    pub unread_notifications: i64,
}

#[derive(Debug, Deserialize, ToSchema, utoipa::IntoParams)]
pub struct WorkspaceBootstrapQuery {
    /// Client directory page size (1..=200, default 200).
    pub clients_limit: Option<i64>,
    /// Client directory offset (default 0).
    pub clients_offset: Option<i64>,
}

fn has_permission(principal: &Principal, perm: Permission) -> bool {
    crate::auth::middleware::require_permission(principal, perm).is_ok()
}

/// Percent-encodes every byte outside the unreserved set, so an arbitrary
/// role name (commas, quotes, colons) cannot split or break the validator.
fn encode_etag_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn apply_bootstrap_headers(
    headers: &mut axum::http::HeaderMap,
    etag: &str,
    events_cursor: Option<Uuid>,
) {
    if let Ok(value) = axum::http::HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, value);
    }
    if let Some(cursor) = events_cursor {
        if let Ok(value) = axum::http::HeaderValue::from_str(&cursor.to_string()) {
            headers.insert(header::HeaderName::from_static("x-events-cursor"), value);
        }
    }
    headers.insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-cache"),
    );
    // The body varies by caller (authorization) and by the compression
    // negotiation the outer layer applies.
    headers.insert(
        header::VARY,
        axum::http::HeaderValue::from_static("Authorization, Accept-Encoding"),
    );
}

fn not_modified(etag: &str, events_cursor: Option<Uuid>) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    apply_bootstrap_headers(response.headers_mut(), etag, events_cursor);
    response
}

/// GET /api/workspace/bootstrap — the shell's first-load snapshot.
///
/// Answers the full read model with a weak `ETag` keyed by the oracle-org
/// revision and caller id; `If-None-Match` against the current tag is a
/// bodyless `304`. `clients_offset` / `clients_limit` page the client
/// directory; the staff directory is bounded to the first 200 active names
/// and reports `truncated` rather than pretending the org ends there.
#[utoipa::path(operation_id = "workspace_bootstrap", get, path = "/api/workspace/bootstrap",
    tag = "workspace", security(("bearer" = [])), params(WorkspaceBootstrapQuery),
    responses((status = 200, body = WorkspaceBootstrapResponse,
               headers(("x-events-cursor" = String,
                        description = "Latest outbox event id at the snapshot; pass it as the first SSE stream's last_event_id to replay the gap after this snapshot"))),
              (status = 304, description = "not modified; the If-None-Match validator matched the current revision")))]
pub async fn bootstrap(
    State(state): State<AppState>,
    extensions: Extensions,
    headers: HeaderMap,
    Query(q): Query<WorkspaceBootstrapQuery>,
) -> ApiResult<Response> {
    let authed: crate::auth::AuthedUser = crate::auth::middleware::authed(&extensions)?;
    let principal = &authed.principal;
    let org_id = principal.user.org_id;
    let user_id = principal.user.id;
    let clients_limit = q
        .clients_limit
        .unwrap_or(core_db::workspace::CLIENT_DIRECTORY_LIMIT_DEFAULT)
        .clamp(1, core_db::workspace::CLIENT_DIRECTORY_LIMIT_MAX);
    let clients_offset = q.clients_offset.unwrap_or(0).max(0);

    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    // One committed state for the revision and every projection in the body.
    // Transaction control cannot be prepared (Postgres rejects PREPARE for
    // SET), so this stays a runtime statement rather than a checked macro.
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, user_id)
        .await
        .map_err(ApiError::from)?;

    let version = core_db::workspace::bootstrap_version(&mut tx, org_id).await?;
    // The body is caller-scoped: include the user, credential kind and
    // effective access in the opaque tag so two members (or two credentials
    // with different permissions) cannot revalidate each other's snapshot.
    let roles = role_keys(&principal.roles);
    let mut access_keys: Vec<String> = principal.permissions.iter().map(|p| p.key()).collect();
    access_keys.sort();
    let mut tag_roles = roles.clone();
    tag_roles.sort();
    let credential = if authed.via_api_key {
        "machine"
    } else {
        "user"
    };
    let caller_scope = format!(
        "{org_id}:{user_id}:{credential}:{}:{}:{clients_offset}:{clients_limit}",
        access_keys.join("+"),
        tag_roles.join("+")
    );
    let etag =
        crate::http_version::weak_etag("workspace", &encode_etag_component(&caller_scope), version);
    let events_cursor = core_db::workspace::latest_outbox_event_id(&mut tx, org_id).await?;
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok());
    if crate::http_version::etag_matches(if_none_match, &etag) {
        tx.commit().await.map_err(ApiError::from)?;
        return Ok(not_modified(&etag, events_cursor));
    }

    // Read the caller's profile from the snapshot transaction: a concurrent
    // profile patch commits its revision bump and name/timezone together, so
    // reading them here keeps the body consistent with the revision above
    // while the authenticated principal stays the authorization source.
    let fresh_user = core_db::users::get_user(&mut *tx, org_id, user_id).await?;
    let mcp_capabilities = core_db::agent_platform::list_capability_grants(&mut *tx, org_id)
        .await?
        .into_iter()
        .map(|row| row.capability)
        .collect();
    let me = MeResponse {
        user_id,
        org_id,
        email: fresh_user.email,
        display_name: fresh_user.display_name,
        timezone: fresh_user.timezone,
        permissions: principal.permissions.iter().map(|p| p.key()).collect(),
        subject: if authed.via_api_key { "agent" } else { "user" }.to_string(),
        mcp_capabilities,
        roles,
    };

    let org = core_db::orgs::get_org(&mut *tx, org_id).await?;
    let default_cost_rate_minor =
        core_db::cost_rates::org_default_cost_rate(&mut *tx, org_id).await?;
    let org_profile = OrgProfileResponse {
        id: org.id,
        name: org.name,
        slug: org.slug,
        ticket_prefix: org.ticket_prefix,
        base_currency: org.base_currency,
        default_cost_rate_minor: default_cost_rate_minor.map(i64::from),
    };

    let org_settings =
        super::settings::effective_values(&mut tx, org_id, SettingScope::Org, org_id).await?;
    let user_settings =
        super::settings::effective_values(&mut tx, org_id, SettingScope::User, user_id).await?;
    let brand = crate::email::resolve_brand(&mut tx, org_id).await?;

    let (boards, board_groups) = if has_permission(
        principal,
        super::board_access::org_permission_for(BoardOp::View),
    ) {
        let entries = core_db::boards::list_boards_annotated(&mut *tx, org_id, user_id).await?;
        let groups = core_db::boards::list_groups(&mut *tx, org_id).await?;
        let group_names: std::collections::HashMap<Uuid, String> =
            groups.iter().map(|g| (g.id, g.name.clone())).collect();
        let nav = entries
            .into_iter()
            .map(|e| BoardNavEntry {
                id: e.board.id,
                name: e.board.name,
                description: e.board.description,
                is_default: e.board.is_default,
                group_id: e.group_id,
                group_name: e.group_id.and_then(|gid| group_names.get(&gid).cloned()),
                favorite: e.favorite,
                my_role: e.my_role,
            })
            .collect();
        (nav, groups)
    } else {
        (Vec::new(), Vec::new())
    };

    let (staff_items, staff_truncated) = if super::org_users::can_read_directory(principal) {
        core_db::workspace::list_staff_names(&mut tx, org_id, core_db::workspace::STAFF_LIMIT)
            .await?
    } else {
        // Same manager+ gate as GET /org/users: a member without it gets an
        // empty directory, not the names they cannot open.
        (Vec::new(), false)
    };
    let visibility = core_db::tickets::ClientVisibility {
        user_id,
        is_admin: principal.is_owner_or_admin(),
    };
    let (client_items, next_offset) =
        if has_permission(principal, super::clients::client_view_permission()) {
            core_db::workspace::list_visible_client_page(
                &mut tx,
                org_id,
                visibility,
                clients_limit,
                clients_offset,
            )
            .await?
        } else {
            // Same gate as `GET /api/clients`: a caller without Clients:View
            // receives an empty directory rather than names they cannot open.
            (Vec::new(), None)
        };

    let open_tickets = if has_permission(
        principal,
        Permission::Matrix {
            module: Module::Tickets,
            action: Action::View,
        },
    ) {
        Some(core_db::workspace::open_ticket_count(&mut tx, org_id, visibility).await?)
    } else {
        None
    };
    let unread_notifications =
        core_db::notifications::unread_count(&mut *tx, org_id, user_id).await?;
    let working_timer = if has_permission(principal, super::timers::time_perm(Action::View)) {
        core_db::timers::recent_sessions(&mut *tx, user_id, 10).await?
    } else {
        Vec::new()
    };

    tx.commit().await.map_err(ApiError::from)?;

    let response = WorkspaceBootstrapResponse {
        version,
        principal: me,
        org: org_profile,
        org_settings,
        user_settings,
        brand: WorkspaceBrand {
            name: brand.brand_name,
            logo_url: brand.logo_url,
        },
        boards,
        board_groups,
        staff: WorkspaceStaffDirectory {
            items: staff_items
                .into_iter()
                .map(|row| WorkspaceStaffEntry {
                    id: row.id,
                    display_name: row.display_name,
                })
                .collect(),
            truncated: staff_truncated,
        },
        clients: WorkspaceClientDirectory {
            items: client_items
                .into_iter()
                .map(|row| WorkspaceClientEntry {
                    id: row.id,
                    name: row.name,
                })
                .collect(),
            limit: clients_limit,
            offset: clients_offset,
            next_offset,
        },
        counters: WorkspaceCounters {
            open_tickets,
            unread_notifications,
        },
        working_timer,
    };
    let mut response = Json(response).into_response();
    apply_bootstrap_headers(response.headers_mut(), &etag, events_cursor);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_etag_component_keeps_delimiters_and_quotes_out_of_the_validator() {
        let encoded = encode_etag_component("org:user:Support, Tier \"2\"");
        assert!(!encoded.contains(','));
        assert!(!encoded.contains('"'));
        assert!(!encoded.contains(':'));
        assert_eq!(encoded, "org%3Auser%3ASupport%2C%20Tier%20%222%22");
    }
}
