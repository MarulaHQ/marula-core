//! Stock + consumables API (Wave 32 lane 1, `p32-stock-consumables`).
//!
//! The IF1–IF3 instant-first envelope over `stock_items` /
//! `stock_locations` / `stock_levels` / `stock_serials`, the append-only
//! `stock_movements` ledger, and the two named operational read models:
//!
//!   * `GET /api/stock/on-hand` — stock on hand (level rows + thresholds,
//!     the fresh instant-first read).
//!   * `GET /api/stock/consumption-velocity` — per-item outbound rate
//!     over a lookback window, computed by the core from its ledger.
//!
//! Mutations are the ledger legs: receive / consume / adjust / transfer /
//! ship-out. Every mutation appends exactly ONE ledger row and applies
//! its deterministic level/serial consequence in the same commit, emits
//! `stock.movement_recorded` (+ `stock.level_low` when the transition
//! into low happened) through the transactional outbox, and writes its
//! audit row. Low-stock alerts ride the notification center (`stock_low`
//! kind rows, same commit).
//!
//! ADR 0002 inventory-receipt FX lock: a `receive` whose cost currency
//! ≠ org base freezes the FX snapshot on the ledger row at receipt time
//! (routes/fx.rs `lock_snapshot`); display conversions happen only at
//! read time; this layer never re-derives money after the lock.
//!
//! Serialized vs consumable: `kind = serialized` items move per physical
//! unit (receive upserts one `stock_serials` row per serial number, one
//! `qty_milli=1000` ledger row each; OUT legs require the serial and flip
//! its status). That shape is the seam Wave 32 lane 3 (tools + client
//! loans) consumes.
//!
//! Non-purpose: NO purchase orders (a later lane's entities; no PO
//! coupling here), NO UI (lane 4), no config-items coupling (a stock item
//! may later instantiate a DeviceAsset when installed — link, don't
//! merge).

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::instant::{self, InstantClaim, MutationOutcome};
use crate::org_tx;
use crate::routes::ApiGeneration;
use crate::state::AppState;
use axum::http::Extensions;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use core_domain::entities::{Actor, AuditEvent, StockItem, StockLocation};
use core_domain::mass::{MassInput, MassView, WeightUnit};
use core_domain::policy::{check, Action, BoardOp, Module, Permission};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

const ENTITY: &str = "stock_item";
const LIST_LIMIT: i64 = 500;

fn commercial(action: Action) -> Permission {
    Permission::Matrix {
        module: core_domain::policy::Module::Commercial,
        action,
    }
}

fn financial_read(authed: &crate::auth::AuthedUser) -> bool {
    check(&authed.principal.permissions, Permission::ViewFinancials).is_allowed()
}

/// Maps the DB SKU/name-unique violation to a typed 409.
fn sku_conflict(e: core_db::DbError) -> ApiError {
    let unique = matches!(
        &e,
        core_db::DbError::Sql(sqlx::Error::Database(db_err))
            if db_err.is_unique_violation()
    );
    if unique {
        ApiError::Conflict("that name/SKU already exists".into())
    } else {
        e.into()
    }
}

pub fn routes(gen: ApiGeneration) -> Router<AppState> {
    let base = gen.base();
    Router::new()
        .route(
            &format!("{base}/stock-items"),
            get(list_items).post(create_item),
        )
        .route(
            &format!("{base}/stock-items/{{id}}"),
            get(get_item).patch(update_item),
        )
        .route(
            &format!("{base}/stock-items/{{id}}/archive"),
            post(archive_item),
        )
        .route(
            &format!("{base}/stock-items/{{id}}/movements"),
            get(item_movements),
        )
        .route(&format!("{base}/inventory/custody"), get(custody_summary))
        .route(
            &format!("{base}/inventory/class-movements"),
            get(class_movements),
        )
        .route(
            &format!("{base}/stock-items/{{id}}/serials"),
            get(item_serials),
        )
        .route(
            &format!("{base}/stock-locations"),
            get(list_locations).post(create_location),
        )
        .route(
            &format!("{base}/stock-locations/{{id}}"),
            get(get_location).patch(update_location),
        )
        .route(
            &format!("{base}/stock/levels/thresholds"),
            post(set_thresholds_route),
        )
        .route(&format!("{base}/stock/receive"), post(receive))
        .route(&format!("{base}/stock/pool"), get(list_pool))
        .route(
            &format!("{base}/stock/pool/commission"),
            post(commission_pool),
        )
        .route(
            &format!("{base}/stock/pool/decommission"),
            post(decommission_pool),
        )
        .route(&format!("{base}/stock/consume"), post(consume))
        .route(
            &format!("{base}/stock/consume/{{id}}/reverse"),
            post(reverse_consume),
        )
        .route(
            &format!("{base}/stock/consume/{{id}}/reverse-recorded"),
            post(reverse_consume_recorded),
        )
        .route(&format!("{base}/stock/adjust"), post(adjust))
        .route(&format!("{base}/stock/transfer"), post(transfer))
        .route(&format!("{base}/stock/ship-out"), post(ship_out))
        .route(&format!("{base}/stock/on-hand"), get(on_hand))
        .route(
            &format!("{base}/stock/consumption-velocity"),
            get(consumption_velocity_route),
        )
        .route(
            &format!("{base}/tickets/{{id}}/stock-movements"),
            get(ticket_movements),
        )
}

// --- wire structs -----------------------------------------------------------

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct StockItemListQuery {
    /// `None` = all items (active + archived).
    pub active: Option<bool>,
    pub search: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

/// POST /api/stock-items.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct CreateStockItemRequest {
    /// Trimmed; at most 200 characters, the unit the pattern bounds.
    #[schema(
        min_length = 1,
        pattern = "^[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000](?:[\\s\\S]{0,198}[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000])?[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*$"
    )]
    pub name: String,
    pub sku: Option<String>,
    /// Soft catalog link when a catalog line exists; absent = free-form
    /// part (name/part_number carry the identity).
    #[schema(value_type = Option<uuid::Uuid>)]
    pub catalog_item_id: Option<Uuid>,
    pub part_number: Option<String>,
    /// `consumable` | `serialized`.
    #[serde(default = "default_consumable")]
    #[schema(pattern = "^(consumable|serialized)$")]
    pub kind: String,
    /// Wave 32 lane 3: flag the item as a tool (serialized-only, eligible
    /// for tool checkout + kit membership).
    #[serde(default)]
    pub is_tool: bool,
    /// `each` | `box` | `meter`.
    #[serde(default = "default_each")]
    #[schema(pattern = "^(each|box|meter)$")]
    pub unit: String,
    /// ISO 4217: three ASCII letters.
    #[schema(pattern = "^[A-Za-z]{3}$")]
    pub currency: String,
    /// Optional per-unit mass: exactly one of `{value, unit}` or `{weight_ng}`.
    /// Absent or null means the item carries no weight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<MassInput>,
    /// Optional opening cost reference at create (display only; locked
    /// costs land with receive legs).
    #[serde(default)]
    pub last_unit_cost_minor: Option<i64>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

fn default_consumable() -> String {
    "consumable".into()
}

fn default_each() -> String {
    "each".into()
}

/// PATCH /api/stock-items/{id}. Absent fields keep their value;
/// `Some(None)` clears an optional field.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct UpdateStockItemRequest {
    pub name: Option<String>,
    #[serde(default)]
    pub sku: Option<Option<String>>,
    #[serde(default)]
    pub catalog_item_id: Option<Uuid>,
    #[serde(default)]
    pub part_number: Option<Option<String>>,
    pub kind: Option<String>,
    /// Flag/unflag the item as a tool (it must be serialized to flag).
    pub is_tool: Option<bool>,
    pub unit: Option<String>,
    /// Tri-state weight edit: absent keeps the stored canonical value, `null`
    /// clears it, `{value, unit}` or `{weight_ng}` sets it.
    #[serde(
        default,
        deserialize_with = "crate::routes::double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<Option<MassInput>>)]
    pub weight: Option<Option<MassInput>>,
    /// Reactivating an archived item is a plain update.
    pub active: Option<bool>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ArchiveStockItemRequest {
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

/// Instant-first mutation response (IF2).
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct StockItemMutationResponse {
    #[serde(flatten)]
    pub item: StockItemView,
    pub mutation: instant::MutationMeta,
}

/// The stock item as the CALLER may see it. `last_unit_cost_minor` is
/// financial data — `null` without `financial:read` (RB2, ADR 0004).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockItemView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub org_id: Uuid,
    pub name: String,
    #[schema(nullable = true)]
    pub sku: Option<String>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub catalog_item_id: Option<Uuid>,
    #[schema(nullable = true)]
    pub part_number: Option<String>,
    pub kind: String,
    pub is_tool: bool,
    pub unit: String,
    /// ISO 4217: three ASCII letters.
    #[schema(pattern = "^[A-Za-z]{3}$")]
    pub currency: String,
    /// `null` without `financial:read` (RB2).
    #[schema(nullable = true)]
    pub last_unit_cost_minor: Option<i64>,
    /// Per-unit mass displayed in the organisation unit, with the canonical
    /// nanogram value alongside. `null` when the item carries no weight.
    pub weight: Option<MassView>,
    pub active: bool,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub created_by: Option<Uuid>,
    #[schema(value_type = String)]
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[schema(value_type = String)]
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl StockItemView {
    fn view(item: StockItem, financial: bool, unit: WeightUnit) -> Self {
        Self {
            id: item.id,
            org_id: item.org_id,
            name: item.name,
            sku: item.sku,
            catalog_item_id: item.catalog_item_id,
            part_number: item.part_number,
            kind: item.kind,
            is_tool: item.is_tool,
            unit: item.unit,
            currency: item.currency,
            last_unit_cost_minor: financial.then_some(item.last_unit_cost_minor).flatten(),
            weight: MassView::optional(item.weight_ng, unit),
            active: item.active,
            created_by: item.created_by,
            created_at: item.created_at,
            updated_at: item.updated_at,
        }
    }
}

/// POST /api/stock-locations.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct CreateStockLocationRequest {
    /// Trimmed; at most 200 characters, the unit the pattern bounds.
    #[schema(
        min_length = 1,
        pattern = "^[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000](?:[\\s\\S]{0,198}[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000])?[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*$"
    )]
    pub name: String,
    /// `warehouse` | `shelf` | `van` | `truck`.
    #[schema(pattern = "^(warehouse|shelf|van|truck)$")]
    pub kind: String,
    pub code: Option<String>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub parent_id: Option<Uuid>,
    /// Whose van/truck (optional).
    #[schema(value_type = Option<uuid::Uuid>)]
    pub assigned_user_id: Option<Uuid>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct UpdateStockLocationRequest {
    /// Trimmed; at most 200 characters when present, the unit the pattern bounds.
    #[schema(
        min_length = 1,
        pattern = "^[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000](?:[\\s\\S]{0,198}[^\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000])?[\\t\\n\\v\\f\\r \\u0085\\u00a0\\u1680\\u2000-\\u200a\\u2028\\u2029\\u202f\\u205f\\u3000]*$"
    )]
    pub name: Option<String>,
    /// `warehouse` | `shelf` | `van` | `truck`.
    #[schema(pattern = "^(warehouse|shelf|van|truck)$")]
    pub kind: Option<String>,
    #[serde(default)]
    pub code: Option<Option<String>>,
    #[serde(default)]
    pub assigned_user_id: Option<Uuid>,
    pub active: Option<bool>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct LocationListQuery {
    pub kind: Option<String>,
    #[serde(default)]
    pub active_only: Option<bool>,
}

