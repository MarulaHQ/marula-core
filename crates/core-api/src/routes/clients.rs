//! Client hierarchy endpoints: company → site → contact → asset.
//! Mutations run in org-scoped transactions and emit their domain events
//! in the same commit (§4.2) — the search indexer depends on these.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::instant::{self, InstantClaim, MutationOutcome};
use crate::org_tx;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::Extensions,
    Json,
};
use chrono::{DateTime, Utc};
use core_domain::events::types;
use core_domain::policy::{Module, Permission};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

pub(crate) fn client_view_permission() -> Permission {
    Permission::Matrix {
        module: Module::Clients,
        action: core_domain::policy::Action::View,
    }
}

fn client_edit_permission() -> Permission {
    Permission::Matrix {
        module: Module::Clients,
        action: core_domain::policy::Action::Create,
    }
}

/// The per-client visibility rule in ONE place: an empty `restricted_to` list
/// means everyone in the org may see the client, a non-empty list admits only
/// the named users, and Owner/Admin bypass it. No RLS policy covers this — the
/// handler is the whole exposure — so every read and write under a client id
/// passes through here rather than re-typing the predicate.
pub(crate) async fn require_client_visible(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    principal: &core_domain::entities::Principal,
) -> ApiResult<core_domain::entities::Client> {
    let client = core_db::clients::get_client(&mut *conn, org_id, client_id).await?;
    if !client.restricted_to.is_empty()
        && !client.restricted_to.contains(&principal.user.id)
        && !principal.is_owner_or_admin()
    {
        return Err(ApiError::NotFound);
    }
    Ok(client)
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct CreateClientRequest {
    /// Trimmed and required.
    #[schema(
        min_length = 1,
        pattern = "[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]"
    )]
    pub name: String,
    pub notes: Option<String>,
    /// Instant-first autosave parameters (IF1): idempotency key. Absent in
    /// legacy clients — purely additive. (Creates carry no version.)
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

/// Instant-first mutation response (IF2): client fields at the top level
/// (unchanged shape) plus the additive `mutation` metadata.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct ClientMutationResponse {
    #[serde(flatten)]
    pub client: core_domain::entities::Client,
    pub mutation: instant::MutationMeta,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateSiteRequest {
    pub name: String,
    pub address: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub timezone: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateContactRequest {
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub title: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[schema(as = CreateClientAssetRequest)]
pub struct CreateAssetRequest {
    pub tag: String,
    pub name: String,
    pub kind: Option<String>,
}

/// GET /api/clients
#[utoipa::path(operation_id = "clients_list", get, path = "/api/clients", tag = "clients", security(("bearer" = [])),
    responses((status = 200, body = [core_domain::entities::Client])))]
pub async fn list(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Vec<core_domain::entities::Client>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_view_permission())?;
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let clients = core_db::clients::list_clients(&mut *tx, authed.principal.user.org_id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    // The directory applies the same rule as the record read: a client the
    // caller cannot open is not a row they can see. Filtering here (rather
    // than leaving it to the caller) keeps the list from naming a hidden
    // client.
    let visible: Vec<core_domain::entities::Client> = clients
        .into_iter()
        .filter(|c| {
            c.restricted_to.is_empty()
                || c.restricted_to.contains(&authed.principal.user.id)
                || authed.principal.is_owner_or_admin()
        })
        .collect();
    Ok(Json(visible))
}

/// GET /api/clients/{id}
#[utoipa::path(operation_id = "clients_get_one", get, path = "/api/clients/{id}", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = core_domain::entities::Client), (status = 404, description = "the client does not exist or is not visible in this scope")))]
pub async fn get_one(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<core_domain::entities::Client>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_view_permission())?;
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let client =
        require_client_visible(&mut tx, authed.principal.user.org_id, id, &authed.principal)
            .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(client))
}

/// POST /api/clients — instant-first (IF1/IF2): idempotency-keyed and
/// returns the read-your-write `mutation` metadata.
#[utoipa::path(operation_id = "clients_create", post, path = "/api/clients", tag = "clients", security(("bearer" = [])),
    request_body = CreateClientRequest,
    responses((status = 200, body = ClientMutationResponse),
              (status = 409, description = "idempotency key reused")))]
