//! Shared device-asset registration for the new-device onboarding workflow
//! start boundary and the `asset.create` workflow node.
//!
//! Both callers must create assets through the same validation the asset
//! routes apply: client visibility (ClientScope), site ownership, layout
//! fields, warranty date validation and a typed duplicate tag/serial refusal.

use crate::error::{ApiError, ApiResult};
use crate::routes::assets::validate_warranty_end;
use crate::routes::clients::require_client_visible;
use crate::routes::documents::validate_fields;
use core_domain::entities::{normalize_serial, DeviceAsset, Principal};
use serde_json::{json, Map, Value};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub(crate) struct NewAssetSpec {
    pub client_id: Uuid,
    pub site_id: Option<Uuid>,
    pub tag: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub layout_id: Option<Uuid>,
    pub serial: Option<String>,
    pub fields: Map<String, Value>,
}

fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn uuid_field(value: Option<&Value>, label: &str) -> ApiResult<Option<Uuid>> {
    match text(value) {
        None => Ok(None),
        Some(raw) => Uuid::parse_str(&raw)
            .map(Some)
            .map_err(|_| ApiError::Validation(format!("{label} must be a UUID"))),
    }
}

fn required_text(value: Option<&Value>, label: &str) -> ApiResult<String> {
    text(value).ok_or_else(|| ApiError::Validation(format!("{label} is required")))
}

#[allow(clippy::too_many_arguments)]
fn build_spec(
    client_id: Uuid,
    site_id: Option<Uuid>,
    tag: String,
    name: String,
    kind: String,
    status: String,
    layout_id: Option<Uuid>,
    serial: Option<String>,
    mut fields: Map<String, Value>,
) -> NewAssetSpec {
    if let Some(serial) = serial.as_deref() {
        if !serial.trim().is_empty() && !fields.contains_key("serial") {
            fields.insert("serial".into(), Value::String(serial.trim().to_string()));
        }
    }
    NewAssetSpec {
        client_id,
        site_id,
        tag,
        name,
        kind,
        status,
        layout_id,
        serial,
        fields,
    }
}

/// Builds the asset spec from the workflow's declared manual inputs. Used by
/// the start boundary when a new-device onboarding run starts without an asset
/// subject yet.
pub(crate) fn spec_from_inputs(
    inputs: &Value,
    client_override: Option<Uuid>,
) -> ApiResult<NewAssetSpec> {
    let client_id = client_override
        .or(uuid_field(inputs.get("client_id"), "client_id")?)
        .ok_or_else(|| {
            ApiError::Validation(
                "starting new-device onboarding needs a client_id when no asset subject is supplied"
                    .into(),
            )
        })?;
    let site_id = uuid_field(inputs.get("site_id"), "site_id")?;
    let tag = required_text(inputs.get("device_tag"), "device_tag")?;
    let name = required_text(inputs.get("device_name"), "device_name")?;
    let kind = text(inputs.get("device_type"))
        .or_else(|| text(inputs.get("device_kind")))
        .unwrap_or_else(|| "device".into());
    let status = text(inputs.get("device_status")).unwrap_or_else(|| "active".into());
    let layout_id = uuid_field(
        inputs
            .get("device_layout_id")
            .or_else(|| inputs.get("layout_id")),
        "device_layout_id",
    )?;
    let serial = text(inputs.get("device_serial"));
    let fields = match inputs.get("device_fields") {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::Null) | None => Map::new(),
        Some(_) => {
            return Err(ApiError::Validation(
                "device_fields must be a JSON object".into(),
            ))
        }
    };
    Ok(build_spec(
        client_id, site_id, tag, name, kind, status, layout_id, serial, fields,
    ))
}

/// Builds the asset spec for the `asset.create` node. Params win; the run's
/// typed inputs remain available as a fallback for workflows that pass the
/// start form straight through.
pub(crate) fn spec_from_node(params: &Value, inputs: Option<&Value>) -> ApiResult<NewAssetSpec> {
    let from_inputs = |key: &str| inputs.and_then(|value| value.get(key));
    let pick = |param: &str, input_keys: &[&str]| -> Option<Value> {
        params
            .get(param)
            .cloned()
            .or_else(|| input_keys.iter().find_map(|key| from_inputs(key).cloned()))
    };
    let client_id =
        uuid_field(pick("clientId", &["client_id"]).as_ref(), "clientId")?.ok_or_else(|| {
            ApiError::Validation(
                "asset.create: clientId is required when no asset subject is linked".into(),
            )
        })?;
    let site_id = uuid_field(pick("siteId", &["site_id"]).as_ref(), "siteId")?;
    let tag = required_text(
        pick("tag", &["device_tag", "tag"]).as_ref(),
        "asset.create: tag",
    )?;
    let name = required_text(
        pick("name", &["device_name", "name"]).as_ref(),
        "asset.create: name",
    )?;
    let kind = text(pick("kind", &["device_type", "device_kind"]).as_ref())
        .unwrap_or_else(|| "device".into());
    let status =
        text(pick("status", &["device_status"]).as_ref()).unwrap_or_else(|| "active".into());
    let layout_id = uuid_field(
        pick("layoutId", &["device_layout_id", "layout_id"]).as_ref(),
        "layoutId",
    )?;
    let serial = text(pick("serial", &["device_serial"]).as_ref());
    let fields = match pick("fields", &["device_fields"]) {
        Some(Value::Object(map)) => map,
        Some(Value::Null) | None => Map::new(),
        Some(_) => {
            return Err(ApiError::Validation(
                "asset.create: fields must be an object".into(),
            ))
        }
    };
    Ok(build_spec(
        client_id, site_id, tag, name, kind, status, layout_id, serial, fields,
    ))
}