/// Location view.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct StockLocationView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub org_id: Uuid,
    pub name: String,
    pub kind: String,
    #[schema(nullable = true)]
    pub code: Option<String>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub parent_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub assigned_user_id: Option<Uuid>,
    pub active: bool,
    #[schema(value_type = String)]
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[schema(value_type = String)]
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl From<StockLocation> for StockLocationView {
    fn from(l: StockLocation) -> Self {
        Self {
            id: l.id,
            org_id: l.org_id,
            name: l.name,
            kind: l.kind,
            code: l.code,
            parent_id: l.parent_id,
            assigned_user_id: l.assigned_user_id,
            active: l.active,
            created_at: l.created_at,
            updated_at: l.updated_at,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct StockLocationMutationResponse {
    #[serde(flatten)]
    pub location: StockLocationView,
    pub mutation: instant::MutationMeta,
}

/// POST /api/stock/{receive|consume|adjust|transfer|ship-out} bodies.
/// All quantities are `milli` thousandths of the item's unit (parity with
/// quote lines); signed legs are normalized per kind below.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ReceiveRequest {
    #[schema(value_type = uuid::Uuid)]
    pub item_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub location_id: Uuid,
    /// MILLI of the item's unit; serialized items move 1000/serial.
    pub qty_milli: i64,
    /// Unit cost in the item's cost currency (locked at receipt on the
    /// ledger row; ADR 0002 inventory-receipt lock moment).
    #[serde(default)]
    pub unit_cost_minor: Option<i64>,
    /// Serialized receives carry one entry per physical unit.
    pub serial_numbers: Option<Vec<String>>,
    /// Optional receiving note.
    pub note: Option<String>,
    /// Optional ticket anchor. A return/restock of parts from a job carries
    /// the ticket so the movement lands on that ticket's timeline instead of
    /// forcing a detour through the stock surfaces (Wave 32 lane 6).
    #[serde(default)]
    pub ticket_id: Option<Uuid>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ConsumeRequest {
    #[schema(value_type = uuid::Uuid)]
    pub item_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub location_id: Uuid,
    /// MILLI to consume (positive; the ledger stores it negative).
    pub qty_milli: i64,
    /// The on-site job consuming the parts (traceability anchor).
    #[schema(value_type = Option<uuid::Uuid>)]
    pub ticket_id: Option<Uuid>,
    /// The project a direct stock draw belongs to. Send at most one of
    /// `ticket_id` and `project_id`; both is a validation error, and neither
    /// keeps the stock-only, no-cost-line behaviour.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub project_id: Option<Uuid>,
    /// Serialized consumption moves ONE unit.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub serial_id: Option<Uuid>,
    /// Whether the consumption bills the ticket. Defaults to true. False is
    /// the explicit zero-rated path: the shelf still moves and the movement
    /// carries its unit cost, but no cost line is written, so the job's costs
    /// are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billable: Option<bool>,
    pub note: Option<String>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct AdjustRequest {
    #[schema(value_type = uuid::Uuid)]
    pub item_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub location_id: Uuid,
    /// SIGNED milli delta (negative = shrink). The counter adjustment is
    /// the audit trail, not a rewrite.
    pub qty_milli: i64,
    pub note: Option<String>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct TransferRequest {
    #[schema(value_type = uuid::Uuid)]
    pub item_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub from_location_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub to_location_id: Uuid,
    /// Positive milli-units moved.
    #[schema(minimum = 1)]
    pub qty_milli: i64,
    /// Serialized transfer moves ONE unit.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub serial_id: Option<Uuid>,
    pub note: Option<String>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ShipOutRequest {
    #[schema(value_type = uuid::Uuid)]
    pub item_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub location_id: Uuid,
    pub qty_milli: i64,
    /// Ship-to client (fleet/loan delivery anchor).
    #[schema(value_type = Option<uuid::Uuid>)]
    pub client_id: Option<Uuid>,
    /// The on-site job the shipment belongs to.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub ticket_id: Option<Uuid>,
    /// Optional carrier + tracking ref (deeplinked by later lanes).
    pub carrier: Option<String>,
    pub tracking_ref: Option<String>,
    /// Serialized shipment moves ONE unit.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub serial_id: Option<Uuid>,
    pub note: Option<String>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

/// Movement view (the traceability row the reads render).
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StockMovementView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub stock_item_id: Uuid,
    pub kind: String,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub from_location_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub to_location_id: Option<Uuid>,
    pub qty_milli: i64,
    /// `null` without `financial:read` (RB2).
    #[schema(nullable = true)]
    pub cost_minor: Option<i64>,
    #[schema(value_type = Option<String>)]
    pub currency: Option<String>,
    /// ADR 0002 receipt FX lock fields (`null` for in-base movements).
    #[schema(value_type = Option<String>)]
    pub fx_rate_used: Option<String>,
    #[schema(value_type = Option<String>)]
    pub fx_rate_date: Option<String>,
    #[schema(value_type = Option<String>)]
    pub fx_source: Option<String>,
    #[schema(nullable = true)]
    pub base_cost_minor: Option<i64>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub serial_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub client_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub ticket_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub project_id: Option<Uuid>,
    #[schema(nullable = true)]
    pub carrier: Option<String>,
    #[schema(nullable = true)]
    pub tracking_ref: Option<String>,
    #[schema(nullable = true)]
    pub note: Option<String>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub created_by: Option<Uuid>,
    #[schema(value_type = String)]
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// The movement this row reverses, when this row is a reversal.
    #[serde(default)]
    #[schema(value_type = Option<uuid::Uuid>)]
    pub reverses_movement_id: Option<Uuid>,
    /// The reversal that undid this consumption, when one exists.
    #[serde(default)]
    #[schema(value_type = Option<uuid::Uuid>)]
    pub reversed_by_movement_id: Option<Uuid>,
    /// Whether the cost line this movement wrote is already on an invoice.
    #[serde(default)]
    pub cost_line_invoiced: bool,
    /// Whether a physical credit disposition already acted on the cost line.
    #[serde(default)]
    pub cost_line_credited: bool,
    /// True only for an un-reversed, un-invoiced, un-credited consumption the
    /// caller may reverse.
    #[serde(default)]
    pub can_reverse: bool,
}

fn mv_view(m: core_domain::entities::StockMovement, financial: bool) -> StockMovementView {
    let can_reverse = m.kind == "consume";
    StockMovementView {
        id: m.id,
        stock_item_id: m.stock_item_id,
        kind: m.kind,
        from_location_id: m.from_location_id,
        to_location_id: m.to_location_id,
        qty_milli: m.qty_milli,
        cost_minor: financial.then_some(m.cost_minor).flatten(),
        currency: None,
        fx_rate_used: m.fx_rate_used,
        fx_rate_date: m.fx_rate_date.map(|d| d.to_string()),
        fx_source: m.fx_source,
        base_cost_minor: financial.then_some(m.base_cost_minor).flatten(),
        serial_id: m.serial_id,
        client_id: m.client_id,
        ticket_id: m.ticket_id,
        project_id: m.project_id,
        carrier: m.carrier,
        tracking_ref: m.tracking_ref,
        note: m.note,
        created_by: m.created_by,
        created_at: m.created_at,
        reverses_movement_id: None,
        reversed_by_movement_id: None,
        cost_line_invoiced: false,
        cost_line_credited: false,
        can_reverse,
    }
}

fn mv_view_with_reversal(
    m: core_domain::entities::StockMovement,
    financial: bool,
    state: Option<&core_db::stock::MovementReversalState>,
    can_attempt: bool,
) -> StockMovementView {
    let mut view = mv_view(m, financial);
    if let Some(state) = state {
        view.reverses_movement_id = state.reverses_movement_id;
        view.reversed_by_movement_id = state.reversed_by_movement_id;
        view.cost_line_invoiced = state.cost_line_invoiced;
        view.cost_line_credited = state.cost_line_credited;
        view.can_reverse = view.kind == "consume"
            && state.reversed_by_movement_id.is_none()
            && !state.cost_line_invoiced
            && !state.cost_line_credited
            && state.unit_reversible
            && can_attempt;
    } else {
        view.can_reverse = false;
    }
    view
}

/// Instant-first mutation response for ledger legs.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct MovementMutationResponse {
    pub movement: StockMovementView,
    pub mutation: instant::MutationMeta,
}

#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ThresholdsRequest {
    #[schema(value_type = uuid::Uuid)]
    pub item_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub location_id: Uuid,
    #[schema(value_type = Option<i64>)]
    pub min_qty_milli: Option<i64>,
    #[schema(value_type = Option<i64>)]
    pub max_qty_milli: Option<i64>,
    #[schema(value_type = Option<i64>)]
    pub reorder_point_milli: Option<i64>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

/// The stock-on-hand read model row (`qty leaking thresholds`).
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct OnHandRow {
    #[schema(value_type = uuid::Uuid)]
    pub stock_item_id: Uuid,
    pub item_name: String,
    pub item_kind: String,
    pub unit: String,
    #[schema(value_type = uuid::Uuid)]
    pub stock_location_id: Uuid,
    pub location_name: String,
    pub location_kind: String,
    pub qty_milli: i64,
    #[schema(value_type = Option<i64>)]
    pub min_qty_milli: Option<i64>,
    #[schema(value_type = Option<i64>)]
    pub max_qty_milli: Option<i64>,
    #[schema(value_type = Option<i64>)]
    pub reorder_point_milli: Option<i64>,
    /// The instant-first low flag the UI + automations key on.
    pub low: bool,
}

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct OnHandQuery {
    #[serde(default)]
    pub item_id: Option<Uuid>,
    #[serde(default)]
    pub location_id: Option<Uuid>,
    /// true → only rows at/below the reorder point.
    #[serde(default)]
    pub low_only: Option<bool>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct VelocityQuery {
    /// Lookback window in days (default 30; outbound legs summed).
    #[serde(default)]
    pub window_days: Option<i64>,
    #[serde(default)]
    pub item_id: Option<Uuid>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct VelocityMutationless {
    #[schema(value_type = uuid::Uuid)]
    pub stock_item_id: Uuid,
    pub item_name: String,
    pub unit: String,
    pub consumed_milli: i64,
    /// Average daily outbound rate in milli over the window.
    pub avg_daily_milli: i64,
}

// --- locations ---------------------------------------------------------------

/// GET /api/stock-locations.
#[utoipa::path(
    operation_id = "stock_locations_list",
    get,
    path = "/api/stock-locations",
    tag = "commercial",
    security(("bearer" = [])),
    params(LocationListQuery),
    responses((status = 200, body = [StockLocationView]))
)]
pub async fn list_locations(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Query(q): axum::extract::Query<LocationListQuery>,
) -> ApiResult<Json<Vec<StockLocationView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let locations = core_db::stock::list_stock_locations(
        &mut tx,
        authed.principal.user.org_id,
        q.kind.as_deref(),
        q.active_only.unwrap_or(false),
        LIST_LIMIT,
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(
        locations.into_iter().map(StockLocationView::from).collect(),
    ))
}

/// GET /api/stock-locations/{id}.
#[utoipa::path(
    operation_id = "stock_locations_get",
    get,
    path = "/api/stock-locations/{id}",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = StockLocationView),
        (status = 404, description = "not visible in scope")
    )
)]
pub async fn get_location(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
) -> ApiResult<Json<StockLocationView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let location =
        core_db::stock::get_stock_location(&mut *tx, authed.principal.user.org_id, id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(StockLocationView::from(location)))
}

