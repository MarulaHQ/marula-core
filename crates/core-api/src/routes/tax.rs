//! Tax foundation HTTP surface (issue #426).
//!
//! Every handler is permission-gated (`tax:read` or `tax:manage`), org-scoped
//! from the authenticated principal, audited and evented on writes. Raw tax
//! IDs and certificate numbers are masked for read-only callers and never
//! included in audit/event payloads or error messages.

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::instant::{
    self, ClaimSpec, InstantClaim, MutationOutcome, MutationParams, RecordSpec, SeqSpec,
};
use crate::org_tx::{self, OrgTx};
use crate::state::AppState;
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, Extensions, HeaderMap, StatusCode},
    response::Response,
    Json,
};
use chrono::{DateTime, Utc};
use core_db::tax::{
    self as db, ClientProfileInput, NewExemption, NewNexus, NewRegistration, NewTaxCode,
    VendorProfileInput,
};
use core_domain::entities::{Actor, AuditEvent};
use core_domain::events::types;
use core_domain::policy::Permission;
use core_domain::tax::{
    self as domain, starter_codes, starter_releases, TaxAssessment, TaxCodeRef, TaxCustomerProfile,
    TaxDocumentKind, TaxIdType, TaxLocation, TaxPricingBehavior, TaxRequest, TaxRequestLine,
    TaxRoundingPolicy, TaxRule, TaxTableSnapshot, TaxTreatment,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use utoipa::ToSchema;
use uuid::Uuid;

fn can_manage(permissions: &[Permission]) -> bool {
    core_domain::policy::check(permissions, Permission::ManageTax).is_allowed()
}

fn read_permission() -> Permission {
    Permission::ViewTax
}

fn manage_permission() -> Permission {
    Permission::ManageTax
}

fn bad_request(message: impl Into<String>) -> ApiError {
    ApiError::Validation(message.into())
}

fn mask_id(value: Option<&str>, manage: bool) -> Option<String> {
    let raw = value?;
    if manage {
        return Some(raw.to_string());
    }
    let suffix: String = raw
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Some(format!("••••{suffix}"))
}

fn mask_fields(mut value: Value, keys: &[&str]) -> Value {
    if let Some(obj) = value.as_object_mut() {
        for key in keys {
            if let Some(raw) = obj.get(*key).and_then(|v| v.as_str()) {
                obj.insert((*key).to_string(), json!(mask_id(Some(raw), false)));
            }
        }
    }
    value
}

fn masked_profile(value: Value, manage: bool) -> Value {
    if manage {
        return value;
    }
    mask_fields(value, &["tax_id_value", "tax_id_normalized"])
}

fn masked_exemption(value: Value) -> Value {
    mask_fields(value, &["certificate_number"])
}

#[allow(clippy::too_many_arguments)]
async fn finish_mutation(
    ctx: &mut OrgTx<'_>,
    entity: &str,
    entity_id: Uuid,
    op: &str,
    version: Option<i64>,
    before: Option<Value>,
    after: Value,
    updated_at: DateTime<Utc>,
    key: Option<&str>,
    data: Value,
) -> ApiResult<Value> {
    let seq = instant::entity_seq(
        ctx,
        SeqSpec {
            entity,
            entity_id,
            version,
        },
    )
    .await?;
    let meta = instant::record(
        ctx,
        RecordSpec {
            entity,
            entity_id,
            op,
            seq,
            before,
            after,
            updated_at,
            key,
            payload: &data,
            provenance: Default::default(),
        },
    )
    .await?;
    let mut response = data;
    if let Some(obj) = response.as_object_mut() {
        obj.insert(
            "mutation".into(),
            serde_json::to_value(meta).unwrap_or(Value::Null),
        );
    }
    Ok(response)
}

async fn write_audit(
    ctx: &mut OrgTx<'_>,
    action: &str,
    entity_type: &str,
    entity_id: impl Into<String>,
    detail: Value,
) -> ApiResult<()> {
    core_db::audit::insert(
        &mut *ctx.tx,
        &AuditEvent {
            id: Uuid::now_v7(),
            org_id: ctx.org_id,
            actor: Actor::Human(ctx.user_id),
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

fn emit_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

use core_domain::events::{
    TaxCodeChanged, TaxExemptionChanged, TaxProfileChanged, TaxReleaseChanged,
};

// --- org legal profile ------------------------------------------------------

/// Distinguishes an omitted field (`None`) from an explicit JSON `null`
/// (`Some(None)`), which standard `Option<Option<T>>` serde collapses.
fn deserialize_double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct UpdateOrgTaxProfileRequest {
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub legal_name: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub legal_address_line1: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub legal_address_line2: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub legal_city: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub legal_region: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub legal_postal_code: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub legal_country: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub tax_contact_email: Option<Option<String>>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[utoipa::path(operation_id = "tax_org_profile_get", get, path = "/api/v1/tax/org-profile", tag = "tax", security(("bearer" = [])), responses((status = 200, body = serde_json::Value)))]
pub async fn get_org_profile(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let row = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let row = db::get_org_tax_profile(&mut ctx.tx, org_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        Ok((ctx, row))
    })
    .await?;
    Ok(Json(serde_json::to_value(row).unwrap_or(Value::Null)))
}

#[utoipa::path(operation_id = "tax_org_profile_update", patch, path = "/api/v1/tax/org-profile", tag = "tax", security(("bearer" = [])), request_body = UpdateOrgTaxProfileRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn update_org_profile(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<UpdateOrgTaxProfileRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let legal_country = match &req.legal_country {
        Some(Some(c)) => {
            let normalized = c.trim().to_ascii_uppercase();
            if normalized.len() != 2 || !normalized.chars().all(|x| x.is_ascii_uppercase()) {
                return Err(bad_request("legal country must be a two-letter ISO code"));
            }
            Some(Some(normalized))
        }
        Some(None) => Some(None),
        None => None,
    };
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_org_profile",
                entity_id: Some(org_id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let before = db::get_org_tax_profile(&mut ctx.tx, org_id).await?;
        let resolve = |incoming: &Option<Option<String>>, current: &Option<String>| match incoming {
            Some(value) => value.clone(),
            None => current.clone(),
        };
        let legal_name = resolve(&req.legal_name, &before.legal_name);
        let line1 = resolve(&req.legal_address_line1, &before.legal_address_line1);
        let line2 = resolve(&req.legal_address_line2, &before.legal_address_line2);
        let city = resolve(&req.legal_city, &before.legal_city);
        let region = resolve(&req.legal_region, &before.legal_region);
        let postal = resolve(&req.legal_postal_code, &before.legal_postal_code);
        let country = match &legal_country {
            Some(value) => value.clone(),
            None => before.legal_country.clone(),
        };
        let email = resolve(&req.tax_contact_email, &before.tax_contact_email);
        let row = db::update_org_tax_profile(
            &mut ctx.tx,
            org_id,
            legal_name.as_deref(),
            line1.as_deref(),
            line2.as_deref(),
            city.as_deref(),
            region.as_deref(),
            postal.as_deref(),
            country.as_deref(),
            email.as_deref(),
        )
        .await?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_PROFILE_UPDATED,
            "tax_profile",
            Some(&org_id.to_string()),
            &emit_value(&TaxProfileChanged {
                profile_kind: "org_profile".into(),
                profile_id: org_id.to_string(),
                validation_status: None,
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.org_profile_updated",
            "tax_profile",
            org_id.to_string(),
            json!({ "legal_country": row.legal_country }),
        )
        .await?;
        let data = json!({ "profile": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_org_profile",
            org_id,
            "update",
            req.instant.version,
            Some(serde_json::to_value(&before).unwrap_or(Value::Null)),
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

// --- registrations & nexus --------------------------------------------------

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct RegistrationRequest {
    pub id: Option<Uuid>,
    pub kind: String,
    pub country: String,
    pub region: Option<String>,
    pub scheme: Option<String>,
    pub registration_number: String,
    pub effective_from: Option<chrono::NaiveDate>,
    pub effective_to: Option<chrono::NaiveDate>,
    #[serde(default = "default_active")]
    pub status: String,
    pub source: Option<String>,
    pub notes: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}
fn default_active() -> String {
    "active".into()
}

#[utoipa::path(operation_id = "tax_registrations_list", get, path = "/api/v1/tax/registrations", tag = "tax", security(("bearer" = [])), responses((status = 200, body = serde_json::Value)))]
pub async fn list_registrations(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let manage = can_manage(&authed.principal.permissions);
    let rows = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let rows = db::list_registrations(&mut ctx.tx, org_id).await?;
            Ok((ctx, rows))
        },
    )
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let value = serde_json::to_value(row).unwrap_or(Value::Null);
            if manage {
                value
            } else {
                mask_fields(value, &["registration_number"])
            }
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[utoipa::path(operation_id = "tax_registrations_upsert", post, path = "/api/v1/tax/registrations", tag = "tax", security(("bearer" = [])), request_body = RegistrationRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn upsert_registration(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<RegistrationRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let id = req.id.unwrap_or_else(Uuid::now_v7);
    let country = req.country.trim().to_ascii_uppercase();
    if country.len() != 2 {
        return Err(bad_request(
            "registration country must be a two-letter ISO code",
        ));
    }
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_registration",
                entity_id: req.id,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let before = if req.id.is_some() {
            db::get_registration(&mut ctx.tx, org_id, id)
                .await
                .ok()
                .map(|r| {
                    mask_fields(
                        serde_json::to_value(r).unwrap_or(Value::Null),
                        &["registration_number"],
                    )
                })
        } else {
            None
        };
        let row = db::upsert_registration(
            &mut ctx.tx,
            org_id,
            user_id,
            &NewRegistration {
                id: Some(id),
                kind: &req.kind,
                country: &country,
                region: req.region.as_deref(),
                scheme: req.scheme.as_deref(),
                registration_number: req.registration_number.trim(),
                effective_from: req.effective_from,
                effective_to: req.effective_to,
                status: &req.status,
                source: req.source.as_deref(),
                notes: req.notes.as_deref(),
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        let after_snapshot = mask_fields(after.clone(), &["registration_number"]);
        ctx.emit(
            types::TAX_PROFILE_UPDATED,
            "tax_profile",
            Some(&id.to_string()),
            &emit_value(&TaxProfileChanged {
                profile_kind: "registration".into(),
                profile_id: id.to_string(),
                validation_status: None,
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.registration_updated",
            "tax_registration",
            id.to_string(),
            json!({ "country": row.country, "kind": row.kind }),
        )
        .await?;
        let data = json!({ "profile": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_registration",
            id,
            if before.is_some() { "update" } else { "create" },
            req.instant.version,
            before,
            after_snapshot,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct NexusRequest {
    pub id: Option<Uuid>,
    pub kind: String,
    pub country: String,
    pub region: Option<String>,
    pub threshold_amount_minor: Option<i64>,
    pub threshold_currency: Option<String>,
    pub threshold_source: Option<String>,
    pub review_on: Option<chrono::NaiveDate>,
    pub next_review_on: Option<chrono::NaiveDate>,
    pub notes: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[utoipa::path(operation_id = "tax_nexus_list", get, path = "/api/v1/tax/nexus", tag = "tax", security(("bearer" = [])), responses((status = 200, body = serde_json::Value)))]
pub async fn list_nexus(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let rows = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let rows = db::list_nexus(&mut ctx.tx, org_id).await?;
            Ok((ctx, rows))
        },
    )
    .await?;
    Ok(Json(json!({ "items": rows })))
}

#[utoipa::path(operation_id = "tax_nexus_upsert", post, path = "/api/v1/tax/nexus", tag = "tax", security(("bearer" = [])), request_body = NexusRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn upsert_nexus(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<NexusRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let id = req.id.unwrap_or_else(Uuid::now_v7);
    let country = req.country.trim().to_ascii_uppercase();
    if country.len() != 2 {
        return Err(bad_request("nexus country must be a two-letter ISO code"));
    }
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_nexus",
                entity_id: req.id,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let row = db::upsert_nexus(
            &mut ctx.tx,
            org_id,
            user_id,
            &NewNexus {
                id: Some(id),
                kind: &req.kind,
                country: &country,
                region: req.region.as_deref(),
                threshold_amount_minor: req.threshold_amount_minor,
                threshold_currency: req.threshold_currency.as_deref(),
                threshold_source: req.threshold_source.as_deref(),
                review_on: req.review_on,
                next_review_on: req.next_review_on,
                notes: req.notes.as_deref(),
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_PROFILE_UPDATED,
            "tax_profile",
            Some(&id.to_string()),
            &emit_value(&TaxProfileChanged {
                profile_kind: "nexus".into(),
                profile_id: id.to_string(),
                validation_status: None,
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.nexus_updated",
            "tax_nexus",
            id.to_string(),
            json!({ "country": row.country, "kind": row.kind }),
        )
        .await?;
        let data = json!({ "nexus": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_nexus",
            id,
            if req.id.is_some() { "update" } else { "create" },
            req.instant.version,
            None,
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

// --- client / vendor profiles ----------------------------------------------

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ClientTaxProfileRequest {
    pub legal_name: Option<String>,
    pub address_line1: Option<String>,
    pub address_line2: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub tax_id_type: Option<String>,
    pub tax_id_value: Option<String>,
    pub default_tax_code_id: Option<Uuid>,
    pub notes: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[utoipa::path(operation_id = "tax_client_profile_get", get, path = "/api/v1/tax/clients/{client_id}/profile", tag = "tax", security(("bearer" = [])), params(("client_id" = Uuid, Path)), responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn get_client_profile(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(client_id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let manage = can_manage(&authed.principal.permissions);
    let row = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let row = db::get_client_profile(&mut ctx.tx, org_id, client_id).await?;
            Ok((ctx, row))
        },
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    let value = serde_json::to_value(row).unwrap_or(Value::Null);
    Ok(Json(json!({ "profile": masked_profile(value, manage) })))
}

#[utoipa::path(operation_id = "tax_client_profile_put", put, path = "/api/v1/tax/clients/{client_id}/profile", tag = "tax", security(("bearer" = [])), params(("client_id" = Uuid, Path)), request_body = ClientTaxProfileRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn put_client_profile(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(client_id): Path<Uuid>,
    Json(req): Json<ClientTaxProfileRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let manage = true;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "put_client_profile",
        "client_id": client_id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_client_profile",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        core_db::clients::get_client(&mut *ctx.tx, org_id, client_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let before = db::get_client_profile(&mut ctx.tx, org_id, client_id)
            .await?
            .map(|r| masked_profile(serde_json::to_value(r).unwrap_or(Value::Null), false));
        let validation = match (req.tax_id_type.as_deref(), req.tax_id_value.as_deref()) {
            (Some(kind), Some(value)) => {
                let kind = kind.parse::<TaxIdType>().map_err(ApiError::from)?;
                let country = req.country.as_deref().unwrap_or("");
                Some(domain::validate_tax_id(country, kind, value))
            }
            _ => None,
        };
        let status = validation
            .as_ref()
            .map(|v| if v.valid { "valid" } else { "invalid" });
        let normalized = validation.as_ref().and_then(|v| v.normalized.clone());
        let country_upper = req.country.as_ref().map(|c| c.trim().to_ascii_uppercase());
        let row = db::upsert_client_profile(
            &mut ctx.tx,
            org_id,
            client_id,
            user_id,
            &ClientProfileInput {
                legal_name: req.legal_name.as_deref(),
                address_line1: req.address_line1.as_deref(),
                address_line2: req.address_line2.as_deref(),
                city: req.city.as_deref(),
                region: req.region.as_deref(),
                postal_code: req.postal_code.as_deref(),
                country: country_upper.as_deref(),
                tax_id_type: req.tax_id_type.as_deref(),
                tax_id_value: req.tax_id_value.as_deref(),
                tax_id_normalized: normalized.as_deref(),
                tax_id_validation_status: status,
                tax_id_validation_source: validation.as_ref().map(|v| v.source.as_str()),
                default_tax_code_id: req.default_tax_code_id,
                notes: req.notes.as_deref(),
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = masked_profile(serde_json::to_value(&row).unwrap_or(Value::Null), manage);
        let after_snapshot = masked_profile(after.clone(), false);
        ctx.emit(
            types::TAX_PROFILE_UPDATED,
            "tax_profile",
            Some(&row.id.to_string()),
            &emit_value(&TaxProfileChanged {
                profile_kind: "client_profile".into(),
                profile_id: row.id.to_string(),
                validation_status: status.map(str::to_string),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.client_profile_updated",
            "tax_profile",
            row.id.to_string(),
            json!({ "client_id": client_id, "validation_status": status }),
        )
        .await?;
        let data = json!({ "profile": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_client_profile",
            row.id,
            if before.is_some() { "update" } else { "create" },
            req.instant.version,
            before,
            after_snapshot,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct VendorTaxProfileRequest {
    pub legal_name: Option<String>,
    pub address_line1: Option<String>,
    pub address_line2: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub tax_id_type: Option<String>,
    pub tax_id_value: Option<String>,
    pub default_tax_treatment: Option<String>,
    pub notes: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[utoipa::path(operation_id = "tax_vendor_profile_get", get, path = "/api/v1/tax/vendors/{vendor_id}/profile", tag = "tax", security(("bearer" = [])), params(("vendor_id" = Uuid, Path)), responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn get_vendor_profile(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(vendor_id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let manage = can_manage(&authed.principal.permissions);
    let row = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let row = db::get_vendor_profile(&mut ctx.tx, org_id, vendor_id).await?;
            Ok((ctx, row))
        },
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    Ok(Json(
        json!({ "profile": masked_profile(serde_json::to_value(row).unwrap_or(Value::Null), manage) }),
    ))
}

#[utoipa::path(operation_id = "tax_vendor_profile_put", put, path = "/api/v1/tax/vendors/{vendor_id}/profile", tag = "tax", security(("bearer" = [])), params(("vendor_id" = Uuid, Path)), request_body = VendorTaxProfileRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn put_vendor_profile(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(vendor_id): Path<Uuid>,
    Json(req): Json<VendorTaxProfileRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "put_vendor_profile",
        "vendor_id": vendor_id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_vendor_profile",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        core_db::purchasing::get_vendor(&mut *ctx.tx, org_id, vendor_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let before = db::get_vendor_profile(&mut ctx.tx, org_id, vendor_id)
            .await?
            .map(|r| masked_profile(serde_json::to_value(r).unwrap_or(Value::Null), false));
        let validation = match (req.tax_id_type.as_deref(), req.tax_id_value.as_deref()) {
            (Some(kind), Some(value)) => {
                let kind = kind.parse::<TaxIdType>().map_err(ApiError::from)?;
                Some(domain::validate_tax_id(
                    req.country.as_deref().unwrap_or(""),
                    kind,
                    value,
                ))
            }
            _ => None,
        };
        let status = validation
            .as_ref()
            .map(|v| if v.valid { "valid" } else { "invalid" });
        let normalized = validation.as_ref().and_then(|v| v.normalized.clone());
        let country_upper = req.country.as_ref().map(|c| c.trim().to_ascii_uppercase());
        let row = db::upsert_vendor_profile(
            &mut ctx.tx,
            org_id,
            vendor_id,
            user_id,
            &VendorProfileInput {
                legal_name: req.legal_name.as_deref(),
                address_line1: req.address_line1.as_deref(),
                address_line2: req.address_line2.as_deref(),
                city: req.city.as_deref(),
                region: req.region.as_deref(),
                postal_code: req.postal_code.as_deref(),
                country: country_upper.as_deref(),
                tax_id_type: req.tax_id_type.as_deref(),
                tax_id_value: req.tax_id_value.as_deref(),
                tax_id_normalized: normalized.as_deref(),
                tax_id_validation_status: status,
                tax_id_validation_source: validation.as_ref().map(|v| v.source.as_str()),
                default_tax_treatment: req.default_tax_treatment.as_deref(),
                notes: req.notes.as_deref(),
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        let after_snapshot = masked_profile(after.clone(), false);
        ctx.emit(
            types::TAX_PROFILE_UPDATED,
            "tax_profile",
            Some(&row.id.to_string()),
            &emit_value(&TaxProfileChanged {
                profile_kind: "vendor_profile".into(),
                profile_id: row.id.to_string(),
                validation_status: status.map(str::to_string),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.vendor_profile_updated",
            "tax_profile",
            row.id.to_string(),
            json!({ "vendor_id": vendor_id, "validation_status": status }),
        )
        .await?;
        let data = json!({ "profile": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_vendor_profile",
            row.id,
            if before.is_some() { "update" } else { "create" },
            req.instant.version,
            before,
            after_snapshot,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

// --- exemption certificates -------------------------------------------------

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct NewExemptionRequest {
    pub client_id: Uuid,
    pub jurisdiction_country: String,
    pub jurisdiction_region: Option<String>,
    pub scope: Option<String>,
    pub exemption_type: String,
    pub certificate_number: String,
    pub issued_on: Option<chrono::NaiveDate>,
    pub expires_on: Option<chrono::NaiveDate>,
    pub supersedes_id: Option<Uuid>,
    pub notes: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ExemptionActionRequest {
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct ExemptionListQuery {
    pub client_id: Option<Uuid>,
}

#[utoipa::path(operation_id = "tax_exemptions_list", get, path = "/api/v1/tax/exemptions", tag = "tax", security(("bearer" = [])), params(ExemptionListQuery), responses((status = 200, body = serde_json::Value)))]
pub async fn list_exemptions(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(query): Query<ExemptionListQuery>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let manage = can_manage(&authed.principal.permissions);
    let mut rows = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let rows = db::list_exemptions(&mut ctx.tx, org_id, query.client_id).await?;
            Ok((ctx, rows))
        },
    )
    .await?;
    let items: Vec<Value> = rows
        .drain(..)
        .map(|r| {
            let mut v = serde_json::to_value(r).unwrap_or(Value::Null);
            if !manage {
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("certificate_number".into(), json!("••••"));
                }
            }
            v
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[utoipa::path(operation_id = "tax_exemptions_create", post, path = "/api/v1/tax/exemptions", tag = "tax", security(("bearer" = [])), request_body = NewExemptionRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn create_exemption(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<NewExemptionRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let id = Uuid::now_v7();
    let country = req.jurisdiction_country.trim().to_ascii_uppercase();
    if country.len() != 2 {
        return Err(bad_request(
            "jurisdiction country must be a two-letter ISO code",
        ));
    }
    if !["resale", "nonprofit", "government", "other"].contains(&req.exemption_type.as_str()) {
        return Err(bad_request("invalid exemption type"));
    }
    if req.expires_on.is_some() && req.issued_on.is_some() && req.expires_on < req.issued_on {
        return Err(bad_request("expires_on cannot be before issued_on"));
    }
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_exemption",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        // Verify the client belongs to this org before the FK write.
        let _ = core_db::clients::get_client(&mut *ctx.tx, org_id, req.client_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if let Some(supersedes_id) = req.supersedes_id {
            let prior = db::get_exemption(&mut ctx.tx, org_id, supersedes_id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
            if prior.client_id != req.client_id {
                return Err(bad_request(
                    "supersedes_id must reference an exemption for the same client",
                ));
            }
        }
        let row = db::insert_exemption(
            &mut ctx.tx,
            org_id,
            user_id,
            &NewExemption {
                id,
                client_id: req.client_id,
                jurisdiction_country: &country,
                jurisdiction_region: req.jurisdiction_region.as_deref(),
                scope: req.scope.as_deref(),
                exemption_type: &req.exemption_type,
                certificate_number: req.certificate_number.trim(),
                issued_on: req.issued_on,
                expires_on: req.expires_on,
                supersedes_id: req.supersedes_id,
                notes: req.notes.as_deref(),
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        let after_snapshot = masked_exemption(after.clone());
        ctx.emit(
            types::TAX_EXEMPTION_CHANGED,
            "tax_exemption",
            Some(&id.to_string()),
            &emit_value(&TaxExemptionChanged {
                exemption_id: id,
                client_id: req.client_id,
                status: row.status.clone(),
                action: "created".into(),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.exemption_recorded",
            "tax_exemption",
            id.to_string(),
            json!({ "client_id": req.client_id, "status": row.status }),
        )
        .await?;
        let data = json!({ "exemption": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_exemption",
            id,
            "create",
            req.instant.version,
            None,
            after_snapshot,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_exemptions_verify", post, path = "/api/v1/tax/exemptions/{id}/verify", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = ExemptionActionRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn verify_exemption(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ExemptionActionRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "verify_exemption",
        "exemption_id": id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_exemption",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let before = db::get_exemption(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let row = db::verify_exemption(&mut ctx.tx, org_id, id, user_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        let after_snapshot = masked_exemption(after.clone());
        ctx.emit(
            types::TAX_EXEMPTION_CHANGED,
            "tax_exemption",
            Some(&id.to_string()),
            &emit_value(&TaxExemptionChanged {
                exemption_id: id,
                client_id: row.client_id,
                status: row.status.clone(),
                action: "verified".into(),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.exemption_verified",
            "tax_exemption",
            id.to_string(),
            json!({ "client_id": row.client_id }),
        )
        .await?;
        let data = json!({ "exemption": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_exemption",
            id,
            "verify",
            req.instant.version,
            Some(masked_exemption(
                serde_json::to_value(before).unwrap_or(Value::Null),
            )),
            after_snapshot,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_exemptions_void", post, path = "/api/v1/tax/exemptions/{id}/void", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = ExemptionActionRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn void_exemption(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ExemptionActionRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .ok_or_else(|| bad_request("void reason is required"))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "void_exemption",
        "exemption_id": id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let reason = reason.to_string();
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_exemption",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let before = db::get_exemption(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let row = db::void_exemption(&mut ctx.tx, org_id, id, user_id, &reason)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        let after_snapshot = masked_exemption(after.clone());
        ctx.emit(
            types::TAX_EXEMPTION_CHANGED,
            "tax_exemption",
            Some(&id.to_string()),
            &emit_value(&TaxExemptionChanged {
                exemption_id: id,
                client_id: row.client_id,
                status: row.status.clone(),
                action: "voided".into(),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.exemption_voided",
            "tax_exemption",
            id.to_string(),
            json!({ "client_id": row.client_id, "reason": reason }),
        )
        .await?;
        let data = json!({ "exemption": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_exemption",
            id,
            "void",
            req.instant.version,
            Some(masked_exemption(
                serde_json::to_value(before).unwrap_or(Value::Null),
            )),
            after_snapshot,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

fn clean_filename(raw: &str) -> String {
    let name = raw.rsplit(['/', '\\']).next().unwrap_or("certificate");
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    if name.trim().is_empty() {
        "certificate".into()
    } else {
        name.chars().take(200).collect()
    }
}

#[utoipa::path(operation_id = "tax_exemption_attachment_upload", post, path = "/api/v1/tax/exemptions/{id}/attachment", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body(content = Vec<u8>, content_type = "application/octet-stream"), responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn upload_exemption_attachment(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    if body.is_empty() {
        return Err(bad_request("attachment must not be empty"));
    }
    if body.len() as i64 > state.config.max_upload_bytes {
        return Err(bad_request("attachment exceeds the configured size cap"));
    }
    let filename = headers
        .get("x-filename")
        .and_then(|v| v.to_str().ok())
        .map(clean_filename)
        .ok_or_else(|| bad_request("x-filename header is required"))?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let verdict = crate::scan_gate::gate(&state, &body).await?;
    use sha2::Digest;
    let sha256_hex = hex::encode(sha2::Sha256::digest(&body));
    if verdict.is_rejected() {
        return Err(verdict.refusal(&sha256_hex, &filename));
    }
    let storage_key = core_store::attachment_key(org_id, &sha256_hex);
    state
        .store
        .put(&storage_key, &content_type, body.clone())
        .await
        .map_err(|e| match e {
            core_store::StoreError::NotFound(_) => ApiError::NotFound,
            other => ApiError::Internal(anyhow::anyhow!(other.to_string())),
        })?;
    let row = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let exemption = db::get_exemption(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if exemption.attachment_id.is_some() {
            return Err(ApiError::Conflict(
                "this exemption already has a certificate attachment".into(),
            ));
        }
        let admission = core_db::attachment_scans::admit(
            &mut ctx.tx,
            core_db::attachment_scans::NewScan {
                org_id,
                sha256: &sha256_hex,
                status: verdict.status,
                detail: verdict.detail.as_deref(),
                scanner: verdict.scanner,
                size_bytes: body.len() as i64,
                content_type: &content_type,
                filename: &filename,
                storage_key: &storage_key,
                ticket_id: None,
                uploaded_by_user_id: Some(user_id),
                uploaded_by_portal_user_id: None,
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if matches!(
            admission,
            core_db::attachment_scans::Admission::RefusedInfected(_)
        ) {
            return Err(ApiError::UploadQuarantined {
                sha256: sha256_hex.clone(),
                filename: filename.clone(),
                scanner: verdict.scanner.to_string(),
                detail: Some("this digest is already held as infected".into()),
            });
        }
        let att = db::insert_tax_attachment(
            &mut ctx.tx,
            org_id,
            id,
            user_id,
            &filename,
            &content_type,
            body.len() as i64,
            &sha256_hex,
            &storage_key,
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.exemption_attachment_uploaded",
            "tax_exemption",
            id.to_string(),
            json!({ "attachment_id": att.id, "filename": att.filename }),
        )
        .await?;
        Ok((ctx, att))
    })
    .await?;
    Ok(Json(json!({ "attachment": row })))
}

#[utoipa::path(operation_id = "tax_exemption_attachment_get", get, path = "/api/v1/tax/exemptions/{id}/attachment", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), responses((status = 200, description = "certificate bytes"), (status = 404, description = "not found")))]
pub async fn download_exemption_attachment(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Response> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let (att, scan) = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        let att = db::get_tax_attachment(&mut ctx.tx, org_id, id)
            .await?
            .ok_or(ApiError::NotFound)?;
        let scan = core_db::attachment_scans::get(&mut ctx.tx, org_id, &att.sha256).await?;
        Ok((ctx, (att, scan)))
    })
    .await?;
    if let Some(scan) = &scan {
        if scan.status == core_domain::entities::ScanStatus::Infected {
            return Err(ApiError::Conflict(
                "this certificate is held by the scan gate".into(),
            ));
        }
    } else if crate::routes::attachments::scanner_installed(&state) {
        return Err(ApiError::Conflict(
            "this certificate has no malware-scan verdict; re-upload it".into(),
        ));
    }
    let object = state
        .store
        .get(&att.storage_key)
        .await
        .map_err(|e| match e {
            core_store::StoreError::NotFound(_) => ApiError::NotFound,
            other => ApiError::Internal(anyhow::anyhow!(other.to_string())),
        })?;
    let mut stream = object.stream;
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(
            &chunk.map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?,
        );
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, att.content_type)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{}\"", att.filename.replace('"', "")),
        )
        .body(Body::from(bytes))
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))
}

// --- tax codes & mappings ---------------------------------------------------

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct TaxCodeRequest {
    pub id: Option<Uuid>,
    pub code: String,
    pub label: String,
    pub category: String,
    pub default_treatment: String,
    pub default_pricing_behavior: String,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct StarterCodeRequest {
    pub code: String,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct CodeMappingRequest {
    pub target_kind: String,
    pub target_key: String,
    pub external_code: String,
    pub external_label: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[utoipa::path(operation_id = "tax_codes_list", get, path = "/api/v1/tax/codes", tag = "tax", security(("bearer" = [])), responses((status = 200, body = serde_json::Value)))]
pub async fn list_tax_codes(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let rows = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let rows = db::list_tax_codes(&mut ctx.tx, org_id).await?;
            Ok((ctx, rows))
        },
    )
    .await?;
    Ok(Json(json!({ "items": rows })))
}

#[utoipa::path(operation_id = "tax_starter_codes_list", get, path = "/api/v1/tax/starter-codes", tag = "tax", security(("bearer" = [])), responses((status = 200, body = serde_json::Value)))]
pub async fn list_starter_codes(extensions: Extensions) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    Ok(Json(json!({ "items": starter_codes() })))
}

#[utoipa::path(operation_id = "tax_codes_upsert", post, path = "/api/v1/tax/codes", tag = "tax", security(("bearer" = [])), request_body = TaxCodeRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn upsert_tax_code(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<TaxCodeRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let treatment: TaxTreatment = req.default_treatment.parse().map_err(ApiError::from)?;
    let pricing: TaxPricingBehavior = req
        .default_pricing_behavior
        .parse()
        .map_err(ApiError::from)?;
    if req.code.trim().is_empty() || req.label.trim().is_empty() {
        return Err(bad_request("code and label are required"));
    }
    if !["goods", "services", "digital", "saas", "other"].contains(&req.category.as_str()) {
        return Err(bad_request("invalid tax code category"));
    }
    let id = req.id.unwrap_or_else(Uuid::now_v7);
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_code",
                entity_id: req.id,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let before = if req.id.is_some() {
            db::get_tax_code(&mut ctx.tx, org_id, id)
                .await
                .ok()
                .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
        } else {
            None
        };
        let row = db::upsert_tax_code(
            &mut ctx.tx,
            org_id,
            user_id,
            &NewTaxCode {
                id: Some(id),
                code: &req.code,
                label: req.label.trim(),
                category: &req.category,
                default_treatment: treatment.as_str(),
                default_pricing_behavior: pricing.as_str(),
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_CODE_CHANGED,
            "tax_code",
            Some(&id.to_string()),
            &emit_value(&TaxCodeChanged {
                tax_code_id: id,
                code: row.code.clone(),
                active: row.active,
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.code_updated",
            "tax_code",
            id.to_string(),
            json!({ "code": row.code, "active": row.active }),
        )
        .await?;
        let data = json!({ "tax_code": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_code",
            id,
            if before.is_some() { "update" } else { "create" },
            req.instant.version,
            before,
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_codes_from_starter", post, path = "/api/v1/tax/codes/from-starter", tag = "tax", security(("bearer" = [])), request_body = StarterCodeRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn copy_starter_code(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<StarterCodeRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let starter = starter_codes()
        .into_iter()
        .find(|c| c.code == req.code)
        .ok_or_else(|| bad_request("unknown starter tax code"))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let id = Uuid::now_v7();
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_code",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let row = db::upsert_tax_code(
            &mut ctx.tx,
            org_id,
            user_id,
            &NewTaxCode {
                id: Some(id),
                code: &starter.code,
                label: &starter.label,
                category: &starter.category,
                default_treatment: starter.default_treatment.as_str(),
                default_pricing_behavior: starter.default_pricing_behavior.as_str(),
            },
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_CODE_CHANGED,
            "tax_code",
            Some(&id.to_string()),
            &emit_value(&TaxCodeChanged {
                tax_code_id: id,
                code: row.code.clone(),
                active: row.active,
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.code_copied",
            "tax_code",
            id.to_string(),
            json!({ "code": row.code }),
        )
        .await?;
        let data = json!({ "tax_code": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_code",
            id,
            "create",
            req.instant.version,
            None,
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_codes_retire", post, path = "/api/v1/tax/codes/{id}/retire", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = ExemptionActionRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn retire_tax_code(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ExemptionActionRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_code",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let before = db::get_tax_code(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let row = db::retire_tax_code(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_CODE_CHANGED,
            "tax_code",
            Some(&id.to_string()),
            &emit_value(&TaxCodeChanged {
                tax_code_id: id,
                code: row.code.clone(),
                active: row.active,
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.code_retired",
            "tax_code",
            id.to_string(),
            json!({ "code": row.code }),
        )
        .await?;
        let data = json!({ "tax_code": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_code",
            id,
            "retire",
            req.instant.version,
            Some(serde_json::to_value(before).unwrap_or(Value::Null)),
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_code_mappings_list", get, path = "/api/v1/tax/codes/{id}/mappings", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn list_code_mappings(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let rows = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            db::get_tax_code(&mut ctx.tx, org_id, id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
            let rows = db::list_code_mappings(&mut ctx.tx, org_id, id).await?;
            Ok((ctx, rows))
        },
    )
    .await?;
    Ok(Json(json!({ "items": rows })))
}

#[utoipa::path(operation_id = "tax_code_mappings_put", put, path = "/api/v1/tax/codes/{id}/mappings", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = CodeMappingRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn put_code_mapping(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<CodeMappingRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    if !["provider", "accounting"].contains(&req.target_kind.as_str()) {
        return Err(bad_request("target_kind must be provider or accounting"));
    }
    if req.target_key.trim().is_empty() || req.external_code.trim().is_empty() {
        return Err(bad_request("target_key and external_code are required"));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "tax_code_mapping_put",
        "tax_code_id": id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_code_mapping",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let _ = db::get_tax_code(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let row = db::upsert_code_mapping(
            &mut ctx.tx,
            org_id,
            id,
            user_id,
            &req.target_kind,
            &req.target_key,
            &req.external_code,
            req.external_label.as_deref(),
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        write_audit(
            &mut ctx,
            "tax.code_mapping_updated",
            "tax_code_mapping",
            row.id.to_string(),
            json!({ "tax_code_id": id, "target_kind": row.target_kind }),
        )
        .await?;
        let data = json!({ "mapping": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_code_mapping",
            row.id,
            "upsert",
            req.instant.version,
            None,
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

// --- releases, rules and rates ----------------------------------------------

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ReleaseRequest {
    pub label: String,
    pub source_notes: Option<String>,
    #[serde(default = "default_true")]
    pub operator_verify_required: bool,
    pub rules: Vec<TaxRule>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct FromStarterRequest {
    pub starter_key: String,
    pub label: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

#[utoipa::path(operation_id = "tax_starter_releases_list", get, path = "/api/v1/tax/starter-releases", tag = "tax", security(("bearer" = [])), responses((status = 200, body = serde_json::Value)))]
pub async fn list_starter_releases(extensions: Extensions) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let items: Vec<Value> = starter_releases()
        .into_iter()
        .map(|r| {
            json!({
                "key": r.key,
                "label": r.label,
                "source_notes": r.source_notes,
                "content_hash": r.snapshot.content_hash,
                "rule_count": r.snapshot.rules.len(),
                "operator_verify_required": r.snapshot.operator_verify_required,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[utoipa::path(operation_id = "tax_releases_list", get, path = "/api/v1/tax/releases", tag = "tax", security(("bearer" = [])), responses((status = 200, body = serde_json::Value)))]
pub async fn list_releases(
    State(state): State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let (rows, settings) = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let rows = db::list_releases(&mut ctx.tx, org_id).await?;
            let settings = db::get_org_settings(&mut ctx.tx, org_id).await?;
            Ok((ctx, (rows, settings)))
        },
    )
    .await?;
    Ok(Json(
        json!({ "items": rows, "selected_release_id": settings.and_then(|s| s.selected_release_id) }),
    ))
}

#[utoipa::path(operation_id = "tax_release_get", get, path = "/api/v1/tax/releases/{id}", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn get_release(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let (release, rules, rates) = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let release = db::get_release(&mut ctx.tx, org_id, id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
            let rules = db::list_release_rules(&mut ctx.tx, org_id, id).await?;
            let rates = db::list_release_rates(&mut ctx.tx, org_id, id).await?;
            Ok((ctx, (release, rules, rates)))
        },
    )
    .await?;
    Ok(Json(
        json!({ "release": release, "rules": rules, "rates": rates }),
    ))
}

#[utoipa::path(operation_id = "tax_release_create", post, path = "/api/v1/tax/releases", tag = "tax", security(("bearer" = [])), request_body = ReleaseRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn create_release(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<ReleaseRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    if req.label.trim().is_empty() {
        return Err(bad_request("release label is required"));
    }
    if req.rules.len() > 5000 {
        return Err(bad_request("too many tax rules in one release"));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "create_release",
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let snapshot = TaxTableSnapshot {
        release_id: None,
        label: req.label.trim().to_string(),
        content_hash: String::new(),
        rules: req.rules.clone(),
        operator_verify_required: req.operator_verify_required,
        source_notes: req.source_notes.clone(),
    };
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_release",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        validate_release_rules(&snapshot)?;
        let row = db::create_draft_release(
            &mut ctx.tx,
            org_id,
            user_id,
            &snapshot.label,
            snapshot.source_notes.as_deref(),
            None,
            None,
            &snapshot,
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        write_audit(
            &mut ctx,
            "tax.release_drafted",
            "tax_release",
            row.id.to_string(),
            json!({ "label": row.label }),
        )
        .await?;
        let data = json!({ "release": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_release",
            row.id,
            "create",
            req.instant.version,
            None,
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_release_update_draft", patch, path = "/api/v1/tax/releases/{id}", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = ReleaseRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn update_release_draft(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ReleaseRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    if req.label.trim().is_empty() {
        return Err(bad_request("release label is required"));
    }
    if req.rules.len() > 5000 {
        return Err(bad_request("too many tax rules in one release"));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "update_release_draft",
        "release_id": id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let snapshot = TaxTableSnapshot {
        release_id: Some(id),
        label: req.label.trim().to_string(),
        content_hash: String::new(),
        rules: req.rules.clone(),
        operator_verify_required: req.operator_verify_required,
        source_notes: req.source_notes.clone(),
    };
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_release",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let before = db::lock_release(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if before.status != "draft" {
            return Err(ApiError::Conflict(
                "published or retired tax releases are immutable; create a new draft release"
                    .into(),
            ));
        }
        validate_release_rules(&snapshot)?;
        let row = db::replace_draft_release(
            &mut ctx.tx,
            org_id,
            id,
            &snapshot.label,
            snapshot.source_notes.as_deref(),
            &snapshot,
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        write_audit(
            &mut ctx,
            "tax.release_draft_updated",
            "tax_release",
            id.to_string(),
            json!({ "label": row.label }),
        )
        .await?;
        let data = json!({ "release": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_release",
            id,
            "update",
            req.instant.version,
            Some(serde_json::to_value(before).unwrap_or(Value::Null)),
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_release_from_starter", post, path = "/api/v1/tax/releases/from-starter", tag = "tax", security(("bearer" = [])), request_body = FromStarterRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn copy_starter_release(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<FromStarterRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let starter = starter_releases()
        .into_iter()
        .find(|r| r.key == req.starter_key)
        .ok_or_else(|| bad_request("unknown starter release"))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "copy_starter_release",
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let label = req
        .label
        .clone()
        .unwrap_or_else(|| format!("{} (copy)", starter.label));
    let snapshot = starter.snapshot.clone();
    let starter_key = starter.key;
    let source_notes = starter.source_notes;
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_release",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let row = db::create_draft_release(
            &mut ctx.tx,
            org_id,
            user_id,
            &label,
            Some(source_notes),
            Some(starter_key),
            None,
            &snapshot,
        )
        .await
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        write_audit(
            &mut ctx,
            "tax.release_copied",
            "tax_release",
            row.id.to_string(),
            json!({ "starter_key": starter_key, "label": row.label }),
        )
        .await?;
        let data = json!({ "release": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_release",
            row.id,
            "create",
            req.instant.version,
            None,
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_release_publish", post, path = "/api/v1/tax/releases/{id}/publish", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = ExemptionActionRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn publish_release(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ExemptionActionRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "publish_release",
        "release_id": id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_release",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let before = db::lock_release(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if before.status != "draft" {
            return Err(ApiError::Conflict(
                "only a draft release can be published".into(),
            ));
        }
        let snapshot = db::load_release_snapshot(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        validate_release_rules(&snapshot)?;
        let hash = domain::release_content_hash(&snapshot.rules);
        let row = db::publish_release(&mut ctx.tx, org_id, id, &hash)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_RELEASE_CHANGED,
            "tax_release",
            Some(&id.to_string()),
            &emit_value(&TaxReleaseChanged {
                release_id: id,
                label: row.label.clone(),
                status: row.status.clone(),
                content_hash: row.content_hash.clone(),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.release_published",
            "tax_release",
            id.to_string(),
            json!({ "label": row.label, "content_hash": row.content_hash }),
        )
        .await?;
        let data = json!({ "release": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_release",
            id,
            "publish",
            req.instant.version,
            Some(serde_json::to_value(before).unwrap_or(Value::Null)),
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

fn intervals_overlap(
    a_from: Option<chrono::NaiveDate>,
    a_to: Option<chrono::NaiveDate>,
    b_from: Option<chrono::NaiveDate>,
    b_to: Option<chrono::NaiveDate>,
) -> bool {
    let from = match (a_from, b_from) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    };
    let to = match (a_to, b_to) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    };
    match (from, to) {
        (Some(f), Some(t)) => f <= t,
        _ => true,
    }
}

fn effective_intervals_overlap(a: &TaxRule, b: &TaxRule) -> bool {
    intervals_overlap(
        a.effective_from,
        a.effective_to,
        b.effective_from,
        b.effective_to,
    )
}

fn optional_selector_overlap(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.eq_ignore_ascii_case(y),
        _ => true,
    }
}

fn rules_overlap(a: &TaxRule, b: &TaxRule) -> bool {
    a.priority == b.priority
        && a.jurisdiction
            .country
            .eq_ignore_ascii_case(&b.jurisdiction.country)
        && optional_selector_overlap(
            a.jurisdiction.region.as_deref(),
            b.jurisdiction.region.as_deref(),
        )
        && optional_selector_overlap(
            a.jurisdiction.county.as_deref(),
            b.jurisdiction.county.as_deref(),
        )
        && optional_selector_overlap(
            a.jurisdiction.city.as_deref(),
            b.jurisdiction.city.as_deref(),
        )
        && optional_selector_overlap(
            a.jurisdiction.district.as_deref(),
            b.jurisdiction.district.as_deref(),
        )
        && (a.customer_type == b.customer_type
            || a.customer_type == core_domain::tax::CustomerType::Any
            || b.customer_type == core_domain::tax::CustomerType::Any)
        && (a.requested_treatment.is_none()
            || b.requested_treatment.is_none()
            || a.requested_treatment == b.requested_treatment)
        && optional_selector_overlap(a.code_category.as_deref(), b.code_category.as_deref())
        && effective_intervals_overlap(a, b)
}

fn validate_release_rules(snapshot: &TaxTableSnapshot) -> ApiResult<()> {
    // Reject equal-priority overlapping rules at publish time so the engine
    // never has to choose by insertion order.
    for (i, a) in snapshot.rules.iter().enumerate() {
        if a.rates.is_empty()
            && matches!(a.treatment, TaxTreatment::Standard | TaxTreatment::Reduced)
        {
            return Err(ApiError::Validation(format!("rule {} has no rates", a.id)));
        }
        for r in &a.rates {
            if r.rate_e8 < 0 || r.rate_e8 > 100_000_000 {
                return Err(ApiError::Validation(
                    "rate_e8 must be between 0 and 100000000".into(),
                ));
            }
            if r.rounding_policy == TaxRoundingPolicy::PerDocument {
                return Err(ApiError::Validation(format!(
                    "rule {} uses unsupported per_document rounding",
                    a.id
                )));
            }
            if r.rounding_policy == TaxRoundingPolicy::PerGroup
                && r.base_kind == core_domain::tax::TaxBaseKind::NetPlusPrior
            {
                return Err(ApiError::Validation(format!(
                    "rule {} cannot store per_group rounding on a net_plus_prior component",
                    a.id
                )));
            }
        }
        for (ri, r) in a.rates.iter().enumerate() {
            for prev in &a.rates[..ri] {
                if !intervals_overlap(
                    r.effective_from,
                    r.effective_to,
                    prev.effective_from,
                    prev.effective_to,
                ) {
                    continue;
                }
                if r.rounding_policy != prev.rounding_policy {
                    return Err(ApiError::Validation(format!(
                        "rule {} mixes component rounding policies on overlapping rates",
                        a.id
                    )));
                }
            }
        }
        for b in snapshot.rules.iter().skip(i + 1) {
            if rules_overlap(a, b) {
                return Err(ApiError::Validation(
                    "two tax rules overlap at the same priority".into(),
                ));
            }
        }
    }
    Ok(())
}

#[utoipa::path(operation_id = "tax_release_activate", post, path = "/api/v1/tax/releases/{id}/activate", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = ExemptionActionRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn activate_release(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ExemptionActionRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "activate_release",
        "release_id": id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_release",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        db::lock_release_selection(&mut ctx.tx, org_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let before = db::get_release(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if before.status != "published" {
            return Err(ApiError::Conflict(
                "only a published release can be activated".into(),
            ));
        }
        let row = db::activate_release(&mut ctx.tx, org_id, id, user_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_RELEASE_CHANGED,
            "tax_release",
            Some(&id.to_string()),
            &emit_value(&TaxReleaseChanged {
                release_id: id,
                label: before.label.clone(),
                status: "activated".into(),
                content_hash: before.content_hash.clone(),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.release_activated",
            "tax_release",
            id.to_string(),
            json!({ "label": before.label }),
        )
        .await?;
        let data = json!({ "settings": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_release",
            id,
            "activate",
            req.instant.version,
            Some(serde_json::to_value(before).unwrap_or(Value::Null)),
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_release_retire", post, path = "/api/v1/tax/releases/{id}/retire", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = ExemptionActionRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn retire_release(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ExemptionActionRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "retire_release",
        "release_id": id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_release",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        db::lock_release_selection(&mut ctx.tx, org_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let before = db::get_release(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if before.status != "published" {
            return Err(ApiError::Conflict(
                "only a published release can be retired".into(),
            ));
        }
        let settings = db::get_org_settings(&mut ctx.tx, org_id).await?;
        if settings.and_then(|s| s.selected_release_id) == Some(id) {
            return Err(ApiError::Conflict(
                "activate another published release before retiring the selected release".into(),
            ));
        }
        let row = db::retire_release(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_RELEASE_CHANGED,
            "tax_release",
            Some(&id.to_string()),
            &emit_value(&TaxReleaseChanged {
                release_id: id,
                label: row.label.clone(),
                status: row.status.clone(),
                content_hash: row.content_hash.clone(),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.release_retired",
            "tax_release",
            id.to_string(),
            json!({ "label": row.label }),
        )
        .await?;
        let data = json!({ "release": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_release",
            id,
            "retire",
            req.instant.version,
            Some(serde_json::to_value(before).unwrap_or(Value::Null)),
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

#[utoipa::path(operation_id = "tax_release_deactivate", post, path = "/api/v1/tax/releases/{id}/deactivate", tag = "tax", security(("bearer" = [])), params(("id" = Uuid, Path)), request_body = ExemptionActionRequest, responses((status = 200, body = serde_json::Value), (status = 404, description = "not found")))]
pub async fn deactivate_release(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ExemptionActionRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, manage_permission())?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let key = req.instant.idempotency_key.clone();
    let fingerprint = json!({
        "operation": "deactivate_release",
        "release_id": id,
        "request": serde_json::to_value(&req).unwrap_or(Value::Null),
    });
    let response = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            ClaimSpec {
                entity: "tax_release",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((
                ctx,
                MutationOutcome::<Value>::Replayed(stored).into_response()?,
            ));
        }
        let release = db::get_release(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let before = db::get_org_settings(&mut ctx.tx, org_id).await?;
        let row = db::deactivate_release(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let after = serde_json::to_value(&row).unwrap_or(Value::Null);
        ctx.emit(
            types::TAX_RELEASE_CHANGED,
            "tax_release",
            Some(&id.to_string()),
            &emit_value(&TaxReleaseChanged {
                release_id: id,
                label: release.label.clone(),
                status: "unselected".into(),
                content_hash: release.content_hash.clone(),
            }),
        )
        .await?;
        write_audit(
            &mut ctx,
            "tax.release_deactivated",
            "tax_release",
            id.to_string(),
            json!({ "label": release.label }),
        )
        .await?;
        let data = json!({ "settings": after });
        let out = finish_mutation(
            &mut ctx,
            "tax_release",
            id,
            "deactivate",
            req.instant.version,
            before.map(|s| serde_json::to_value(s).unwrap_or(Value::Null)),
            after,
            Utc::now(),
            key.as_deref(),
            data,
        )
        .await?;
        Ok((ctx, out))
    })
    .await?;
    Ok(Json(response))
}

// --- calculation and validation --------------------------------------------

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct CalculateLineRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub description: String,
    pub quantity_milli: i64,
    pub unit_amount_minor: i64,
    pub tax_code_id: Uuid,
    pub pricing_behavior: Option<String>,
    #[serde(default)]
    pub discount_minor: i64,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct CalculateRequest {
    pub client_id: Option<Uuid>,
    #[serde(default = "default_invoice_doc")]
    pub document_kind: String,
    pub currency: String,
    pub tax_point: chrono::NaiveDate,
    pub ship_to: Option<TaxLocation>,
    pub lines: Vec<CalculateLineRequest>,
    pub source_assessment: Option<TaxAssessment>,
    /// Explicit request rounding policy. Omit it to use the matched active
    /// rate components' saved policy (all active components must agree).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounding_policy: Option<String>,
    pub release_id: Option<Uuid>,
}
fn default_invoice_doc() -> String {
    "invoice".into()
}

#[utoipa::path(operation_id = "tax_calculate", post, path = "/api/v1/tax/calculate", tag = "tax", security(("bearer" = [])), request_body = CalculateRequest, responses((status = 200, body = TaxAssessment), (status = 422, description = "validation failure")))]
pub async fn calculate(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<CalculateRequest>,
) -> ApiResult<Json<TaxAssessment>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    if req.lines.len() > 500 {
        return Err(bad_request("too many lines in one assessment"));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let doc_kind: TaxDocumentKind = req.document_kind.parse().map_err(ApiError::from)?;
    let rounding: Option<TaxRoundingPolicy> = match req.rounding_policy.as_deref() {
        Some(raw) => Some(raw.parse().map_err(ApiError::from)?),
        None => None,
    };
    if rounding == Some(TaxRoundingPolicy::PerDocument) {
        return Err(bad_request(
            "per_document rounding is not supported; use per_line or per_group",
        ));
    }
    let currency =
        core_domain::money::CurrencyCode::new_document(&req.currency).map_err(ApiError::from)?;
    let assessment = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let Some(client_id) = req.client_id {
            core_db::clients::get_client(&mut *ctx.tx, org_id, client_id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        }
        let (seller, customer, selected) =
            db::tax_assessment_facts(&mut ctx.tx, org_id, req.client_id).await?;
        let snapshot: TaxTableSnapshot = if let Some(release_id) = req.release_id {
            let release = db::get_release(&mut ctx.tx, org_id, release_id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
            if release.status != "published" {
                return Err(ApiError::Validation(
                    "only a published tax release can be assessed".into(),
                ));
            }
            db::load_release_snapshot(&mut ctx.tx, org_id, release_id).await?
        } else {
            selected.ok_or_else(|| {
                ApiError::Validation(
                    "select and activate a published tax release before calculating".into(),
                )
            })?
        };
        let mut lines = Vec::with_capacity(req.lines.len());
        for (idx, line) in req.lines.iter().enumerate() {
            let code = db::get_tax_code(&mut ctx.tx, org_id, line.tax_code_id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
            if !code.active {
                return Err(ApiError::Validation(format!(
                    "tax code {} is retired",
                    code.code
                )));
            }
            let treatment: TaxTreatment = code.default_treatment.parse().map_err(ApiError::from)?;
            let code_pricing: TaxPricingBehavior = code
                .default_pricing_behavior
                .parse()
                .map_err(ApiError::from)?;
            let pricing = match line.pricing_behavior.as_deref() {
                None => TaxPricingBehavior::Inherit,
                Some(value) => value.parse().map_err(ApiError::from)?,
            };
            lines.push(TaxRequestLine {
                id: line
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("line-{}", idx + 1)),
                description: if line.description.trim().is_empty() {
                    code.label.clone()
                } else {
                    line.description.clone()
                },
                quantity_milli: line.quantity_milli,
                unit_amount_minor: line.unit_amount_minor,
                tax_code: TaxCodeRef {
                    id: Some(code.id),
                    code: code.code,
                    category: code.category,
                    default_treatment: treatment,
                    default_pricing_behavior: code_pricing,
                },
                pricing_behavior: pricing,
                discount_minor: line.discount_minor,
            });
        }
        let request = TaxRequest {
            document_kind: doc_kind,
            document_id: None,
            currency,
            tax_point: req.tax_point,
            seller,
            customer: customer.map(|c| TaxCustomerProfile { ..c }),
            ship_to: req.ship_to.clone(),
            lines,
            source_assessment: req.source_assessment.clone().map(Box::new),
            rounding_policy: rounding,
        };
        let provider = domain::TableTaxProvider::new(snapshot);
        let assessment = provider
            .calculate(&request)
            .map_err(|e| ApiError::Validation(e.to_string()))?;
        Ok((ctx, assessment))
    })
    .await?;
    Ok(Json(assessment))
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ValidateTaxIdRequest {
    pub country: String,
    pub tax_id_type: String,
    pub value: String,
}

#[utoipa::path(operation_id = "tax_validate_id", post, path = "/api/v1/tax/validate-tax-id", tag = "tax", security(("bearer" = [])), request_body = ValidateTaxIdRequest, responses((status = 200, body = domain::TaxIdValidation)))]
pub async fn validate_tax_id(
    extensions: Extensions,
    Json(req): Json<ValidateTaxIdRequest>,
) -> ApiResult<Json<domain::TaxIdValidation>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let kind: TaxIdType = req.tax_id_type.parse().map_err(ApiError::from)?;
    let result = domain::validate_tax_id(&req.country, kind, &req.value);
    Ok(Json(result))
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ValidateCodeRequest {
    pub tax_code_id: Uuid,
}

#[utoipa::path(operation_id = "tax_validate_code", post, path = "/api/v1/tax/validate-code", tag = "tax", security(("bearer" = [])), request_body = ValidateCodeRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn validate_code(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<ValidateCodeRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let row = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let row = db::get_tax_code(&mut ctx.tx, org_id, req.tax_code_id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
            Ok((ctx, row))
        },
    )
    .await?;
    let valid = row.active;
    Ok(Json(
        json!({ "valid": valid, "reasons": if valid { Vec::<String>::new() } else { vec!["tax code is retired".to_string()] }, "tax_code": row }),
    ))
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ValidateProfileRequest {
    pub client_id: Uuid,
}

#[utoipa::path(operation_id = "tax_validate_profile", post, path = "/api/v1/tax/validate-profile", tag = "tax", security(("bearer" = [])), request_body = ValidateProfileRequest, responses((status = 200, body = serde_json::Value)))]
pub async fn validate_profile(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<ValidateProfileRequest>,
) -> ApiResult<Json<Value>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, read_permission())?;
    let org_id = authed.principal.user.org_id;
    let profile = org_tx::with_org_tx(
        &state,
        org_id,
        authed.principal.user.id,
        |mut ctx| async move {
            let row = db::get_client_profile(&mut ctx.tx, org_id, req.client_id).await?;
            Ok((ctx, row))
        },
    )
    .await?;
    let mut reasons = Vec::new();
    let Some(profile) = profile else {
        return Ok(Json(
            json!({ "valid": false, "reasons": ["client has no tax profile"] }),
        ));
    };
    if profile
        .legal_name
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        reasons.push("legal name is missing");
    }
    if profile
        .country
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .len()
        != 2
    {
        reasons.push("country is missing or invalid");
    }
    if profile.tax_id_value.is_some()
        && profile.tax_id_validation_status.as_deref() != Some("valid")
    {
        reasons.push("tax id is not validated as valid");
    }
    let valid = reasons.is_empty();
    Ok(Json(json!({ "valid": valid, "reasons": reasons })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::tax::{CustomerType, TaxBaseKind, TaxJurisdiction, TaxRule};

    fn rate(
        authority: &str,
        order: i32,
        base_kind: TaxBaseKind,
        rounding_policy: TaxRoundingPolicy,
    ) -> core_domain::tax::TaxRateComponent {
        core_domain::tax::TaxRateComponent {
            authority: authority.into(),
            level: core_domain::tax::TaxJurisdictionLevel::Country,
            component_order: order,
            base_kind,
            rate_e8: 20_000_000,
            effective_from: None,
            effective_to: None,
            rounding_policy,
        }
    }

    fn rule(rates: Vec<core_domain::tax::TaxRateComponent>) -> TaxRule {
        TaxRule {
            id: Uuid::from_u128(1),
            jurisdiction: TaxJurisdiction::country("DE"),
            customer_type: CustomerType::Any,
            requested_treatment: Some(TaxTreatment::Standard),
            treatment: TaxTreatment::Standard,
            priority: 10,
            effective_from: None,
            effective_to: None,
            requires_cross_border: false,
            code_category: None,
            legal_mention: None,
            rates,
        }
    }

    fn snapshot(rules: Vec<TaxRule>) -> TaxTableSnapshot {
        TaxTableSnapshot {
            release_id: None,
            label: "test".into(),
            content_hash: String::new(),
            rules,
            operator_verify_required: false,
            source_notes: None,
        }
    }

    #[test]
    fn release_validation_rejects_stored_policies_engine_cannot_honor() {
        let compound_per_group = snapshot(vec![rule(vec![rate(
            "auth",
            1,
            TaxBaseKind::NetPlusPrior,
            TaxRoundingPolicy::PerGroup,
        )])]);
        let err = validate_release_rules(&compound_per_group).unwrap_err();
        assert!(
            err.to_string().contains("net_plus_prior"),
            "unexpected error: {err}"
        );

        let mixed = snapshot(vec![rule(vec![
            rate("a", 1, TaxBaseKind::Net, TaxRoundingPolicy::PerLine),
            rate("b", 2, TaxBaseKind::Net, TaxRoundingPolicy::PerGroup),
        ])]);
        let err = validate_release_rules(&mixed).unwrap_err();
        assert!(
            err.to_string()
                .contains("mixes component rounding policies"),
            "unexpected error: {err}"
        );

        let per_group = snapshot(vec![rule(vec![rate(
            "a",
            1,
            TaxBaseKind::Net,
            TaxRoundingPolicy::PerGroup,
        )])]);
        assert!(validate_release_rules(&per_group).is_ok());
    }

    #[test]
    fn calculate_request_distinguishes_omitted_and_explicit_rounding_policy() {
        let omitted: CalculateRequest = serde_json::from_value(json!({
            "currency": "USD",
            "tax_point": "2026-12-31",
            "lines": [],
        }))
        .unwrap();
        assert!(omitted.rounding_policy.is_none());

        let explicit: CalculateRequest = serde_json::from_value(json!({
            "currency": "USD",
            "tax_point": "2026-12-31",
            "lines": [],
            "rounding_policy": "per_group",
        }))
        .unwrap();
        assert_eq!(explicit.rounding_policy.as_deref(), Some("per_group"));
    }
}