async fn lock_key(conn: &mut sqlx::PgConnection, key: &str) -> ApiResult<()> {
    // Runtime query: the advisory-lock key is built per organisation, tag and
    // serial, and the lock must run inside the caller's transaction so the
    // duplicate check and insert are one serialised unit.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
        .bind(key)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

fn serial_of_asset(asset: &DeviceAsset) -> Option<String> {
    let raw = asset
        .fields
        .get("serial")
        .and_then(Value::as_str)
        .or_else(|| asset.fields.get("serial_number").and_then(Value::as_str))
        .or_else(|| asset.identity_keys.get("serial").and_then(Value::as_str))?;
    let normalized = normalize_serial(raw);
    (!normalized.is_empty()).then_some(normalized)
}

async fn ensure_no_duplicate(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    tag: &str,
    serial: Option<&str>,
) -> ApiResult<()> {
    // Serialise same-tag and same-serial registrations for the length of the
    // transaction so two concurrent starts cannot both pass the check and
    // insert a second row before either commits.
    lock_key(
        conn,
        &format!("asset-tag:{org_id}:{}", tag.trim().to_lowercase()),
    )
    .await?;
    let normalized = serial
        .map(normalize_serial)
        .filter(|value| !value.is_empty());
    if let Some(normalized) = normalized.as_deref() {
        lock_key(conn, &format!("asset-serial:{org_id}:{normalized}")).await?;
    }
    let existing =
        core_db::assets::list_assets(&mut *conn, org_id, None, None, None, None, None).await?;
    if existing.iter().any(|asset| {
        asset.merged_into_id.is_none() && asset.tag.trim().eq_ignore_ascii_case(tag.trim())
    }) {
        return Err(ApiError::Conflict(format!(
            "an asset with tag {tag:?} already exists in this organisation"
        )));
    }
    if let Some(normalized) = normalized.as_deref() {
        if existing.iter().any(|asset| {
            asset.merged_into_id.is_none() && serial_of_asset(asset).as_deref() == Some(normalized)
        }) {
            return Err(ApiError::Conflict(format!(
                "an asset with serial {serial:?} already exists in this organisation"
            )));
        }
    }
    Ok(())
}

async fn validate_spec(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    spec: &NewAssetSpec,
) -> ApiResult<Value> {
    if let Some(site_id) = spec.site_id {
        let site = core_db::clients::get_site(&mut *conn, org_id, site_id)
            .await
            .map_err(|_| {
                ApiError::Validation("siteId is not a site in this organisation".into())
            })?;
        if site.client_id != spec.client_id {
            return Err(ApiError::Validation(
                "siteId belongs to a different client than the asset".into(),
            ));
        }
    }
    let fields = Value::Object(spec.fields.clone());
    validate_warranty_end(&fields)?;
    if let Some(layout_id) = spec.layout_id {
        let layout = core_db::document_layouts::get_layout(&mut *conn, org_id, layout_id)
            .await
            .map_err(|_| {
                ApiError::Validation("layoutId is not an asset layout in this organisation".into())
            })?;
        validate_fields(&layout, &fields)?;
    }
    Ok(fields)
}

/// Creates a new client-scoped device asset through the same validation path
/// the asset routes use, refusing a duplicate tag or serial as a typed 409.
pub(crate) async fn create_asset(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    principal: &Principal,
    spec: &NewAssetSpec,
) -> ApiResult<DeviceAsset> {
    require_client_visible(&mut *conn, org_id, spec.client_id, principal).await?;
    let fields = validate_spec(&mut *conn, org_id, spec).await?;
    ensure_no_duplicate(&mut *conn, org_id, &spec.tag, spec.serial.as_deref()).await?;
    let asset = core_db::assets::create_asset_with_ownership(
        &mut *conn,
        org_id,
        Uuid::now_v7(),
        Some(spec.client_id),
        "client",
        spec.site_id,
        &spec.tag,
        &spec.name,
        &spec.kind,
        &spec.status,
        spec.layout_id,
        &fields,
        None,
    )
    .await?;
    Ok(asset)
}

/// Links an existing asset to the run after checking it is visible in the
/// caller's ClientScope and, when a client is named, belongs to that client.
pub(crate) async fn link_existing_asset(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    principal: &Principal,
    asset_id: Uuid,
    expected_client: Option<Uuid>,
) -> ApiResult<DeviceAsset> {
    let asset = core_db::assets::get_asset(&mut *conn, org_id, asset_id)
        .await
        .map_err(|_| ApiError::NotFound)?;
    if let Some(client_id) = asset.client_id {
        require_client_visible(&mut *conn, org_id, client_id, principal).await?;
    }
    if let Some(expected) = expected_client {
        match asset.client_id {
            Some(client_id) if client_id == expected => {}
            _ => {
                return Err(ApiError::Validation(
                    "assetId belongs to a different client".into(),
                ))
            }
        }
    }
    Ok(asset)
}

pub(crate) fn asset_output(asset: &DeviceAsset, created: bool) -> Value {
    json!({
        "assetId": asset.id,
        "clientId": asset.client_id,
        "siteId": asset.site_id,
        "tag": asset.tag,
        "name": asset.name,
        "kind": asset.kind,
        "created": created,
    })
}