/// POST /api/stock-locations.
#[utoipa::path(
    operation_id = "stock_locations_create",
    post,
    path = "/api/stock-locations",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = CreateStockLocationRequest,
    responses(
        (status = 200, body = StockLocationMutationResponse),
        (status = 409, description = "idempotency key reused or name conflicts"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn create_location(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<CreateStockLocationRequest>,
) -> ApiResult<Json<StockLocationMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Create))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    const L_ENTITY: &str = "stock_location";
    let location = StockLocation {
        id: Uuid::now_v7(),
        org_id,
        name: req.name.trim().to_string(),
        kind: req.kind.clone(),
        code: req.code.clone(),
        parent_id: req.parent_id,
        assigned_user_id: req.assigned_user_id,
        active: true,
        created_by: Some(user_id),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };
    location.validate().map_err(ApiError::from)?;
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: L_ENTITY,
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        core_db::stock::insert_stock_location(&mut *ctx.tx, &location)
            .await
            .map_err(sku_conflict)?;
        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: L_ENTITY,
                entity_id: location.id,
                version: req.instant.version,
            },
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: "stock.location_created".into(),
                entity_type: Some(L_ENTITY.into()),
                entity_id: Some(location.id.to_string()),
                detail: serde_json::json!({ "name": location.name, "kind": location.kind }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: L_ENTITY,
                entity_id: location.id,
                op: "create",
                seq: write_seq,
                before: None,
                after: serde_json::to_value(&location).unwrap_or(Value::Null),
                updated_at: location.updated_at,
                key: key.as_deref(),
                payload: &location,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(StockLocationMutationResponse {
                location: StockLocationView::from(location),
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

/// PATCH /api/stock-locations/{id}.
#[utoipa::path(
    operation_id = "stock_locations_update",
    patch,
    path = "/api/stock-locations/{id}",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdateStockLocationRequest,
    responses(
        (status = 200, body = StockLocationMutationResponse),
        (status = 404, description = "not visible in scope"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn update_location(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
    axum::extract::Json(req): axum::extract::Json<UpdateStockLocationRequest>,
) -> ApiResult<Json<StockLocationMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    const L_ENTITY: &str = "stock_location";
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: L_ENTITY,
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        let before = core_db::stock::get_stock_location(&mut *ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let mut location = before.clone();
        if let Some(name) = &req.name {
            location.name = name.trim().to_string();
        }
        if let Some(kind) = &req.kind {
            location.kind = kind.clone();
        }
        if let Some(code) = &req.code {
            location.code = code.clone();
        }
        if let Some(assigned_user_id) = req.assigned_user_id {
            location.assigned_user_id = Some(assigned_user_id);
        }
        if let Some(active) = req.active {
            location.active = active;
        }
        location.updated_at = Utc::now();
        location.validate().map_err(ApiError::from)?;
        core_db::stock::update_stock_location(&mut *ctx.tx, &location).await?;
        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: L_ENTITY,
                entity_id: id,
                version: req.instant.version,
            },
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: "stock.location_updated".into(),
                entity_type: Some(L_ENTITY.into()),
                entity_id: Some(id.to_string()),
                detail: serde_json::json!({ "name": location.name, "active": location.active }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: L_ENTITY,
                entity_id: id,
                op: "update",
                seq: write_seq,
                before: Some(serde_json::to_value(&before).unwrap_or(Value::Null)),
                after: serde_json::to_value(&location).unwrap_or(Value::Null),
                updated_at: location.updated_at,
                key: key.as_deref(),
                payload: &location,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(StockLocationMutationResponse {
                location: StockLocationView::from(location),
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

/// The ledger side-effects every movement-producing route shares (lane-1
/// stock ops + lane-3 tools/loans): the low-stock notification + fan-out
/// event for a transition INTO low, then the per-leg
/// `stock.movement_recorded` event. Same commit as the ledger append.
pub(crate) async fn emit_movement_side_effects(
    ctx: &mut crate::org_tx::OrgTx<'_>,
    org_id: Uuid,
    movement: &core_domain::entities::StockMovement,
    low: Option<&core_db::stock::LowInfo>,
) -> ApiResult<()> {
    if let Some(low) = low {
        let recipients =
            core_db::stock::low_stock_recipients(&mut ctx.tx, org_id, low.stock_location_id)
                .await?;
        for recipient in recipients {
            core_db::notifications::insert(
                &mut *ctx.tx,
                Uuid::now_v7(),
                org_id,
                recipient,
                core_domain::entities::NotificationKind::StockLow.as_str(),
                movement.ticket_id,
                &format!("Low stock: {}", low.item_name),
                Some(
                    format!(
                        "The level at {} fell to {} (reorder point {}).",
                        low.stock_location_id, low.qty_milli, low.reorder_point_milli
                    )
                    .as_str(),
                ),
            )
            .await?;
        }
        ctx.emit(
            core_domain::events::types::STOCK_LEVEL_LOW,
            "stock_level",
            Some(low.stock_item_id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::StockLevelLow {
                org_id,
                stock_item_id: low.stock_item_id,
                stock_location_id: low.stock_location_id,
                qty_milli: low.qty_milli,
                reorder_point_milli: low.reorder_point_milli,
                item_name: low.item_name.clone(),
                ticket_id: movement.ticket_id,
                occurred_at: movement.created_at,
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
    }
    // The org-wide stream carries a generated movement reference, not an
    // operator's free-text correction reason: the reason stays on the ledger
    // row and audit trail, while subscribers may lack ticket/project access.
    let mut event_movement = movement.clone();
    if matches!(
        movement.kind.as_str(),
        "consume" | "consume_reverse" | "credit_restock"
    ) {
        event_movement.cost_minor = None;
        event_movement.base_cost_minor = None;
    }
    if movement.kind == "consume_reverse" {
        let reversed = sqlx::query!(
            r#"SELECT reverses_movement_id FROM stock_movements
                WHERE org_id = $1 AND id = $2"#,
            org_id,
            movement.id,
        )
        .fetch_optional(&mut *ctx.tx)
        .await?
        .and_then(|row| row.reverses_movement_id);
        event_movement.note = reversed.map(|id| format!("reversal of movement {id}"));
    }
    // The org-wide stream cannot apply client visibility, so a project draw
    // tied to a restricted client travels without the project anchor.
    if let Some(project_id) = movement.project_id {
        let restricted = sqlx::query_scalar!(
            r#"SELECT EXISTS (
                 SELECT 1
                   FROM projects p
                   JOIN clients c ON c.org_id = p.org_id AND c.id = p.client_id
                  WHERE p.org_id = $1 AND p.id = $2
                    AND c.restricted_to <> '[]'::jsonb
               )"#,
            org_id,
            project_id,
        )
        .fetch_one(&mut *ctx.tx)
        .await?
        .unwrap_or(false);
        if restricted {
            event_movement.project_id = None;
        }
    }
    ctx.emit(
        core_domain::events::types::STOCK_MOVEMENT_RECORDED,
        "stock_movement",
        Some(movement.id.to_string().as_str()),
        &serde_json::to_value(core_domain::events::StockMovementRecorded {
            movement: event_movement,
        })
        .unwrap_or_else(|_| serde_json::json!({})),
    )
    .await?;
    Ok(())
}

// --- items / locations handlers --------------------------------------------

/// GET /api/stock-items.
#[utoipa::path(
    operation_id = "stock_items_list",
    get,
    path = "/api/stock-items",
    tag = "commercial",
    security(("bearer" = [])),
    params(StockItemListQuery),
    responses((status = 200, body = [StockItemView]))
)]
pub async fn list_items(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Query(q): axum::extract::Query<StockItemListQuery>,
) -> ApiResult<Json<Vec<StockItemView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let only_active = q.active == Some(true);
    let limit = q.limit.unwrap_or(LIST_LIMIT).min(LIST_LIMIT);

    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;

    let unit = crate::weight::org_weight_unit(&mut tx, authed.principal.user.org_id).await?;
    let items = core_db::stock::list_stock_items(
        &mut tx,
        authed.principal.user.org_id,
        q.search.as_deref(),
        only_active,
        limit,
    )
    .await?;
    let financial = financial_read(&authed);
    let views: Vec<StockItemView> = items
        .into_iter()
        .map(|item| StockItemView::view(item, financial, unit))
        .collect();
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(views))
}

/// GET /api/stock-items/{id}.
#[utoipa::path(
    operation_id = "stock_items_get",
    get,
    path = "/api/stock-items/{id}",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = StockItemView),
        (status = 404, description = "not visible in scope")
    )
)]
pub async fn get_item(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
) -> ApiResult<Json<StockItemView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;

    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let item = core_db::stock::get_stock_item(&mut *tx, authed.principal.user.org_id, id).await?;
    let unit = crate::weight::org_weight_unit(&mut tx, authed.principal.user.org_id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(StockItemView::view(
        item,
        financial_read(&authed),
        unit,
    )))
}

/// POST /api/stock-items — create through the instant-first write path.
#[utoipa::path(
    operation_id = "stock_items_create",
    post,
    path = "/api/stock-items",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = CreateStockItemRequest,
    responses(
        (status = 200, body = StockItemMutationResponse),
        (status = 409, description = "SKU already exists or idempotency key reused"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn create_item(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<CreateStockItemRequest>,
) -> ApiResult<Json<StockItemMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Create))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let financial = financial_read(&authed);
    let weight_ng = crate::weight::resolve_mass_input(req.weight.as_ref(), None, "weight")?;
    let item = StockItem {
        id: Uuid::now_v7(),
        org_id,
        name: req.name.trim().to_string(),
        sku: req.sku.clone(),
        catalog_item_id: req.catalog_item_id,
        part_number: req.part_number.clone(),
        kind: req.kind.clone(),
        is_tool: req.is_tool,
        unit: req.unit.clone(),
        currency: req.currency.clone(),
        last_unit_cost_minor: None,
        weight_ng,
        active: true,
        created_by: Some(user_id),
        created_at: Utc::now(),
        updated_at: Utc::now(),
    };

    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: ENTITY,
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        // New stock items enforce the document-currency rule; existing rows
        // only keep their stored currency compatible on update.
        core_domain::money::CurrencyCode::new_document(&item.currency).map_err(ApiError::from)?;
        item.validate().map_err(ApiError::from)?;
        let unit = crate::weight::org_weight_unit(&mut ctx.tx, org_id).await?;
        core_db::stock::insert_stock_item(&mut *ctx.tx, &item)
            .await
            .map_err(sku_conflict)?;
        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: ENTITY,
                entity_id: item.id,
                version: req.instant.version,
            },
        )
        .await?;
        ctx.emit(
            core_domain::events::types::STOCK_ITEM_CREATED,
            ENTITY,
            Some(item.id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::StockItemCreated { item: item.clone() })
                .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: "stock.item_created".into(),
                entity_type: Some(ENTITY.into()),
                entity_id: Some(item.id.to_string()),
                detail: serde_json::json!({
                    "name": item.name,
                    "sku": item.sku,
                    "kind": item.kind,
                    "unit": item.unit,
                }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;
        let view = StockItemView::view(item.clone(), financial, unit);
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY,
                entity_id: item.id,
                op: "create",
                seq: write_seq,
                before: None,
                after: serde_json::to_value(&item).unwrap_or(Value::Null),
                updated_at: item.updated_at,
                key: key.as_deref(),
                payload: &view,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(StockItemMutationResponse {
                item: view,
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

/// PATCH /api/stock-items/{id} — absent fields keep their value.
#[utoipa::path(
    operation_id = "stock_items_update",
    patch,
    path = "/api/stock-items/{id}",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = UpdateStockItemRequest,
    responses(
        (status = 200, body = StockItemMutationResponse),
        (status = 404, description = "not visible in scope"),
        (status = 409, description = "SKU already exists, version conflict, or idempotency key reused"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn update_item(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
    axum::extract::Json(req): axum::extract::Json<UpdateStockItemRequest>,
) -> ApiResult<Json<StockItemMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let financial = financial_read(&authed);
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();
    let no_legacy: Option<Option<i64>> = None;
    let weight_change = crate::weight::resolve_mass_patch(&req.weight, &no_legacy, "weight")?;

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: ENTITY,
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        let unit = crate::weight::org_weight_unit(&mut ctx.tx, org_id).await?;
        // Lock the row before reading it so a PATCH that omits a field cannot
        // write back a stale copy of another concurrent PATCH's change.
        sqlx::query_scalar!(
            r#"SELECT id FROM stock_items WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
            org_id,
            id,
        )
        .fetch_optional(&mut *ctx.tx)
        .await?
        .ok_or_else(|| instant::mutation_scope_err(ApiError::from(core_db::DbError::NotFound)))?;
        let before = core_db::stock::get_stock_item(&mut *ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let mut item = before.clone();
        if let Some(name) = &req.name {
            item.name = name.trim().to_string();
        }
        if let Some(sku) = &req.sku {
            item.sku = sku.clone();
        }
        if let Some(catalog_item_id) = req.catalog_item_id {
            item.catalog_item_id = Some(catalog_item_id);
        }
        if let Some(part_number) = &req.part_number {
            item.part_number = part_number.clone();
        }
        if let Some(kind) = &req.kind {
            item.kind = kind.clone();
        }
        if let Some(is_tool) = req.is_tool {
            item.is_tool = is_tool;
        }
        if let Some(unit) = &req.unit {
            item.unit = unit.clone();
        }
        if let Some(change) = weight_change {
            item.weight_ng = change;
        }
        if let Some(active) = req.active {
            item.active = active;
        }
        item.updated_at = Utc::now();
        item.validate().map_err(ApiError::from)?;
        core_db::stock::update_stock_item(&mut *ctx.tx, &item)
            .await
            .map_err(sku_conflict)?;
        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: ENTITY,
                entity_id: id,
                version: req.instant.version,
            },
        )
        .await?;
        ctx.emit(
            core_domain::events::types::STOCK_ITEM_UPDATED,
            ENTITY,
            Some(id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::StockItemUpdated { item: item.clone() })
                .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: "stock.item_updated".into(),
                entity_type: Some(ENTITY.into()),
                entity_id: Some(id.to_string()),
                detail: serde_json::json!({
                    "name": item.name,
                    "active": item.active,
                }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;
        let view = StockItemView::view(item.clone(), financial, unit);
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY,
                entity_id: id,
                op: "update",
                seq: write_seq,
                before: Some(serde_json::to_value(&before).unwrap_or(Value::Null)),
                after: serde_json::to_value(&item).unwrap_or(Value::Null),
                updated_at: item.updated_at,
                key: key.as_deref(),
                payload: &view,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(StockItemMutationResponse {
                item: view,
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

/// POST /api/stock-items/{id}/archive — archival is a flag.
#[utoipa::path(
    operation_id = "stock_items_archive",
    post,
    path = "/api/stock-items/{id}/archive",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = ArchiveStockItemRequest,
    responses(
        (status = 200, body = StockItemMutationResponse),
        (status = 404, description = "not visible in scope")
    )
)]
pub async fn archive_item(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
    axum::extract::Json(req): axum::extract::Json<ArchiveStockItemRequest>,
) -> ApiResult<Json<StockItemMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let financial = financial_read(&authed);
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: ENTITY,
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        let unit = crate::weight::org_weight_unit(&mut ctx.tx, org_id).await?;
        let before = core_db::stock::get_stock_item(&mut *ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        core_db::stock::archive_stock_item(&mut *ctx.tx, org_id, id).await?;
        let mut after = before.clone();
        after.active = false;
        after.updated_at = Utc::now();
        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: ENTITY,
                entity_id: id,
                version: req.instant.version,
            },
        )
        .await?;
        ctx.emit(
            core_domain::events::types::STOCK_ITEM_ARCHIVED,
            ENTITY,
            Some(id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::StockItemArchived {
                item_id: id,
                name: before.name.clone(),
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: "stock.item_archived".into(),
                entity_type: Some(ENTITY.into()),
                entity_id: Some(id.to_string()),
                detail: serde_json::json!({ "name": before.name }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;
        let view = StockItemView::view(after.clone(), financial, unit);
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY,
                entity_id: id,
                op: "archive",
                seq: write_seq,
                before: Some(serde_json::to_value(&before).unwrap_or(Value::Null)),
                after: serde_json::to_value(&after).unwrap_or(Value::Null),
                updated_at: after.updated_at,
                key: key.as_deref(),
                payload: &view,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(StockItemMutationResponse {
                item: view,
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

// --- the ledger legs -----------------------------------------------------------

/// Resolves a project a direct stock draw names in this org and applies the
/// caller's project/client visibility gate, the same restriction the project
/// reads apply. A foreign or restricted project is invisible, not a leak.
pub(crate) async fn project_for_stock_draw(
    conn: &mut sqlx::PgConnection,
    principal: &core_domain::entities::Principal,
    org_id: Uuid,
    project_id: Uuid,
) -> ApiResult<core_domain::entities::Project> {
    require_permission(
        principal,
        Permission::Matrix {
            module: Module::Projects,
            action: Action::View,
        },
    )?;
    let project = core_db::projects::get_project(&mut *conn, org_id, project_id).await?;
    if let Some(client_id) = project.client_id {
        crate::routes::clients::require_client_visible(&mut *conn, org_id, client_id, principal)
            .await?;
    }
    Ok(project)
}

/// Refreshes a replayed movement response against current state: masks a
/// project anchor the caller can no longer see (movement and stored mutation
/// snapshot) and recomputes reversal/invoice/credit metadata. The write is not
/// reapplied, so a replay after a reversal or credit never advertises a stale
/// `can_reverse` or old disposition flags.
async fn refresh_replay_movement(
    conn: &mut sqlx::PgConnection,
    principal: &core_domain::entities::Principal,
    org_id: Uuid,
    mut stored: Value,
) -> ApiResult<Value> {
    let Some(movement_id) = stored
        .pointer("/movement/id")
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok())
    else {
        return Ok(stored);
    };
    let kind = stored
        .pointer("/movement/kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let reverses_movement_id = stored
        .pointer("/movement/reverses_movement_id")
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok());
    let reasons = if kind == "consume_reverse" {
        core_db::stock::reversal_reasons(conn, org_id, &[movement_id]).await?
    } else {
        std::collections::HashMap::new()
    };
    let project_id = stored
        .pointer("/movement/project_id")
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok());
    let ticket_id = stored
        .pointer("/movement/ticket_id")
        .and_then(Value::as_str)
        .and_then(|raw| Uuid::parse_str(raw).ok());
    let can_view_projects = check(
        &principal.permissions,
        Permission::Matrix {
            module: Module::Projects,
            action: Action::View,
        },
    )
    .is_allowed();
    let hidden_project = if let Some(project_id) = project_id {
        if !can_view_projects {
            true
        } else {
            let hidden = core_db::stock::hidden_projects_for_scope(
                conn,
                org_id,
                core_db::purchasing::ClientScope {
                    viewer_id: principal.user.id,
                    sees_every_client: principal.is_owner_or_admin(),
                },
                &[project_id],
            )
            .await?;
            hidden.contains(&project_id)
        }
    } else {
        false
    };
    let ticket_visible = if let Some(ticket_id) = ticket_id {
        crate::routes::board_access::visible_ticket_ids(conn, principal, org_id, &[ticket_id])
            .await?
            .contains(&ticket_id)
    } else {
        true
    };
    let states = core_db::stock::movement_reversal_states(conn, org_id, &[movement_id]).await?;
    let state = states.get(&movement_id);
    let reverse_id = state
        .and_then(|state| state.reverses_movement_id)
        .or(reverses_movement_id);
    let financial = check(&principal.permissions, Permission::ViewFinancials).is_allowed();
    let can_attempt =
        financial && check(&principal.permissions, commercial(Action::Edit)).is_allowed();
    let parent_visible = !hidden_project && ticket_visible;
    if let Some(movement) = stored.get_mut("movement").and_then(Value::as_object_mut) {
        if let Some(state) = state {
            movement.insert(
                "reverses_movement_id".into(),
                state
                    .reverses_movement_id
                    .map(|id| serde_json::json!(id.to_string()))
                    .unwrap_or(Value::Null),
            );
            movement.insert(
                "reversed_by_movement_id".into(),
                state
                    .reversed_by_movement_id
                    .map(|id| serde_json::json!(id.to_string()))
                    .unwrap_or(Value::Null),
            );
            movement.insert(
                "cost_line_invoiced".into(),
                serde_json::json!(state.cost_line_invoiced),
            );
            movement.insert(
                "cost_line_credited".into(),
                serde_json::json!(state.cost_line_credited),
            );
        }
        if kind == "consume_reverse" {
            if !parent_visible {
                movement.insert(
                    "note".into(),
                    reverse_id
                        .map(|id| Value::String(format!("reversal of movement {id}")))
                        .unwrap_or(Value::Null),
                );
            } else if let (Some(reason), Some(reverse_id)) = (reasons.get(&movement_id), reverse_id)
            {
                movement.insert(
                    "note".into(),
                    Value::String(format!("{reason} (reversal of movement {reverse_id})")),
                );
            }
        }
        let current_kind = movement
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let can_reverse = current_kind == "consume"
            && can_attempt
            && state.is_some_and(|state| {
                state.reversed_by_movement_id.is_none()
                    && !state.cost_line_invoiced
                    && !state.cost_line_credited
                    && state.unit_reversible
            })
            && project_id.is_none_or(|_| can_view_projects && !hidden_project)
            && ticket_visible;
        movement.insert("can_reverse".into(), serde_json::json!(can_reverse));
    }
    if !parent_visible {
        let generated = reverse_id.map(|id| format!("reversal of movement {id}"));
        if let Some(movement) = stored.get_mut("movement").and_then(Value::as_object_mut) {
            if hidden_project {
                movement.insert("project_id".into(), Value::Null);
            }
            if kind == "consume_reverse" {
                movement.insert(
                    "note".into(),
                    generated.clone().map(Value::String).unwrap_or(Value::Null),
                );
            }
        }
        if let Some(mutation) = stored.get_mut("mutation").and_then(Value::as_object_mut) {
            for key in ["before", "after"] {
                if let Some(snapshot) = mutation.get_mut(key).and_then(Value::as_object_mut) {
                    if hidden_project && snapshot.contains_key("project_id") {
                        snapshot.insert("project_id".into(), Value::Null);
                    }
                    if kind == "consume_reverse" && snapshot.contains_key("note") {
                        snapshot.insert(
                            "note".into(),
                            generated.clone().map(Value::String).unwrap_or(Value::Null),
                        );
                    }
                }
            }
        }
    }
    Ok(stored)
}

/// The single parent a consumption charges, resolved before the movement is
/// written so the ledger row and the cost line land in one transaction.
#[derive(Debug, Clone, Copy)]
enum ConsumeParent {
    Ticket(Uuid),
    Project(Uuid),
}

/// What a consumption charges to its ticket or project, resolved before the
/// movement is written so the ledger row and the cost line land in one
/// transaction.
#[derive(Debug, Clone, Copy)]
struct ConsumeBill {
    parent: ConsumeParent,
    billable: bool,
}

impl ConsumeBill {
    fn ticket_id(self) -> Option<Uuid> {
        match self.parent {
            ConsumeParent::Ticket(id) => Some(id),
            ConsumeParent::Project(_) => None,
        }
    }

    fn project_id(self) -> Option<Uuid> {
        match self.parent {
            ConsumeParent::Ticket(_) => None,
            ConsumeParent::Project(id) => Some(id),
        }
    }
}

/// The leg-specific extras an append can carry: the serial a receive tracks,
/// the unit a sale-side withdrawal takes, and the bill a consumption writes.
#[derive(Default)]
struct LedgerExtras {
    serial_number: Option<String>,
    sale_side_serial: Option<Uuid>,
    bill: Option<ConsumeBill>,
}

/// Shared leg body: claim → item load → ledger append + consequence →
/// low-stock notification + events + audit → instant record. One commit
/// per call; the traceability row is written exactly once.
#[allow(clippy::too_many_arguments)]
async fn ledger_apply(
    state: AppState,
    extensions: Extensions,
    op: &'static str,
    fingerprint: Value,
    key: Option<String>,
    m: core_domain::entities::StockMovement,
    // The leg's own extras. `sale_side_serial` is the unit a sale-side
    // withdrawal takes out, when there is one: the custody recheck runs in this
    // transaction, against a locked row, so a commission that lands between a
    // preflight read and the write cannot be missed. Pool issue and the other
    // legs pass None. `bill` is a consumption that puts money on a ticket or a
    // project; every other leg passes None.
    extras: LedgerExtras,
) -> ApiResult<Json<MovementMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let financial = financial_read(&authed);

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: "stock_movement",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            let stored = refresh_replay_movement(&mut ctx.tx, &authed.principal, org_id, stored).await?;
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }

        let item = core_db::stock::get_stock_item(&mut *ctx.tx, org_id, m.stock_item_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if !item.active {
            return Err(ApiError::Conflict(format!(
                "stock item {} is archived",
                m.stock_item_id
            )));
        }
        let mut movement = m;
        // The row is locked before the price is read: a receipt that commits a
        // new unit cost between this read and the decrement would otherwise
        // charge the old cost for stock the receipt added. `FOR NO KEY UPDATE`
        // serializes with that roll-up without blocking the `FOR KEY SHARE`
        // that a movement's item foreign key takes, and it is the same mode
        // `upsert_serial` takes on this row. The order is item, then serial,
        // then the level rows — the order a serialized receipt uses — so no
        // cycle closes with a receipt of the same unit.
        let bill_unit_cost = if extras.bill.is_some() {
            let locked = sqlx::query_scalar!(
                r#"SELECT last_unit_cost_minor FROM stock_items
                    WHERE org_id = $1 AND id = $2 FOR NO KEY UPDATE"#,
                org_id,
                movement.stock_item_id,
            )
            .fetch_one(&mut *ctx.tx)
            .await?;
            match (locked, extras.bill.as_ref().is_some_and(|bill| bill.billable)) {
                (Some(unit), _) => Some(unit),
                // A billable use with no stocked cost would write a zero-value
                // charge: the job's cost is silently understated and the
                // invoice run sees a free line.
                (None, true) => {
                    return Err(ApiError::Conflict(
                        "this item has no stocked cost; receive it with a unit cost or record the use as not billable"
                            .into(),
                    ))
                }
                (None, false) => Some(0),
            }
        } else {
            None
        };
        if let Some(unit) = bill_unit_cost {
            movement.cost_minor = Some(unit);
        }
        // A withdrawal takes a unit out of saleable stock, and a pool unit is
        // not saleable. Lock the serial here, in the writing transaction, and
        // read its class under that lock: the class-movement trigger takes the
        // same row lock, so a commission either commits before this read or
        // waits for this write.
        if let Some(serial_id) = extras.sale_side_serial {
            let class = sqlx::query_scalar!(
                r#"SELECT custody_class AS "custody_class!" FROM stock_serials
                    WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
                org_id,
                serial_id
            )
            .fetch_optional(&mut *ctx.tx)
            .await?;
            if class.as_deref() == Some("rental_out") {
                return Err(ApiError::Conflict(
                    "that unit is in the rental pool; decommission it before withdrawing it as sale stock"
                        .into(),
                ));
            }
        }

        // A consumption names a ticket in this org, on a board the caller can
        // see, or a project in this org the caller can see. The same checks
        // the manual cost and project reads make, inside the writing
        // transaction, so a foreign parent id cannot anchor a cost line.
        if let Some(bill) = &extras.bill {
            match bill.parent {
                ConsumeParent::Ticket(ticket_id) => {
                    crate::routes::costs::ticket_for_board_check(
                        &mut ctx.tx,
                        &authed.principal,
                        org_id,
                        ticket_id,
                        BoardOp::View,
                    )
                    .await?;
                }
                ConsumeParent::Project(project_id) => {
                    project_for_stock_draw(&mut ctx.tx, &authed.principal, org_id, project_id)
                        .await?;
                }
            }
        }

        // Price a consumption from the stocked cost. `cost_minor` is a unit
        // cost on this table (a receive stores its unit cost there), and the
        // direction of the money is the sign of the quantity, so the unit stays
        // positive and the ticket line multiplies it by the quantity.
        //
        movement.currency = Some(item.currency.clone());
        movement.created_by = Some(user_id);
        movement.created_at = Utc::now();

        // ADR 0002 inventory-receipt FX lock: only a RECEIVE whose cost
        // currency differs from the org base freezes the snapshot; the
        // ledger row carries it forever after (read-time conversion only).
        if movement.kind == "receive" {
            if let Some(cost) = movement.cost_minor {
                let today = movement.created_at.date_naive();
                let currency = item.currency.clone();
                movement.currency = Some(currency.clone());
                let locked =
                    crate::routes::fx::lock_snapshot(&mut ctx.tx, org_id, cost, &currency, today)
                        .await?;
                if let Some(snap) = locked {
                    movement.fx_rate_used = Some(snap.rate_used);
                    movement.fx_rate_date = Some(snap.rate_date);
                    movement.fx_source = Some(snap.source);
                    movement.base_cost_minor = Some(snap.base_amount_minor);
                }
            }
        }

        // A zero-rated consumption is stock-only: it writes the movement and
        // no line, so the job's costs stay where they were. A billable one
        // writes the line it can be invoiced from. Both ids are minted before
        // either row is written: the line names the movement as its source,
        // the movement names the line as its cost.
        let line_id = extras
            .bill
            .as_ref()
            .filter(|bill| bill.billable)
            .map(|_| Uuid::now_v7());
        // A consumable is anonymous, a serialized unit is not: the line names
        // the unit it consumed, so a reader can identify it from the job.
        let serial_label = if let Some(serial_id) = movement.serial_id {
            let number = sqlx::query_scalar!(
                r#"SELECT serial_number FROM stock_serials WHERE org_id = $1 AND id = $2"#,
                org_id,
                serial_id,
            )
            .fetch_optional(&mut *ctx.tx)
            .await?;
            number.map(|n| format!(" (SN {n})")).unwrap_or_default()
        } else {
            String::new()
        };
        if let (Some(bill), Some(line_id), Some(unit)) = (&extras.bill, line_id, bill_unit_cost) {
            core_db::costs::insert_sourced_cost_line(
                &mut ctx.tx,
                &core_domain::entities::TicketCostLine {
                    id: line_id,
                    org_id,
                    ticket_id: bill.ticket_id(),
                    project_id: bill.project_id(),
                    kind: core_domain::entities::CostLineKind::Parts,
                    description: format!(
                        "Consumed {}{} × {}",
                        item.name,
                        serial_label,
                        (movement.qty_milli.unsigned_abs() as f64) / 1000.0
                    ),
                    quantity: (movement.qty_milli.unsigned_abs() as f64) / 1000.0,
                    unit_cost_minor: unit,
                    currency: item.currency.clone(),
                    billable: true,
                    fx_rate_used: None,
                    fx_rate_date: None,
                    fx_source: None,
                    base_amount_minor: None,
                    invoice_line_id: None,
                    created_by: Some(user_id),
                    created_at: movement.created_at,
                    updated_at: movement.created_at,
                },
                "stock_movement",
                movement.id,
                Some("inventory"),
            )
            .await?;
        }

        // The row is append-only, so the movement names its cost line in the
        // INSERT itself. The line goes in first: its id is the foreign key the
        // movement carries, and the line's own source_id is the movement id,
        // which is minted before either write.
        let input = core_db::stock::LedgerInput {
            movement: movement.clone(),
            item_name: item.name.clone(),
            item_kind: item.kind.clone(),
            serial_number: extras.serial_number,
        };
        let ledger_out = core_db::stock::record_movement_linked(
            &mut ctx.tx,
            &input,
            core_db::stock::MovementLinks {
                cost_line_id: line_id,
                reverses_movement_id: None,
                credit_line_id: None,
            },
        )
        .await?;
        let movement = ledger_out.movement;

        emit_movement_side_effects(&mut ctx, org_id, &movement, ledger_out.low.as_ref()).await?;

        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: "stock_movement",
                entity_id: movement.id,
                version: None,
            },
        )
        .await?;

        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: format!("stock.{op}"),
                entity_type: Some("stock_movement".into()),
                entity_id: Some(movement.id.to_string()),
                detail: serde_json::json!({
                    "item_id": movement.stock_item_id,
                    "kind": movement.kind,
                    "qty_milli": movement.qty_milli,
                }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;

        // The replay payload is the response body without `mutation` (the
        // framework injects that), so a same-key retry deserializes back into
        // `MovementMutationResponse` instead of failing on a missing `movement`.
        let ticket_visible = match movement.ticket_id {
            Some(ticket_id) => crate::routes::board_access::visible_ticket_ids(
                &mut ctx.tx,
                &authed.principal,
                org_id,
                &[ticket_id],
            )
            .await?
            .contains(&ticket_id),
            None => true,
        };
        let mut response_movement = mv_view(movement.clone(), financial);
        response_movement.can_reverse = movement.kind == "consume"
            && financial
            && check(&authed.principal.permissions, commercial(Action::Edit)).is_allowed()
            && ticket_visible;
        let payload = serde_json::json!({ "movement": &response_movement });
        // `mutation.after` is the entity snapshot, and it reaches the caller
        // and the replay store. Money stays out of it for a caller without the
        // financial read, exactly as the movement view masks it; the ledger row
        // and the cost line keep the real amounts.
        let mut after = serde_json::to_value(&movement).unwrap_or(Value::Null);
        if !financial {
            if let Some(map) = after.as_object_mut() {
                for field in [
                    "cost_minor",
                    "base_cost_minor",
                    "fx_rate_used",
                    "fx_rate_date",
                    "fx_source",
                ] {
                    map.insert(field.to_string(), Value::Null);
                }
            }
        }
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: "stock_movement",
                entity_id: movement.id,
                op,
                seq: write_seq,
                before: None,
                after,
                updated_at: movement.created_at,
                key: key.as_deref(),
                payload: &payload,
                provenance: Default::default(),
            },
        )
        .await?;

        Ok((
            ctx,
            MutationOutcome::Applied(MovementMutationResponse {
                movement: response_movement,
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

async fn item_kind(
    state: &AppState,
    extensions: &Extensions,
    item_id: Uuid,
) -> ApiResult<(String, String)> {
    let authed = authed::<crate::auth::AuthedUser>(extensions)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, user_id)
        .await
        .map_err(ApiError::from)?;
    let item = core_db::stock::get_stock_item(&mut *tx, org_id, item_id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok((item.kind, item.currency))
}

fn require_pos(qty: i64, what: &str) -> ApiResult<()> {
    if qty <= 0 {
        return Err(ApiError::Validation(format!("{what} must be positive")));
    }
    Ok(())
}

fn as_serial_number(req_serial_numbers: Option<Vec<String>>) -> Option<String> {
    req_serial_numbers
        .and_then(|v| v.into_iter().next())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// POST /api/stock/receive — a positive leg into ONE location. Serialized
/// items move one physical unit per ledger row (exactly one serial).
#[utoipa::path(
    operation_id = "stock_receive",
    post,
    path = "/api/stock/receive",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = ReceiveRequest,
    responses(
        (status = 200, body = MovementMutationResponse),
        (status = 404, description = "item or location not visible in scope"),
        (status = 409, description = "idempotency key reused, item archived, or invalid movement"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn receive(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<ReceiveRequest>,
) -> ApiResult<Json<MovementMutationResponse>> {
    require_pos(req.qty_milli, "receive quantity")?;
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, Permission::MoveStock)?;
    let org_id = authed.principal.user.org_id;
    let (kind, _currency) = item_kind(&state, &extensions, req.item_id).await?;
    let serialized = kind == "serialized";

    let mut serial_number: Option<String> = None;
    let qty_milli = if serialized {
        serial_number = Some(as_serial_number(req.serial_numbers.clone()).ok_or_else(|| {
            ApiError::Validation("a serialized receive must carry one serial".into())
        })?);
        if req.serial_numbers.as_ref().map_or(0, Vec::len) != 1 {
            return Err(ApiError::Validation(
                "pass exactly one serial per serialized receive".into(),
            ));
        }
        1000
    } else {
        if req.serial_numbers.is_some() {
            return Err(ApiError::Validation(
                "a consumable receive must not carry serials".into(),
            ));
        }
        req.qty_milli
    };
    if let Some(cost) = req.unit_cost_minor {
        if cost < 0 {
            return Err(ApiError::Validation(
                "unit cost must not be negative".into(),
            ));
        }
    }

    let movement = core_domain::entities::StockMovement {
        id: Uuid::now_v7(),
        org_id,
        stock_item_id: req.item_id,
        kind: "receive".into(),
        from_location_id: None,
        to_location_id: Some(req.location_id),
        qty_milli,
        cost_minor: req.unit_cost_minor,
        currency: None,
        fx_rate_used: None,
        fx_rate_date: None,
        fx_source: None,
        base_cost_minor: None,
        serial_id: None,
        client_id: None,
        ticket_id: req.ticket_id,
        project_id: None,
        carrier: None,
        tracking_ref: None,
        note: req.note.clone(),
        created_by: None,
        created_at: Utc::now(),
    };
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    ledger_apply(
        state,
        extensions,
        "receive",
        fingerprint,
        req.instant.idempotency_key.clone(),
        movement,
        LedgerExtras {
            serial_number,
            ..Default::default()
        },
    )
    .await
}

fn require_serialized_consistent(
    serialized: bool,
    serial_id: &Option<Uuid>,
    what: &str,
) -> ApiResult<()> {
    if serialized != serial_id.is_some() {
        return Err(ApiError::Validation(if serialized {
            format!("a serialized {what} must carry the unit's serial_id")
        } else {
            format!("a consumable {what} must not carry a serial_id")
        }));
    }
    Ok(())
}

fn authed_principal(extensions: &Extensions) -> ApiResult<(core_domain::ids::OrgId, Uuid, bool)> {
    let authed = authed::<crate::auth::AuthedUser>(extensions)?;
    // Every movement that rides this helper (consume, adjust, transfer,
    // ship_out) changes quantity and, through unit cost, inventory value.
    // The grant is `stock:move` — the on-site parts permission a technician
    // holds — not the `commercial:edit` that gates item and location CRUD.
    require_permission(&authed.principal, Permission::MoveStock)?;
    let financial = financial_read(&authed);
    Ok((
        authed.principal.user.org_id,
        authed.principal.user.id,
        financial,
    ))
}

/// POST /api/stock/consume — the OUT leg charging a ticket's job or a
/// project directly. Send at most one of `ticket_id` and `project_id`;
/// neither keeps the stock-only, no-cost-line behaviour.
#[utoipa::path(
    operation_id = "stock_consume",
    post,
    path = "/api/stock/consume",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = ConsumeRequest,
    responses(
        (status = 200, body = MovementMutationResponse),
        (status = 404, description = "item, location, ticket or project not visible in scope"),
        (status = 409, description = "insufficient stock or invalid movement"),
        (status = 422, description = "validation failure (qty_milli must be positive, or both ticket_id and project_id set)")
    )
)]
pub async fn consume(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<ConsumeRequest>,
) -> ApiResult<Json<MovementMutationResponse>> {
    require_pos(req.qty_milli, "consume quantity")?;
    if req.ticket_id.is_some() && req.project_id.is_some() {
        return Err(ApiError::Validation(
            "a consumption charges a ticket or a project, not both".into(),
        ));
    }
    let (org_id, _user_id, _financial) = authed_principal(&extensions)?;
    let (kind, _currency) = item_kind(&state, &extensions, req.item_id).await?;
    let serialized = kind == "serialized";
    require_serialized_consistent(serialized, &req.serial_id, "consume")?;
    let qty_milli = if serialized { 1000 } else { req.qty_milli };
    // A dispatcher who consumes a part does not need to see money: the line is
    // priced by the shelf, not typed. Reading it still needs the financial
    // permission, so the cost stays invisible to them and the response masks
    // it in both `movement` and `mutation.after`.
    let billable = req.billable.unwrap_or(true);
    let bill = match req.ticket_id {
        Some(ticket_id) => Some(ConsumeBill {
            parent: ConsumeParent::Ticket(ticket_id),
            billable,
        }),
        None => req.project_id.map(|project_id| ConsumeBill {
            parent: ConsumeParent::Project(project_id),
            billable,
        }),
    };

    let movement = core_domain::entities::StockMovement {
        id: Uuid::now_v7(),
        org_id,
        stock_item_id: req.item_id,
        kind: "consume".into(),
        from_location_id: Some(req.location_id),
        to_location_id: None,
        qty_milli: -qty_milli,
        cost_minor: None,
        currency: None,
        fx_rate_used: None,
        fx_rate_date: None,
        fx_source: None,
        base_cost_minor: None,
        serial_id: req.serial_id,
        client_id: None,
        ticket_id: req.ticket_id,
        project_id: req.project_id,
        carrier: None,
        tracking_ref: None,
        note: req.note.clone(),
        created_by: None,
        created_at: Utc::now(),
    };
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    ledger_apply(
        state,
        extensions,
        "consume",
        fingerprint,
        req.instant.idempotency_key.clone(),
        movement,
        LedgerExtras {
            sale_side_serial: req.serial_id,
            bill,
            ..Default::default()
        },
    )
    .await
}

/// POST /api/stock/adjust — the signed counter-fix (NO serialized items;
/// move the unit instead).
#[utoipa::path(
    operation_id = "stock_adjust",
    post,
    path = "/api/stock/adjust",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = AdjustRequest,
    responses(
        (status = 200, body = MovementMutationResponse),
        (status = 404, description = "item or location not visible in scope"),
        (status = 409, description = "insufficient stock or serialized item"),
        (status = 422, description = "validation failure (delta must be non-zero)")
    )
)]
pub async fn adjust(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<AdjustRequest>,
) -> ApiResult<Json<MovementMutationResponse>> {
    if req.qty_milli == 0 {
        return Err(ApiError::Validation("adjust delta must be non-zero".into()));
    }
    let (org_id, _user_id, _financial) = authed_principal(&extensions)?;
    let (kind, _currency) = item_kind(&state, &extensions, req.item_id).await?;
    if kind == "serialized" {
        return Err(ApiError::Conflict(
            "adjust is not a serialized movement; move the unit instead".into(),
        ));
    }

    let movement = core_domain::entities::StockMovement {
        id: Uuid::now_v7(),
        org_id,
        stock_item_id: req.item_id,
        kind: "adjust".into(),
        from_location_id: if req.qty_milli < 0 {
            Some(req.location_id)
        } else {
            None
        },
        to_location_id: if req.qty_milli > 0 {
            Some(req.location_id)
        } else {
            None
        },
        qty_milli: req.qty_milli,
        cost_minor: None,
        currency: None,
        fx_rate_used: None,
        fx_rate_date: None,
        fx_source: None,
        base_cost_minor: None,
        serial_id: None,
        client_id: None,
        ticket_id: None,
        project_id: None,
        carrier: None,
        tracking_ref: None,
        note: req.note.clone(),
        created_by: None,
        created_at: Utc::now(),
    };
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    ledger_apply(
        state,
        extensions,
        "adjust",
        fingerprint,
        req.instant.idempotency_key.clone(),
        movement,
        LedgerExtras::default(),
    )
    .await
}

/// POST /api/stock/transfer — shrink one location, grow another.
#[utoipa::path(
    operation_id = "stock_transfer",
    post,
    path = "/api/stock/transfer",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = TransferRequest,
    responses(
        (status = 200, body = MovementMutationResponse),
        (status = 404, description = "item or location not visible in scope (rls_sparse)"),
        (status = 409, description = "insufficient stock or invalid movement"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn transfer(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<TransferRequest>,
) -> ApiResult<Json<MovementMutationResponse>> {
    require_pos(req.qty_milli, "transfer quantity")?;
    let (org_id, _user_id, _financial) = authed_principal(&extensions)?;
    let (kind, _currency) = item_kind(&state, &extensions, req.item_id).await?;
    let serialized = kind == "serialized";
    require_serialized_consistent(serialized, &req.serial_id, "transfer")?;
    let qty_milli = if serialized { 1000 } else { req.qty_milli };

    let movement = core_domain::entities::StockMovement {
        id: Uuid::now_v7(),
        org_id,
        stock_item_id: req.item_id,
        kind: "transfer".into(),
        from_location_id: Some(req.from_location_id),
        to_location_id: Some(req.to_location_id),
        qty_milli,
        cost_minor: None,
        currency: None,
        fx_rate_used: None,
        fx_rate_date: None,
        fx_source: None,
        base_cost_minor: None,
        serial_id: req.serial_id,
        client_id: None,
        ticket_id: None,
        project_id: None,
        carrier: None,
        tracking_ref: None,
        note: req.note.clone(),
        created_by: None,
        created_at: Utc::now(),
    };
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    ledger_apply(
        state,
        extensions,
        "transfer",
        fingerprint,
        req.instant.idempotency_key.clone(),
        movement,
        LedgerExtras::default(),
    )
    .await
}

/// POST /api/stock/ship-out — OUT to a client or an on-site job, with
/// optional carrier + tracking ref.
#[utoipa::path(
    operation_id = "stock_ship_out",
    post,
    path = "/api/stock/ship-out",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = ShipOutRequest,
    responses(
        (status = 200, body = MovementMutationResponse),
        (status = 409, description = "insufficient stock or invalid movement"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn ship_out(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<ShipOutRequest>,
) -> ApiResult<Json<MovementMutationResponse>> {
    require_pos(req.qty_milli, "ship-out quantity")?;
    if req.client_id.is_none() && req.ticket_id.is_none() {
        return Err(ApiError::Validation(
            "a ship-out needs a client or a ticket destination".into(),
        ));
    }
    let (org_id, _user_id, _financial) = authed_principal(&extensions)?;
    let (kind, _currency) = item_kind(&state, &extensions, req.item_id).await?;
    let serialized = kind == "serialized";
    require_serialized_consistent(serialized, &req.serial_id, "ship-out")?;
    let qty_milli = if serialized { 1000 } else { req.qty_milli };

    // Fingerprint BEFORE the request is consumed by movement below.
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();

    let movement = core_domain::entities::StockMovement {
        id: Uuid::now_v7(),
        org_id,
        stock_item_id: req.item_id,
        kind: "ship_out".into(),
        from_location_id: Some(req.location_id),
        to_location_id: None,
        qty_milli: -qty_milli,
        cost_minor: None,
        currency: None,
        fx_rate_used: None,
        fx_rate_date: None,
        fx_source: None,
        base_cost_minor: None,
        serial_id: req.serial_id,
        client_id: req.client_id,
        ticket_id: req.ticket_id,
        project_id: None,
        carrier: req.carrier,
        tracking_ref: req.tracking_ref,
        note: req.note.clone(),
        created_by: None,
        created_at: Utc::now(),
    };
    ledger_apply(
        state,
        extensions,
        "ship_out",
        fingerprint,
        key,
        movement,
        LedgerExtras {
            sale_side_serial: req.serial_id,
            ..Default::default()
        },
    )
    .await
}

/// POST /api/stock/levels/thresholds — min/max/reorder per (item,
/// location); NULL clears. Creates the level row on first touch, without
/// moving stock.
#[utoipa::path(
    operation_id = "stock_thresholds_set",
    post,
    path = "/api/stock/levels/thresholds",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = ThresholdsRequest,
    responses((status = 200, body = StockLevelView),
              (status = 404, description = "item or location not visible in scope"))
)]
pub async fn set_thresholds_route(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<ThresholdsRequest>,
) -> ApiResult<Json<StockLevelView>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Edit))?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    core_db::stock::get_stock_item(&mut *tx, org_id, req.item_id).await?;
    core_db::stock::get_stock_location(&mut *tx, org_id, req.location_id).await?;
    let level = core_db::stock::set_thresholds(
        &mut *tx,
        org_id,
        req.item_id,
        req.location_id,
        req.min_qty_milli,
        req.max_qty_milli,
        req.reorder_point_milli,
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(StockLevelView::from(level)))
}

/// POST thresholds response: the fresh threshold row.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct StockLevelView {
    #[schema(value_type = uuid::Uuid)]
    pub stock_item_id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub stock_location_id: Uuid,
    pub qty_milli: i64,
    #[schema(value_type = Option<i64>)]
    pub min_qty_milli: Option<i64>,
    #[schema(value_type = Option<i64>)]
    pub max_qty_milli: Option<i64>,
    #[schema(value_type = Option<i64>)]
    pub reorder_point_milli: Option<i64>,
    #[schema(value_type = String)]
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl From<core_domain::entities::StockLevel> for StockLevelView {
    fn from(l: core_domain::entities::StockLevel) -> Self {
        Self {
            stock_item_id: l.stock_item_id,
            stock_location_id: l.stock_location_id,
            qty_milli: l.qty_milli,
            min_qty_milli: l.min_qty_milli,
            max_qty_milli: l.max_qty_milli,
            reorder_point_milli: l.reorder_point_milli,
            updated_at: l.updated_at,
        }
    }
}

/// GET /api/stock/on-hand — the stock-on-hand read model.
#[utoipa::path(
    operation_id = "stock_on_hand",
    get,
    path = "/api/stock/on-hand",
    tag = "commercial",
    security(("bearer" = [])),
    params(OnHandQuery),
    responses((status = 200, body = [OnHandRow]))
)]
pub async fn on_hand(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Query(q): axum::extract::Query<OnHandQuery>,
) -> ApiResult<Json<Vec<OnHandRow>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let org_id = authed.principal.user.org_id;

    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let levels = core_db::stock::list_levels(
        &mut tx,
        org_id,
        q.item_id,
        q.location_id,
        q.limit.unwrap_or(LIST_LIMIT).clamp(1, LIST_LIMIT),
    )
    .await?;

    // `stock_levels` is the one definition of saleable quantity: a pool unit is
    // taken off the shelf's quantity when it is commissioned and put back when
    // it is decommissioned, so the read and the write agree and a pool unit is
    // never subtracted twice.

    let mut items: std::collections::HashMap<Uuid, (String, String, String)> =
        std::collections::HashMap::new();
    let mut locations: std::collections::HashMap<Uuid, (String, String)> =
        std::collections::HashMap::new();
    let mut rows = Vec::with_capacity(levels.len());
    for level in levels {
        let (item_name, item_kind, unit) = match items.get(&level.stock_item_id) {
            Some(hit) => hit.clone(),
            None => {
                let item =
                    core_db::stock::get_stock_item(&mut *tx, org_id, level.stock_item_id).await?;
                let hit = (item.name, item.kind, item.unit);
                items.insert(level.stock_item_id, hit.clone());
                hit
            }
        };
        let (location_name, location_kind) = match locations.get(&level.stock_location_id) {
            Some(hit) => hit.clone(),
            None => {
                let loc =
                    core_db::stock::get_stock_location(&mut *tx, org_id, level.stock_location_id)
                        .await?;
                let hit = (loc.name, loc.kind);
                locations.insert(level.stock_location_id, hit.clone());
                hit
            }
        };
        let low = match level.reorder_point_milli {
            Some(point) => level.qty_milli <= point,
            None => false,
        };
        if low && !q.low_only.unwrap_or(false) {
            // keep
        }
        if !q.low_only.unwrap_or(false) || low {
            rows.push(OnHandRow {
                stock_item_id: level.stock_item_id,
                item_name,
                item_kind,
                unit,
                stock_location_id: level.stock_location_id,
                location_name,
                location_kind,
                qty_milli: level.qty_milli,
                min_qty_milli: level.min_qty_milli,
                max_qty_milli: level.max_qty_milli,
                reorder_point_milli: level.reorder_point_milli,
                low,
            });
        }
    }
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(rows))
}

/// GET /api/stock/consumption-velocity — the outbound-rate read model.
#[utoipa::path(
    operation_id = "stock_consumption_velocity",
    get,
    path = "/api/stock/consumption-velocity",
    tag = "commercial",
    security(("bearer" = [])),
    params(VelocityQuery),
    responses((status = 200, body = [VelocityMutationless]))
)]
pub async fn consumption_velocity_route(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Query(q): axum::extract::Query<VelocityQuery>,
) -> ApiResult<Json<Vec<VelocityMutationless>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let org_id = authed.principal.user.org_id;
    let window_days = q.window_days.unwrap_or(30).clamp(1, 365);

    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let rows = core_db::stock::consumption_velocity(
        &mut tx,
        org_id,
        window_days.clamp(1, 365) as i32,
        q.limit.unwrap_or(LIST_LIMIT).clamp(1, LIST_LIMIT),
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(
        rows.into_iter()
            .map(|r| VelocityMutationless {
                stock_item_id: r.stock_item_id,
                item_name: r.item_name,
                unit: r.unit,
                consumed_milli: r.consumed_milli,
                avg_daily_milli: r.avg_daily_milli,
            })
            .collect(),
    ))
}

// --- traceability + serials reads -------------------------------------------

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct MovementListQuery {
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct SerialListQuery {
    #[serde(default)]
    pub location_id: Option<Uuid>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

/// GET /api/stock-items/{id}/movements — THE traceability ledger read.
#[utoipa::path(
    operation_id = "stock_item_movements",
    get,
    path = "/api/stock-items/{id}/movements",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path), MovementListQuery),
    responses((status = 200, body = [StockMovementView]), (status = 404, description = "the stock item does not exist or is not visible in this scope"))
)]
pub async fn item_movements(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
    axum::extract::Query(q): axum::extract::Query<MovementListQuery>,
) -> ApiResult<Json<Vec<StockMovementView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let financial = financial_read(&authed);
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    // The movements belong to one item; an absent item is 404, not an empty
    // ledger.
    core_db::stock::get_stock_item(&mut *tx, authed.principal.user.org_id, id).await?;
    let movements = core_db::stock::list_movements(
        &mut tx,
        authed.principal.user.org_id,
        id,
        q.limit.unwrap_or(LIST_LIMIT).clamp(1, LIST_LIMIT),
    )
    .await?;
    let movement_ids: Vec<Uuid> = movements.iter().map(|movement| movement.id).collect();
    let reversal_states = core_db::stock::movement_reversal_states(
        &mut tx,
        authed.principal.user.org_id,
        &movement_ids,
    )
    .await?;
    let reversal_reasons =
        core_db::stock::reversal_reasons(&mut tx, authed.principal.user.org_id, &movement_ids)
            .await?;
    let project_ids: Vec<Uuid> = movements
        .iter()
        .filter_map(|movement| movement.project_id)
        .collect();
    let hidden_projects = if project_ids.is_empty() {
        std::collections::HashSet::new()
    } else {
        core_db::stock::hidden_projects_for_scope(
            &mut tx,
            authed.principal.user.org_id,
            core_db::purchasing::ClientScope {
                viewer_id: authed.principal.user.id,
                sees_every_client: authed.principal.is_owner_or_admin(),
            },
            &project_ids,
        )
        .await?
    };
    let can_attempt =
        financial && check(&authed.principal.permissions, commercial(Action::Edit)).is_allowed();
    let can_view_projects = check(
        &authed.principal.permissions,
        Permission::Matrix {
            module: Module::Projects,
            action: Action::View,
        },
    )
    .is_allowed();
    // A reversal needs the same ticket visibility the reverse handler checks.
    // Resolve it once for every ticket on the page while the transaction is
    // still open: it gates both reversal eligibility and whether the stored
    // explanation can be returned (hidden parents get the generated reference).
    let visible_tickets = {
        let ticket_ids: Vec<Uuid> = movements
            .iter()
            .filter_map(|movement| movement.ticket_id)
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        crate::routes::board_access::visible_ticket_ids(
            &mut tx,
            &authed.principal,
            authed.principal.user.org_id,
            &ticket_ids,
        )
        .await?
    };
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(
        movements
            .into_iter()
            .map(|mut mv| {
                let project_hidden = mv
                    .project_id
                    .is_some_and(|project_id| hidden_projects.contains(&project_id));
                let project_reversible =
                    mv.project_id.is_none_or(|_| can_view_projects) && !project_hidden;
                let project_visible = mv
                    .project_id
                    .is_none_or(|_| can_view_projects && !project_hidden);
                if project_hidden {
                    mv.project_id = None;
                }
                let ticket_visible = mv
                    .ticket_id
                    .is_none_or(|ticket_id| visible_tickets.contains(&ticket_id));
                let movement_id = mv.id;
                let state = reversal_states.get(&mv.id);
                let mut view = mv_view_with_reversal(
                    mv,
                    financial,
                    state,
                    can_attempt && project_reversible && ticket_visible,
                );
                if view.kind == "consume_reverse" {
                    if project_visible && ticket_visible {
                        if let (Some(reason), Some(reversed_id)) = (
                            reversal_reasons.get(&movement_id),
                            view.reverses_movement_id,
                        ) {
                            view.note =
                                Some(format!("{reason} (reversal of movement {reversed_id})"));
                        }
                    } else {
                        view.note = view
                            .reverses_movement_id
                            .map(|id| format!("reversal of movement {id}"));
                    }
                }
                view
            })
            .collect(),
    ))
}