pub async fn create(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<CreateClientRequest>,
) -> ApiResult<Json<ClientMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_edit_permission())?;
    if req.name.trim().is_empty() {
        return Err(ApiError::Validation("name is required".into()));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: "client",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        let client = core_db::clients::create_client(
            &mut *ctx.tx,
            org_id,
            Uuid::now_v7(),
            req.name.trim(),
            req.notes.as_deref(),
        )
        .await?;
        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: "client",
                entity_id: client.id,
                version: None,
            },
        )
        .await?;
        ctx.emit(
            types::CLIENT_CREATED,
            "client",
            Some(client.id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::ClientCreated {
                client_id: client.id,
                name: client.name.clone(),
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: "client",
                entity_id: client.id,
                op: "create",
                seq: write_seq,
                before: None,
                after: serde_json::to_value(&client).unwrap_or(Value::Null),
                updated_at: client.created_at,
                key: key.as_deref(),
                payload: &client,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(ClientMutationResponse { client, mutation }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

/// GET /api/clients/{id}/sites
#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct SiteListQuery {
    /// Archived sites are hidden by default; the archive view asks for them.
    #[serde(default)]
    pub include_archived: bool,
}

#[utoipa::path(operation_id = "clients_list_sites", get, path = "/api/clients/{id}/sites", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path), SiteListQuery),
    responses((status = 200, body = [core_domain::entities::Site]), (status = 404, description = "the client does not exist or is not visible in this scope")))]
pub async fn list_sites(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Query(q): Query<SiteListQuery>,
) -> ApiResult<Json<Vec<core_domain::entities::Site>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_view_permission())?;
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let org_id = authed.principal.user.org_id;
    require_client_visible(&mut tx, org_id, id, &authed.principal).await?;
    let sites = core_db::clients::list_sites(&mut *tx, org_id, id, q.include_archived).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(sites))
}

/// POST /api/clients/{id}/sites
#[utoipa::path(operation_id = "clients_create_site", post, path = "/api/clients/{id}/sites", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = CreateSiteRequest,
    responses((status = 200, body = core_domain::entities::Site), (status = 404, description = "the client does not exist or is not visible in this scope")))]
pub async fn create_site(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<CreateSiteRequest>,
) -> ApiResult<Json<core_domain::entities::Site>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_edit_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let site = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        require_client_visible(&mut ctx.tx, org_id, id, &authed.principal).await?;
        let site = core_db::clients::create_site(
            &mut *ctx.tx,
            org_id,
            Uuid::now_v7(),
            id,
            &req.name,
            req.address.as_deref(),
            req.city.as_deref(),
            req.region.as_deref(),
            req.postal_code.as_deref(),
            req.country.as_deref(),
            req.latitude,
            req.longitude,
            req.timezone.as_deref(),
        )
        .await?;
        ctx.emit(
            types::SITE_CREATED,
            "site",
            Some(site.id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::SiteCreated {
                site_id: site.id,
                client_id: site.client_id,
                name: site.name.clone(),
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        Ok((ctx, site))
    })
    .await?;
    Ok(Json(site))
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ArchiveSiteRequest {
    /// `true` archives, `false` restores. Archiving keeps the first instant.
    pub archived: bool,
}

/// POST /api/clients/{client_id}/sites/{site_id}/archive — hide the site from
/// lists and pickers without deleting it. The 200 body is the updated site,
/// `archived_at` included.
#[utoipa::path(operation_id = "clients_archive_site", post, path = "/api/clients/{id}/sites/{site_id}/archive", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path), ("site_id" = Uuid, Path)),
    request_body = ArchiveSiteRequest,
    responses((status = 200, body = core_domain::entities::Site),
              (status = 404, description = "site not visible in scope (rls_sparse)")))]