/// GET /api/tickets/{id}/stock-movements — the job's parts-used ledger
/// read: every movement anchored to this ticket, newest first. Ticket
/// visibility gates the read; cost fields stay `financial:read`-gated
/// (RB2), same as the per-item ledger read.
#[utoipa::path(
    operation_id = "ticket_stock_movements",
    get,
    path = "/api/tickets/{id}/stock-movements",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path), MovementListQuery),
    responses((status = 200, body = [StockMovementView]), (status = 404, description = "the ticket does not exist or is not visible in this scope"))
)]
pub async fn ticket_movements(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
    axum::extract::Query(q): axum::extract::Query<MovementListQuery>,
) -> ApiResult<Json<Vec<StockMovementView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(
        &authed.principal,
        Permission::Matrix {
            module: core_domain::policy::Module::Tickets,
            action: Action::View,
        },
    )?;
    let financial = financial_read(&authed);
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    // The ledger hangs off one ticket; an absent or out-of-scope ticket is
    // 404, not an empty movement list.
    let ticket = crate::routes::costs::ticket_for_board_check(
        &mut tx,
        &authed.principal,
        authed.principal.user.org_id,
        id,
        BoardOp::View,
    )
    .await?;
    crate::routes::tickets::require_ticket_visible(
        &mut tx,
        authed.principal.user.org_id,
        &ticket,
        &authed.principal,
    )
    .await?;
    let movements = core_db::stock::list_movements_for_ticket(
        &mut tx,
        authed.principal.user.org_id,
        id,
        q.limit.unwrap_or(LIST_LIMIT).clamp(1, LIST_LIMIT),
    )
    .await?;
    let movement_ids: Vec<Uuid> = movements.iter().map(|movement| movement.id).collect();
    let reversal_states = core_db::stock::movement_reversal_states(
        &mut tx,
        authed.principal.user.org_id,
        &movement_ids,
    )
    .await?;
    let reversal_reasons =
        core_db::stock::reversal_reasons(&mut tx, authed.principal.user.org_id, &movement_ids)
            .await?;
    tx.commit().await.map_err(ApiError::from)?;
    let can_attempt =
        financial && check(&authed.principal.permissions, commercial(Action::Edit)).is_allowed();
    Ok(Json(
        movements
            .into_iter()
            .map(|mv| {
                let movement_id = mv.id;
                let state = reversal_states.get(&mv.id);
                let mut view = mv_view_with_reversal(mv, financial, state, can_attempt);
                if view.kind == "consume_reverse" {
                    if let (Some(reason), Some(reversed_id)) = (
                        reversal_reasons.get(&movement_id),
                        view.reverses_movement_id,
                    ) {
                        view.note = Some(format!("{reason} (reversal of movement {reversed_id})"));
                    }
                }
                view
            })
            .collect(),
    ))
}

/// GET /api/stock-items/{id}/serials — serialized WHERE-IT-IS-NOW.
#[utoipa::path(
    operation_id = "stock_item_serials",
    get,
    path = "/api/stock-items/{id}/serials",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path), SerialListQuery),
    responses((status = 200, body = [StockSerialView]), (status = 404, description = "the stock item does not exist or is not visible in this scope"))
)]
pub async fn item_serials(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(id): axum::extract::Path<Uuid>,
    axum::extract::Query(q): axum::extract::Query<SerialListQuery>,
) -> ApiResult<Json<Vec<StockSerialView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    // The serial ledger belongs to one item; an absent item is 404.
    core_db::stock::get_stock_item(&mut *tx, authed.principal.user.org_id, id).await?;
    let serials = core_db::stock::list_serials(
        &mut tx,
        authed.principal.user.org_id,
        id,
        q.location_id,
        q.status.as_deref(),
        q.limit.unwrap_or(LIST_LIMIT).clamp(1, LIST_LIMIT),
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(
        serials.into_iter().map(StockSerialView::from).collect(),
    ))
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct StockSerialView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    #[schema(value_type = uuid::Uuid)]
    pub stock_item_id: Uuid,
    pub serial_number: String,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub location_id: Option<Uuid>,
    pub status: String,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub ticket_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub client_id: Option<Uuid>,
    #[schema(value_type = String)]
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