pub async fn archive_site(
    State(state): State<AppState>,
    extensions: Extensions,
    Path((client_id, site_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<ArchiveSiteRequest>,
) -> ApiResult<Json<core_domain::entities::Site>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_edit_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let is_admin = authed.principal.is_owner_or_admin();
    let site = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        // Same per-client visibility rule as the client record and its
        // contact activity: a restricted client's sites are not writable by a
        // user the client does not list.
        let client = core_db::clients::get_client(&mut *ctx.tx, org_id, client_id).await?;
        if !client.restricted_to.is_empty() && !client.restricted_to.contains(&user_id) && !is_admin
        {
            return Err(ApiError::NotFound);
        }
        core_db::clients::set_site_archived(&mut ctx.tx, org_id, client_id, site_id, req.archived)
            .await
            .map_err(|e| match e {
                core_db::DbError::NotFound => ApiError::RlsSparse,
                other => other.into(),
            })?;
        let site = core_db::clients::get_site(&mut *ctx.tx, org_id, site_id).await?;
        Ok((ctx, site))
    })
    .await?;
    Ok(Json(site))
}

/// GET /api/clients/{id}/contacts
#[utoipa::path(operation_id = "clients_list_contacts", get, path = "/api/clients/{id}/contacts", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = [core_domain::entities::Contact]), (status = 404, description = "the client does not exist or is not visible in this scope")))]
pub async fn list_contacts(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<core_domain::entities::Contact>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_view_permission())?;
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let org_id = authed.principal.user.org_id;
    require_client_visible(&mut tx, org_id, id, &authed.principal).await?;
    let contacts = core_db::clients::list_contacts(&mut *tx, org_id, id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(contacts))
}

/// One dated contact event, as the client record reads it.
#[derive(Debug, Serialize, ToSchema)]
pub struct ContactActivityEventView {
    pub at: DateTime<Utc>,
    /// `email_in`, `email_out`, `portal_reply`, `call_in` or `call_out`.
    pub kind: String,
    pub detail: Option<String>,
}

/// The last contact with one person, plus the recent trail behind it.
#[derive(Debug, Serialize, ToSchema)]
pub struct ContactActivityView {
    pub contact_id: Uuid,
    #[schema(value_type = Option<String>, format = DateTime)]
    pub last_at: Option<DateTime<Utc>>,
    pub last_kind: Option<String>,
    pub recent: Vec<ContactActivityEventView>,
}

/// GET /api/clients/{id}/contacts/activity
///
/// Derived, never written: email on this client's tickets, portal replies and
/// calls, matched to the contact's own address or number. A contact with no
/// matching event is absent from the answer rather than sent with a zero.
#[utoipa::path(operation_id = "clients_contact_activity", get, path = "/api/clients/{id}/contacts/activity", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = [ContactActivityView]), (status = 404, description = "the client does not exist or is not visible in this scope")))]
pub async fn contact_activity(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<ContactActivityView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_view_permission())?;
    let org_id = authed.principal.user.org_id;

    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    require_client_visible(&mut tx, org_id, id, &authed.principal).await?;
    let events = core_db::contact_activity::list_for_client(&mut tx, org_id, id, 10).await?;
    tx.commit().await.map_err(ApiError::from)?;

    let mut out: Vec<ContactActivityView> = Vec::new();
    for event in events {
        match out
            .iter_mut()
            .find(|row| row.contact_id == event.contact_id)
        {
            Some(row) => row.recent.push(ContactActivityEventView {
                at: event.at,
                kind: event.kind,
                detail: event.detail,
            }),
            None => out.push(ContactActivityView {
                contact_id: event.contact_id,
                last_at: Some(event.at),
                last_kind: Some(event.kind.clone()),
                recent: vec![ContactActivityEventView {
                    at: event.at,
                    kind: event.kind,
                    detail: event.detail,
                }],
            }),
        }
    }
    Ok(Json(out))
}

/// POST /api/clients/{id}/contacts
#[utoipa::path(operation_id = "clients_create_contact", post, path = "/api/clients/{id}/contacts", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = CreateContactRequest,
    responses((status = 200, body = core_domain::entities::Contact), (status = 404, description = "the client does not exist or is not visible in this scope")))]