impl From<core_domain::entities::StockSerial> for StockSerialView {
    fn from(s: core_domain::entities::StockSerial) -> Self {
        Self {
            id: s.id,
            stock_item_id: s.stock_item_id,
            serial_number: s.serial_number,
            location_id: s.location_id,
            status: s.status,
            ticket_id: s.ticket_id,
            client_id: s.client_id,
            updated_at: s.updated_at,
        }
    }
}

// --- the rental pool -----------------------------------------------------------
//
// Owned rental gear is its own class (ADR 0035 §4.1). These two legs are class
// movements, not quantity movements: commission takes a sale-stock unit out of
// saleable quantity and puts it in the pool, decommission puts it back. The
// ledger trigger does the refusing — a unit on an open client agreement, vendor
// rental, tool checkout or ticket cannot move — so the route only has to name
// the unit, the grade, and the wipe evidence when the device stores data.

/// POST /api/stock/pool/commission or /api/stock/pool/decommission.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct PoolMoveRequest {
    /// One projection of the unit; exactly one of the two ids.
    #[serde(default)]
    #[schema(value_type = Option<uuid::Uuid>)]
    pub serial_id: Option<Uuid>,
    #[serde(default)]
    #[schema(value_type = Option<uuid::Uuid>)]
    pub device_asset_id: Option<Uuid>,
    /// good | fair | damaged.
    pub condition_grade: String,
    /// Whether the device stores data. The caller must answer: an omitted value
    /// is not "no data", it is an unasked question, and the schema has no
    /// unit-level field to fall back on. A true answer requires the wipe
    /// reference, because a pool move that launders a laptop with somebody's
    /// data still on it is the one thing this leg must not do silently.
    pub stores_data: Option<bool>,
    #[serde(default)]
    pub data_wipe_ref: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PoolMoveView {
    #[schema(value_type = uuid::Uuid)]
    pub movement_id: Uuid,
    /// serial | asset
    pub unit_kind: String,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub serial_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub device_asset_id: Option<Uuid>,
    pub from_class: String,
    pub to_class: String,
    pub condition_grade: Option<String>,
    #[schema(nullable = true)]
    pub data_wipe_ref: Option<String>,
    #[schema(value_type = String)]
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PoolMutationResponse {
    pub movement: PoolMoveView,
    pub mutation: instant::MutationMeta,
}

/// One unit in the pool, with availability derived from the agreements that
/// hold it.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct PoolUnitView {
    /// serial | asset
    pub unit_kind: String,
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    /// The serial number, or the asset tag when the unit has no serial row.
    pub label: String,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub stock_item_id: Option<Uuid>,
    #[schema(value_type = Option<uuid::Uuid>)]
    pub device_asset_id: Option<Uuid>,
    pub available: bool,
}

#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct PoolListQuery {
    /// Only units no open agreement holds.
    #[serde(default)]
    pub available_only: Option<bool>,
    /// Page size, at least 1 (absent or out of range is clamped).
    #[serde(default)]
    pub limit: Option<i64>,
}

fn pool_unit_from_request(req: &PoolMoveRequest) -> ApiResult<core_db::loans::PoolUnit> {
    match (req.serial_id, req.device_asset_id) {
        (Some(id), None) => Ok(core_db::loans::PoolUnit {
            side: core_db::loans::UnitSide::Serial,
            id,
        }),
        (None, Some(id)) => Ok(core_db::loans::PoolUnit {
            side: core_db::loans::UnitSide::Asset,
            id,
        }),
        _ => Err(ApiError::Validation(
            "name exactly one unit: serial_id or device_asset_id".into(),
        )),
    }
}

/// POST /api/stock/pool/commission — sale stock into the rental pool.
#[utoipa::path(
    operation_id = "stock_pool_commission",
    post,
    path = "/api/stock/pool/commission",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = PoolMoveRequest,
    responses(
        (status = 200, body = PoolMutationResponse),
        (status = 404, description = "unit not visible in scope"),
        (status = 409, description = "unit not in sale stock, or held by an open agreement"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn commission_pool(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<PoolMoveRequest>,
) -> ApiResult<Json<PoolMutationResponse>> {
    pool_apply(state, extensions, "commission", true, req).await
}

/// POST /api/stock/pool/decommission — the rental pool back into sale stock.
#[utoipa::path(
    operation_id = "stock_pool_decommission",
    post,
    path = "/api/stock/pool/decommission",
    tag = "commercial",
    security(("bearer" = [])),
    request_body = PoolMoveRequest,
    responses(
        (status = 200, body = PoolMutationResponse),
        (status = 404, description = "unit not visible in scope"),
        (status = 409, description = "unit not in the pool, or held by an open agreement"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn decommission_pool(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Json(req): axum::extract::Json<PoolMoveRequest>,
) -> ApiResult<Json<PoolMutationResponse>> {
    pool_apply(state, extensions, "decommission", false, req).await
}

async fn pool_apply(
    state: AppState,
    extensions: Extensions,
    op: &'static str,
    commission: bool,
    req: PoolMoveRequest,
) -> ApiResult<Json<PoolMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    // Same pair every other stock mutation path requires: the module action
    // plus the stock movement permission. A pool leg is a stock write.
    require_permission(&authed.principal, commercial(Action::Edit))?;
    require_permission(&authed.principal, Permission::MoveStock)?;
    let unit = pool_unit_from_request(&req)?;
    let grade = req.condition_grade.trim();
    if !core_domain::entities::is_valid_return_condition(grade) {
        return Err(ApiError::Validation(
            "condition_grade must be one of: good, fair, damaged".into(),
        ));
    }
    let wipe = req
        .data_wipe_ref
        .as_deref()
        .map(str::trim)
        .filter(|w| !w.is_empty());
    // An omitted answer is not a "no". The system has no unit-level data-bearing
    // field to check, so the operator's answer is the only signal there is, and
    // it has to be given on every pool move.
    let Some(stores_data) = req.stores_data else {
        return Err(ApiError::Validation(
            "answer stores_data on a pool move: true or false decides whether the unit needs wipe evidence"
                .into(),
        ));
    };
    if stores_data && wipe.is_none() {
        return Err(ApiError::Validation(
            "a device that stores data needs its wipe evidence before it moves".into(),
        ));
    }
    if wipe.is_some_and(|w| w.chars().count() > 200) {
        return Err(ApiError::Validation(
            "data_wipe_ref must be at most 200 characters".into(),
        ));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    // The key is claimed on the movement family, and a commission and a
    // decommission are different operations against it: the fingerprint carries
    // the op so reusing a key across the two is a key-reuse refusal, not a
    // replay of the other operation's answer.
    let fingerprint = serde_json::json!({ "op": op, "request": &req });
    let key = req.instant.idempotency_key.clone();
    let core_req = core_db::loans::PoolMoveRequest {
        unit,
        condition_grade: grade.to_string(),
        data_wipe_ref: wipe.map(str::to_string),
        note: req.note.clone(),
    };

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: "inventory_class_movement",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        let movement = if commission {
            core_db::loans::commission_to_pool(&mut ctx.tx, org_id, user_id, &core_req).await
        } else {
            core_db::loans::decommission_from_pool(&mut ctx.tx, org_id, user_id, &core_req).await
        }
        .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;

        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: "inventory_class_movement",
                entity_id: movement.id,
                // A pool move creates its movement row; there is no prior
                // version of this id for `If-Match` to guard. The version token
                // therefore guards nothing here and is not consulted: a replay
                // is the idempotency key's job, and the unit itself is guarded
                // by the class trigger, not by an ETag.
                version: None,
            },
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: format!("stock.pool_{op}"),
                entity_type: Some("inventory_class_movement".into()),
                entity_id: Some(movement.id.to_string()),
                detail: serde_json::json!({
                    "unit_kind": movement.unit_kind,
                    "serial_id": movement.serial_id,
                    "device_asset_id": movement.device_asset_id,
                    "from_class": movement.from_class,
                    "to_class": movement.to_class,
                    "condition_grade": movement.condition_grade,
                    "data_wipe_ref": movement.data_wipe_ref,
                }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;
        let view = PoolMoveView {
            movement_id: movement.id,
            unit_kind: movement.unit_kind.clone(),
            serial_id: movement.serial_id,
            device_asset_id: movement.device_asset_id,
            from_class: movement.from_class.clone(),
            to_class: movement.to_class.clone(),
            condition_grade: Some(movement.condition_grade.clone()),
            data_wipe_ref: movement.data_wipe_ref.clone(),
            created_at: movement.created_at,
        };
        // The replay payload is the response body without `mutation` (the
        // framework injects that), so a same-key retry deserializes back into
        // `PoolMutationResponse` instead of failing on a missing `movement`.
        let payload = serde_json::json!({ "movement": &view });
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: "inventory_class_movement",
                entity_id: movement.id,
                op,
                seq: write_seq,
                before: None,
                after: serde_json::to_value(&view).unwrap_or(Value::Null),
                updated_at: movement.created_at,
                key: key.as_deref(),
                payload: &payload,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(PoolMutationResponse {
                movement: view,
                mutation,
            }),
        ))
    })
    .await?;
    Ok(Json(outcome.into_response()?))
}

/// GET /api/stock/pool — every unit in the rental pool, and whether an open
/// agreement holds it.
#[utoipa::path(
    operation_id = "stock_pool_list",
    get,
    path = "/api/stock/pool",
    tag = "commercial",
    security(("bearer" = [])),
    params(PoolListQuery),
    responses((status = 200, body = [PoolUnitView]))
)]
pub async fn list_pool(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Query(q): axum::extract::Query<PoolListQuery>,
) -> ApiResult<Json<Vec<PoolUnitView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let org_id = authed.principal.user.org_id;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, authed.principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let rows = core_db::loans::list_pool_units(
        &mut tx,
        org_id,
        q.available_only == Some(true),
        q.limit.unwrap_or(LIST_LIMIT).clamp(1, LIST_LIMIT),
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(
        rows.into_iter()
            .map(|r| PoolUnitView {
                unit_kind: r.unit_kind,
                id: r.id,
                label: r.label,
                stock_item_id: r.stock_item_id,
                device_asset_id: r.device_asset_id,
                available: r.available,
            })
            .collect(),
    ))
}

// --- custody -----------------------------------------------------------------

/// One class and how many units sit in it.
#[derive(Debug, Serialize, ToSchema)]
pub struct CustodyClassView {
    /// A custody class from the shared vocabulary.
    pub custody_class: String,
    pub serials: i64,
    pub assets: i64,
    pub total: i64,
}

#[derive(Debug, Deserialize, utoipa::IntoParams)]
pub struct ClassMovementQuery {
    /// `serial` or `asset`; absent = both.
    #[param(pattern = "^(serial|asset)$")]
    pub unit_kind: Option<String>,
    pub limit: Option<i64>,
}

/// One append-only class movement, with the unit named.
#[derive(Debug, Serialize, ToSchema)]
pub struct ClassMovementView {
    #[schema(value_type = uuid::Uuid)]
    pub id: Uuid,
    pub unit_kind: String,
    pub unit_label: String,
    pub from_class: String,
    pub to_class: String,
    pub reason: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// GET /api/inventory/custody — where every physical unit is, by class.
#[utoipa::path(operation_id = "inventory_custody_summary", get, path = "/api/inventory/custody", tag = "commercial", security(("bearer" = [])),
    responses((status = 200, body = [CustodyClassView])))]
pub async fn custody_summary(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
) -> ApiResult<Json<Vec<CustodyClassView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let rows = core_db::stock::custody_counts(&mut tx, authed.principal.user.org_id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(
        rows.into_iter()
            .map(|r| CustodyClassView {
                total: r.serials + r.assets,
                custody_class: r.custody_class,
                serials: r.serials,
                assets: r.assets,
            })
            .collect(),
    ))
}

/// GET /api/inventory/class-movements — the append-only class ledger.
#[utoipa::path(operation_id = "inventory_class_movements", get, path = "/api/inventory/class-movements", tag = "commercial", security(("bearer" = [])),
    params(ClassMovementQuery),
    responses((status = 200, body = [ClassMovementView])))]