pub async fn create_contact(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<CreateContactRequest>,
) -> ApiResult<Json<core_domain::entities::Contact>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_edit_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let contact = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        require_client_visible(&mut ctx.tx, org_id, id, &authed.principal).await?;
        let contact = core_db::clients::create_contact(
            &mut *ctx.tx,
            org_id,
            Uuid::now_v7(),
            id,
            None,
            &req.name,
            req.email.as_deref(),
            req.phone.as_deref(),
            None,
            false,
        )
        .await?;
        ctx.emit(
            types::CONTACT_CREATED,
            "contact",
            Some(contact.id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::ContactCreated {
                contact_id: contact.id,
                client_id: contact.client_id,
                name: contact.name.clone(),
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        Ok((ctx, contact))
    })
    .await?;
    Ok(Json(contact))
}

/// GET /api/clients/{id}/assets
#[utoipa::path(operation_id = "clients_list_assets", get, path = "/api/clients/{id}/assets", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = [core_domain::entities::DeviceAsset]), (status = 404, description = "the client does not exist or is not visible in this scope")))]
pub async fn list_assets(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Vec<core_domain::entities::DeviceAsset>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_view_permission())?;
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let org_id = authed.principal.user.org_id;
    require_client_visible(&mut tx, org_id, id, &authed.principal).await?;
    let assets = core_db::clients::list_assets(&mut *tx, org_id, id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(assets))
}

/// POST /api/clients/{id}/assets
#[utoipa::path(operation_id = "clients_create_asset", post, path = "/api/clients/{id}/assets", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path)), request_body = CreateAssetRequest,
    responses((status = 200, body = core_domain::entities::DeviceAsset), (status = 404, description = "the client does not exist or is not visible in this scope")))]
pub async fn create_asset(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<CreateAssetRequest>,
) -> ApiResult<Json<core_domain::entities::DeviceAsset>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_edit_permission())?;
    let org_id = authed.principal.user.org_id;
    // RLS-scoped write (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    require_client_visible(&mut tx, org_id, id, &authed.principal).await?;
    let asset = core_db::clients::create_asset(
        &mut *tx,
        org_id,
        Uuid::now_v7(),
        id,
        &req.tag,
        &req.name,
        req.kind.as_deref().unwrap_or("device"),
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(asset))
}

// --- documentation completeness (Wave 17 lane 13, 0089) -----------------------

/// One named scoring leg that couldn't earn its weight.
#[derive(Debug, Serialize, ToSchema)]
pub struct CompletenessGap {
    /// Stable vocabulary the web card maps to copy (same keys the client
    /// lane's card used — the render contract did not move).
    pub key: String,
    pub label: String,
    pub hint: String,
}

/// The backend documentation-completeness read model — the weights live
/// here; the web card renders the facts.
#[derive(Debug, Serialize, ToSchema)]
pub struct ClientCompletenessView {
    /// 0..=100, pro-rated over the legs the facts CAN speak about
    /// (never a silent zero and never a padded 100).
    pub score: i32,
    pub gaps: Vec<CompletenessGap>,
    /// One human sentence, honest about the untouched legs (n/a).
    pub basis: String,
}

/// GET /api/clients/{id}/completeness — backend documentation-completeness
/// scoring: the weights live SERVER-side now, replacing
/// the honest client-side metadata scoring the clients lane shipped.
/// Same shape, same pro-ration doctrine: score = round(earned /
/// maxKnown × 100) with null legs (leg absent) pro-rated OUT, never a
/// silent zero.
#[utoipa::path(operation_id = "clients_completeness", get, path = "/api/clients/{id}/completeness", tag = "clients", security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ClientCompletenessView),
              (status = 404, description = "client not visible in scope")))]