pub async fn class_movements(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Query(q): axum::extract::Query<ClassMovementQuery>,
) -> ApiResult<Json<Vec<ClassMovementView>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let unit_kind = match q.unit_kind.as_deref() {
        None => None,
        Some("serial") | Some("asset") => q.unit_kind.as_deref(),
        Some(other) => {
            return Err(ApiError::Validation(format!(
                "unit_kind must be serial or asset (got {other})"
            )))
        }
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let rows =
        core_db::stock::class_movements(&mut tx, authed.principal.user.org_id, unit_kind, limit)
            .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(
        rows.into_iter()
            .map(|r| ClassMovementView {
                id: r.id,
                unit_kind: r.unit_kind,
                unit_label: r.unit_label,
                from_class: r.from_class,
                to_class: r.to_class,
                reason: r.reason,
                created_at: r.created_at,
            })
            .collect(),
    ))
}

/// POST /api/stock/consume/{id}/reverse body.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ReverseConsumeRequest {
    /// Why the use is being reversed. Stored on the reversal movement and the
    /// audit row; the UI requires it and the API accepts it optionally so an
    /// existing caller that sends only the idempotency key keeps working.
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(flatten, default)]
    pub instant: instant::MutationParams,
}

/// POST /api/stock/consume/{id}/reverse — undo a consumption on both sides.
///
/// One transaction: a second movement puts the quantity back on the shelf, and
/// a negated cost line takes the charge off the job. Each names the other, and
/// the original movement names the reversal, so a consumption can only be
/// reversed once.
#[utoipa::path(
    operation_id = "stock_consume_reverse",
    post,
    path = "/api/stock/consume/{id}/reverse",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = ReverseConsumeRequest,
    responses(
        (status = 200, body = MovementMutationResponse),
        (status = 404, description = "the movement is not in scope"),
        (status = 409, description = "not a consumption, or already reversed"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn reverse_consume(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(movement_id): axum::extract::Path<Uuid>,
    axum::extract::Json(req): axum::extract::Json<ReverseConsumeRequest>,
) -> ApiResult<Json<MovementMutationResponse>> {
    reverse_consume_inner(state, extensions, movement_id, req, false).await
}

/// POST /api/stock/consume/{id}/reverse-recorded — the version-safe path for
/// a reversal whose reason must be retained. An older API instance has no
/// route here and answers 404 before writing, so the dialog never closes on a
/// generated-reference reversal that ignored the explanation.
#[utoipa::path(
    operation_id = "stock_consume_reverse_recorded",
    post,
    path = "/api/stock/consume/{id}/reverse-recorded",
    tag = "commercial",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = ReverseConsumeRequest,
    responses(
        (status = 200, body = MovementMutationResponse),
        (status = 404, description = "the movement is not in scope"),
        (status = 409, description = "not a consumption, or already reversed"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn reverse_consume_recorded(
    axum::extract::State(state): axum::extract::State<AppState>,
    extensions: Extensions,
    axum::extract::Path(movement_id): axum::extract::Path<Uuid>,
    axum::extract::Json(req): axum::extract::Json<ReverseConsumeRequest>,
) -> ApiResult<Json<MovementMutationResponse>> {
    reverse_consume_inner(state, extensions, movement_id, req, true).await
}

async fn reverse_consume_inner(
    state: AppState,
    extensions: Extensions,
    movement_id: Uuid,
    req: ReverseConsumeRequest,
    require_reason: bool,
) -> ApiResult<Json<MovementMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Edit))?;
    require_permission(&authed.principal, Permission::ViewFinancials)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let financial = financial_read(&authed);
    let reason = req
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if require_reason && reason.is_none() {
        return Err(ApiError::Validation(
            "reason is required for this reversal".into(),
        ));
    }
    if reason
        .as_deref()
        .is_some_and(|value| value.chars().count() > 400)
    {
        return Err(ApiError::Validation(
            "reason must be at most 400 characters".into(),
        ));
    }
    let mut fingerprint = serde_json::json!({ "reverses": movement_id });
    if let Some(reason) = reason.as_deref() {
        fingerprint["reason"] = serde_json::json!(reason);
    }
    let key = req.instant.idempotency_key.clone();

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: "stock_movement",
                entity_id: None,
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            let stored = refresh_replay_movement(&mut ctx.tx, &authed.principal, org_id, stored).await?;
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }

        let original = sqlx::query!(
            r#"SELECT id, stock_item_id, kind, from_location_id, qty_milli, cost_minor,
                      currency, ticket_id, project_id, ticket_cost_line_id, serial_id
                 FROM stock_movements
                WHERE org_id = $1 AND id = $2
                FOR UPDATE"#,
            org_id,
            movement_id,
        )
        .fetch_optional(&mut *ctx.tx)
        .await?
        .ok_or(ApiError::NotFound)?;
        if original.kind != "consume" {
            return Err(ApiError::Conflict(
                "only a consumption can be reversed".into(),
            ));
        }
        let already = sqlx::query_scalar!(
            r#"SELECT EXISTS(
                 SELECT 1 FROM stock_movements
                  WHERE org_id = $1 AND reverses_movement_id = $2)"#,
            org_id,
            movement_id,
        )
        .fetch_one(&mut *ctx.tx)
        .await?;
        if already.unwrap_or(false) {
            // Same typed reason the unique index maps to, so a client sees one
            // code whether the check or the index catches the repeat.
            return Err(ApiError::UniqueConflict {
                kind: "consumption_already_reversed",
                message: "that consumption has already been reversed",
            });
        }

        // A reversal changes the original job's or project's money, so it
        // passes the same board or project gate the cost routes do, not just
        // org + financial scope.
        if let Some(ticket_id) = original.ticket_id {
            let ticket = crate::routes::costs::ticket_for_board_check(
                &mut ctx.tx,
                &authed.principal,
                org_id,
                ticket_id,
                BoardOp::View,
            )
            .await?;
            crate::routes::tickets::require_ticket_visible(
                &mut ctx.tx,
                org_id,
                &ticket,
                &authed.principal,
            )
            .await?;
        }
        if let Some(project_id) = original.project_id {
            project_for_stock_draw(&mut ctx.tx, &authed.principal, org_id, project_id).await?;
        }
        let item =
            core_db::stock::get_stock_item(&mut *ctx.tx, org_id, original.stock_item_id).await?;
        let reversal = core_domain::entities::StockMovement {
            id: Uuid::now_v7(),
            org_id,
            stock_item_id: original.stock_item_id,
            kind: "consume_reverse".into(),
            from_location_id: None,
            to_location_id: original.from_location_id,
            qty_milli: original.qty_milli.abs(),
            // The unit the shelf was charged at, unchanged: a reversal puts the
            // same goods back, and the positive quantity is the direction.
            cost_minor: original.cost_minor.map(i64::abs),
            currency: original.currency.clone(),
            fx_rate_used: None,
            fx_rate_date: None,
            fx_source: None,
            base_cost_minor: None,
            serial_id: original.serial_id,
            client_id: None,
            ticket_id: original.ticket_id,
            project_id: original.project_id,
            carrier: None,
            tracking_ref: None,
            note: Some(format!("reversal of movement {movement_id}")),
            created_by: Some(user_id),
            created_at: Utc::now(),
        };
        // The original line is read first: the negated line is a new row with a
        // minted id, and the append-only reversal movement names it in its own
        // INSERT along with the movement it reverses.
        let original_line = if let Some(line_id) = original.ticket_cost_line_id {
            sqlx::query!(
                r#"SELECT id, ticket_id, project_id, quantity::double precision AS "quantity!",
                          unit_cost_minor, currency, billable, description, invoice_line_id
                     FROM ticket_cost_lines WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
                org_id,
                line_id,
            )
            .fetch_optional(&mut *ctx.tx)
            .await?
        } else {
            None
        };
        if core_db::credit_notes::use_credited(&mut ctx.tx, org_id, movement_id).await? {
            return Err(ApiError::UniqueConflict {
                kind: "unit_already_credited",
                message: "that use already has a physical credit disposition; it cannot also be reversed",
            });
        }
        if original_line
            .as_ref()
            .is_some_and(|line| line.invoice_line_id.is_some())
        {
            return Err(ApiError::Conflict(
                "that consumption is already on an invoice; issue a credit note instead of reversing it"
                    .into(),
            ));
        }
        let new_line_id = original_line.as_ref().map(|_| Uuid::now_v7());
        if let (Some(line), Some(new_line_id)) = (original_line, new_line_id) {
            // The reversed charge must not stay in the invoicing feed: the
            // negative line records the correction, and the original stops
            // being billable so a run cannot invoice stock that came back.
            let unbilled = sqlx::query!(
                r#"UPDATE ticket_cost_lines SET billable = false, updated_at = now()
                    WHERE org_id = $1 AND id = $2 AND invoice_line_id IS NULL"#,
                org_id,
                line.id,
            )
            .execute(&mut *ctx.tx)
            .await?;
            if unbilled.rows_affected() == 0 {
                return Err(ApiError::Conflict(
                    "that consumption is already on an invoice; issue a credit note instead of reversing it"
                        .into(),
                ));
            }
            let (line_ticket_id, line_project_id) = match (line.ticket_id, line.project_id) {
                (Some(ticket_id), None) => (Some(ticket_id), None),
                (None, Some(project_id)) => (None, Some(project_id)),
                _ => {
                    return Err(ApiError::Internal(anyhow::anyhow!(
                        "a consumed line must name exactly one parent"
                    )))
                }
            };
            let negated = core_domain::entities::TicketCostLine {
                id: new_line_id,
                org_id,
                ticket_id: line_ticket_id,
                project_id: line_project_id,
                kind: core_domain::entities::CostLineKind::Parts,
                description: format!("Reversal of {}", line.description),
                quantity: -line.quantity,
                unit_cost_minor: line.unit_cost_minor,
                currency: line.currency,
                // A reversal takes money off the job; it is not something to
                // invoice on its own, and a negative line can never be billed.
                billable: false,
                fx_rate_used: None,
                fx_rate_date: None,
                fx_source: None,
                base_amount_minor: None,
                invoice_line_id: None,
                created_by: Some(user_id),
                created_at: reversal.created_at,
                updated_at: reversal.created_at,
            };
            core_db::costs::insert_sourced_cost_line(
                &mut ctx.tx,
                &negated,
                "stock_movement",
                reversal.id,
                Some("inventory"),
            )
            .await?;
        }

        let ledger_out = core_db::stock::record_movement_linked(
            &mut ctx.tx,
            &core_db::stock::LedgerInput {
                movement: reversal.clone(),
                item_name: item.name.clone(),
                item_kind: item.kind.clone(),
                serial_number: None,
            },
            core_db::stock::MovementLinks {
                cost_line_id: new_line_id,
                reverses_movement_id: Some(movement_id),
                credit_line_id: None,
            },
        )
        .await?;
        let core_db::stock::LedgerOutcome { mut movement, low } = ledger_out;
        if let Some(reason) = reason.as_deref() {
            core_db::stock::record_reversal_reason(
                &mut ctx.tx,
                org_id,
                movement.id,
                reason,
                Some(user_id),
            )
            .await?;
        }

        // A serialized consumption took one unit out; putting it back is the
        // serial row's consequence, so it happens in this transaction too. The
        // row is locked and must still be out *because of this consumption*: a
        // unit received or moved since is a conflict, not a silent overwrite
        // that would leave the level and the serial disagreeing.
        if let Some(serial_id) = original.serial_id {
            let custody = sqlx::query!(
                r#"SELECT status, movement_out_id FROM stock_serials
                    WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
                org_id,
                serial_id,
            )
            .fetch_optional(&mut *ctx.tx)
            .await?;
            let still_out = custody
                .map(|row| row.status == "out" && row.movement_out_id == Some(movement_id))
                .unwrap_or(false);
            if !still_out {
                return Err(ApiError::Conflict(
                    "the unit is no longer out because of this consumption; it moved since"
                        .into(),
                ));
            }
            sqlx::query!(
                r#"UPDATE stock_serials
                      SET status = 'in_stock', location_id = $3, movement_in_id = $4,
                          updated_at = now()
                    WHERE org_id = $1 AND id = $2"#,
                org_id,
                serial_id,
                original.from_location_id,
                movement.id,
            )
            .execute(&mut *ctx.tx)
            .await?;
        }

        emit_movement_side_effects(&mut ctx, org_id, &movement, low.as_ref()).await?;

        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: Actor::Human(user_id),
                action: "stock.consume_reverse".into(),
                entity_type: Some("stock_movement".into()),
                entity_id: Some(movement.id.to_string()),
                detail: serde_json::json!({
                    "reverses": movement_id,
                    "stock_item_id": movement.stock_item_id,
                    "qty_milli": movement.qty_milli,
                    "reason": reason,
                }),
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;

        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: "stock_movement",
                entity_id: movement.id,
                version: None,
            },
        )
        .await?;
        // The replay payload is the response body without `mutation`, as in the
        // pool reversal, so a same-key retry replays the original response.
        let mut response_movement = mv_view(movement.clone(), financial);
        if let Some(reason) = reason.as_deref() {
            response_movement.note = Some(format!(
                "{reason} (reversal of movement {movement_id})"
            ));
        }
        response_movement.reverses_movement_id = Some(movement_id);
        response_movement.reversed_by_movement_id = None;
        response_movement.cost_line_invoiced = false;
        response_movement.cost_line_credited = false;
        response_movement.can_reverse = false;
        let payload = serde_json::json!({ "movement": &response_movement });
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: "stock_movement",
                entity_id: movement.id,
                op: "consume_reverse",
                seq: write_seq,
                before: None,
                after: serde_json::to_value(&movement).unwrap_or(Value::Null),
                updated_at: movement.created_at,
                key: key.as_deref(),
                payload: &payload,
                provenance: Default::default(),
            },
        )
        .await?;
        movement.created_by = Some(user_id);
        Ok((
            ctx,
            MutationOutcome::Applied(MovementMutationResponse {
                movement: response_movement,
                mutation,
            }),
        ))
    })
    .await?;
    Ok(Json(outcome.into_response()?))
}