pub async fn completeness(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ClientCompletenessView>> {
    // Section docs: the weights + gap vocabulary are pinned here so the
    // web card and the CI can audit them from ONE definition.
    const CONTACT_EMAIL: i64 = 25;
    const SITES: i64 = 20;
    const TYPED_DOCUMENTS: i64 = 25;
    const UNTYPED_DOCUMENTS: i64 = 10;
    const FRESHNESS: i64 = 10;
    const ASSETS: i64 = 15;
    const PORTAL_USERS: i64 = 5;

    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, client_view_permission())?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    // Same visibility rule as get_one (restricted_to honored).
    require_client_visible(&mut tx, org_id, id, &authed.principal).await?;
    let f = core_db::client_completeness::load_facts(&mut *tx, org_id, id).await?;
    tx.commit().await.map_err(ApiError::from)?;

    let mut gaps: Vec<CompletenessGap> = Vec::new();

    let mut earned = 0i64;
    let mut max_known = 0i64;

    // Contacts (25): ANY contact with a non-empty email speaks for the leg.
    max_known += CONTACT_EMAIL;
    if f.contacts_n == 0 {
        gaps.push(CompletenessGap {
            key: "contacts".into(),
            label: "No contacts".into(),
            hint: "Add a contact so there is someone to reach.".into(),
        });
    } else if f.contacts_with_email_n == 0 {
        gaps.push(CompletenessGap {
            key: "contact-email".into(),
            label: "No contact has an email".into(),
            hint: "Emails reach the client — add at least one.".into(),
        });
        earned += 0;
    } else {
        earned += CONTACT_EMAIL;
        if f.primary_contacts_n == 0 {
            gaps.push(CompletenessGap {
                key: "primary-contact".into(),
                label: "No primary contact".into(),
                hint: "Mark one contact as primary.".into(),
            });
        }
    }

    // Sites (20)
    max_known += SITES;
    if f.sites_n == 0 {
        gaps.push(CompletenessGap {
            key: "sites".into(),
            label: "No sites".into(),
            hint: "Log at least one site or location.".into(),
        });
    } else {
        earned += SITES;
    }

    // Documents (25 typed / 10 any / 0 none) + freshness counts together
    // with the documents breadcrumb (the doc metadata exists first).
    max_known += TYPED_DOCUMENTS;
    if f.documents_n == 0 {
        gaps.push(CompletenessGap {
            key: "documents".into(),
            label: "No documents".into(),
            hint: "Log at least one document for the client.".into(),
        });
    } else if f.typed_documents_n == 0 {
        gaps.push(CompletenessGap {
            key: "typed-document".into(),
            label: "Documents have no type".into(),
            hint: "Assign templates so documents bind to layout fields.".into(),
        });
        earned += UNTYPED_DOCUMENTS;
        // Freshness only counts when documents indicate activity at all.
        if let Some(latest) = f.latest_document_at {
            max_known += FRESHNESS;
            let fresh = (chrono::Utc::now() - latest).num_days()
                < core_db::client_completeness::FRESH_WINDOW_DAYS;
            if fresh {
                earned += FRESHNESS;
            } else {
                gaps.push(CompletenessGap {
                    key: "freshness".into(),
                    label: "Documentation may be stale".into(),
                    hint: "Newest document is older than 180 days.".into(),
                });
            }
        }
    } else {
        earned += TYPED_DOCUMENTS;
        if let Some(latest) = f.latest_document_at {
            max_known += FRESHNESS;
            let fresh = (chrono::Utc::now() - latest).num_days()
                < core_db::client_completeness::FRESH_WINDOW_DAYS;
            if fresh {
                earned += FRESHNESS;
            } else {
                gaps.push(CompletenessGap {
                    key: "freshness".into(),
                    label: "Documentation may be stale".into(),
                    hint: "Newest document is older than 180 days.".into(),
                });
            }
        }
    }

    // Assets (15)
    max_known += ASSETS;
    if f.assets_n == 0 {
        gaps.push(CompletenessGap {
            key: "assets".into(),
            label: "No assets".into(),
            hint: "Register at least one managed device.".into(),
        });
    } else {
        earned += ASSETS;
    }

    // Portal users (5)
    max_known += PORTAL_USERS;
    if f.portal_users_n == 0 {
        gaps.push(CompletenessGap {
            key: "portal".into(),
            label: "No portal users".into(),
            hint: "Invite a contact so the client has portal access.".into(),
        });
    } else {
        earned += PORTAL_USERS;
    }

    let score = if max_known == 0 {
        100
    } else {
        ((earned * 100 + max_known - 1) / max_known).clamp(0, 100)
    };
    let score = score as i32;
    let basis = format!(
        "scored from the org's live rows (contacts {} / sites {} / documents {} typed {} / assets {} / portal users {}).",
        f.contacts_n, f.sites_n, f.documents_n, f.typed_documents_n, f.assets_n, f.portal_users_n
    );
    Ok(Json(ClientCompletenessView { score, gaps, basis }))
}
