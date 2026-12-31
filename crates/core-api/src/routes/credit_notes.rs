//! Credit notes (the private build tracker Money+docs backend gap, recorded 2026-09-10):
//! issue client credits, allocate them against invoices, refund them
//! back out, and void untouched notes — PSA-standard semantics riding
//! the instant-first write path (IF1–IF3).
//!
//! Purpose:
//! - `POST /api/credit-notes` — issue a credit for a client, optionally
//!   riding one invoice as the issuing context. Money is minor units in
//!   ONE currency (ADR 0002: never converted — the credit's currency is
//!   the named invoice's, or the request's for free-standing credits).
//! - `GET /api/credit-notes` (+ `/{id}` with its application ledger) —
//!   the allocation state is data: applied/refunded counters against
//!   the face value, `remaining` derived.
//! - `POST /api/credit-notes/{id}/apply` — move part of the remaining
//!   credit onto an ISSUED invoice of the same client + currency. The
//!   money move IS a real invoice payment receipt (provider
//!   `credit_note`) through the same `apply_payment_total` path as
//!   card/cash payments, so paid-state transitions and overpayment
//!   guards stay in one place. Co-emits `invoice.payment_recorded`.
//! - `POST /api/credit-notes/{id}/refund` — pay part of the remaining
//!   credit back to the client. The none-mode `PaymentProvider` seam
//!   has no refund method in v1, so the refund approves locally
//!   (exactly like charges); an external PSP refund rides the same
//!   endpoint when the seam grows one.
//! - `POST /api/credit-notes/{id}/void` — withdraw an untouched note
//!   (terminal; refused once anything applied or refunded).
//!
//! Non-purpose: no negative invoices, no FX conversion, no automatic
//! dunning interaction (applying a credit can close an invoice through
//! the ordinary paid transition; dunning states stay data).

use crate::auth::middleware::{authed, require_permission};
use crate::error::{ApiError, ApiResult};
use crate::instant::{self, InstantClaim, MutationOutcome, MutationParams};
use crate::org_tx;
use crate::routes::ApiGeneration;
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::Extensions,
    routing::{get, post},
    Json, Router,
};
use chrono::NaiveDate;
use core_domain::entities::{
    is_credit_line_disposition, is_credit_line_source_kind, CreditNote, CreditNoteApplication,
    CreditNoteLine, CreditNoteStatus, Invoice, InvoicePayment, InvoiceStatus,
    CREDIT_LINE_SOURCE_KINDS,
};
use core_domain::events::{
    types, CreditNoteApplied, CreditNoteIssued, CreditNoteRefunded, InvoicePaymentRecorded,
};
use core_domain::fx::FxRate;
use core_domain::mass::MassInput;
use core_domain::money::{CurrencyCode, Money};
use core_domain::policy::{Action, BoardOp, Module, Permission};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

fn commercial(action: Action) -> Permission {
    Permission::Matrix {
        module: Module::Commercial,
        action,
    }
}

const ENTITY: &str = "credit_note";

/// The invoice-payment provider name credit applications ride.
const CREDIT_PROVIDER: &str = "credit_note";

/// A physical disposition acts on stock or custody, so it carries the same
/// movement grant the dedicated stock routes require; the class-changing
/// dispositions also carry the commercial edit grant pool commissioning asks
/// for. `ewaste` additionally has the commercial create grant the issue route
/// already requires.
fn require_physical_permission(
    principal: &core_domain::entities::Principal,
    disposition: &str,
) -> ApiResult<()> {
    require_permission(principal, Permission::MoveStock)?;
    match disposition {
        "pool" | "refurbishment" | "parts" => {
            require_permission(principal, commercial(Action::Edit))
        }
        _ => Ok(()),
    }
}

// --- wire structs ----------------------------------------------------------

/// A credit line that names the invoice line it corrects must agree with that
/// line: same client, same credit document when one is named, and the same
/// source pair. Otherwise the credit would correct one charge while claiming
/// another.
#[allow(clippy::too_many_arguments)]
async fn check_invoice_line_binding(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    credit_invoice_id: Option<Uuid>,
    source_kind: &str,
    source_id: Uuid,
    invoice_line_id: Uuid,
) -> ApiResult<()> {
    let binding = core_db::credit_notes::invoice_line_binding(&mut *conn, org_id, invoice_line_id)
        .await?
        .ok_or_else(|| {
            ApiError::Validation("the corrected invoice line is not in this organisation".into())
        })?;
    if binding.client_id != client_id {
        return Err(ApiError::Validation(
            "the corrected invoice line is not this client's line".into(),
        ));
    }
    if let Some(credit_invoice) = credit_invoice_id {
        if binding.invoice_id != credit_invoice {
            return Err(ApiError::Validation(
                "the corrected invoice line belongs to another invoice".into(),
            ));
        }
    }
    if binding.source_kind != source_kind || binding.source_id != source_id {
        return Err(ApiError::Validation(
            "the line's source differs from the source of the invoice line it corrects".into(),
        ));
    }
    Ok(())
}

/// POST /api/credit-notes body.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct IssueCreditNoteRequest {
    pub client_id: Uuid,
    /// The invoice the credit is raised against (issuing context). When
    /// set, the credit's currency is the invoice's.
    pub invoice_id: Option<Uuid>,
    /// Credit face value, minor units (> 0).
    pub total_minor: i64,
    /// ISO 4217 code — required for free-standing credits; when
    /// `invoice_id` is set it must match the invoice's currency.
    pub currency: Option<String>,
    pub reason: Option<String>,
    /// Explicit source rate for a free-standing foreign-currency credit:
    /// base major units per one credit major unit (max 12 decimals). Refused
    /// for base-currency credits and for invoice-linked credits, which inherit
    /// the issuing invoice's locked snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate: Option<String>,
    /// Rate date for the explicit source rate; defaults to today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_rate_date: Option<NaiveDate>,
    /// Where the explicit source rate came from; defaults to "manual".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fx_source: Option<String>,
    /// What this credit corrects, line by line. When present the lines must
    /// sum to `total_minor`, so the document and its detail cannot disagree.
    #[serde(default)]
    pub lines: Vec<CreditLineInput>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

/// One corrected line on the credit being issued.
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
pub struct CreditLineInput {
    /// `ticket_cost_line`, `ticket_expense`, `rental_charge` or
    /// `contract_line`.
    pub source_kind: String,
    #[schema(value_type = uuid::Uuid)]
    pub source_id: Uuid,
    /// The invoice line this credit corrects, when the caller knows it.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub invoice_line_id: Option<Uuid>,
    pub description: String,
    #[serde(default)]
    pub quantity_minutes: i64,
    /// The credit for this line, positive minor units; signed the same way the
    /// credit is (the document is the sign).
    pub amount_minor: i64,
    #[schema(value_type = Option<i64>)]
    pub base_amount_minor: Option<i64>,
    /// Whether this correction gives a physical unit back.
    #[serde(default)]
    pub physical: bool,
    /// What happened to the unit, when the correction gives one back:
    /// `sale_stock`, `pool`, `refurbishment`, `parts` or `ewaste`. Required
    /// when `physical`, refused when not.
    pub disposition: Option<String>,
    /// Where a `sale_stock` credit restocks the item. Required for that
    /// disposition and refused for the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<uuid::Uuid>)]
    pub location_id: Option<Uuid>,
    /// Condition grade for a `pool` credit (defaults to good).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition_grade: Option<String>,
    /// Data-wipe evidence for a `pool` credit, when the unit stores data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_wipe_ref: Option<String>,
    /// Explicit answer for a `pool` credit: whether the returned unit stores
    /// data. Required for that disposition, refused for the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stores_data: Option<bool>,
    /// Total e-waste weight for an `ewaste` credit, using the additive mass
    /// shape. When absent, the stock item's canonical weight is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<MassInput>,
    /// Deprecated whole-gram alias for an `ewaste` credit weight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight_g: Option<i64>,
    /// Whether the returned unit stores data (an `ewaste` credit line).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_bearing: Option<bool>,
    /// Whether the client requires data destruction before disposal (an
    /// `ewaste` credit line; needs `data_bearing`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_destruction_required: Option<bool>,
}

/// The credit document plus its allocation ledger (GET /{id}).
#[derive(Debug, Serialize, ToSchema)]
pub struct CreditNoteDetail {
    #[serde(flatten)]
    pub credit_note: CreditNote,
    /// Still-available credit, minor units.
    pub remaining_minor: i64,
    pub applications: Vec<CreditNoteApplication>,
    /// The corrected lines, in written order. Empty for a credit raised
    /// against the document total.
    pub lines: Vec<CreditNoteLine>,
}

/// GET /api/credit-notes query.
#[derive(Debug, Deserialize, utoipa::IntoParams, ToSchema)]
pub struct CreditNoteListQuery {
    pub client_id: Option<Uuid>,
    /// Exact status: `issued` | `void`.
    pub status: Option<String>,
}

/// POST /api/credit-notes/{id}/apply body.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct ApplyCreditNoteRequest {
    /// The invoice receiving the allocation (same client + currency).
    pub invoice_id: Uuid,
    /// Allocation amount, minor units; must not exceed the credit's
    /// remaining value.
    pub amount_minor: i64,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

/// POST /api/credit-notes/{id}/refund body.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct RefundCreditNoteRequest {
    /// Refund amount, minor units; must not exceed the credit's
    /// remaining value.
    pub amount_minor: i64,
    pub notes: Option<String>,
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

/// POST /api/credit-notes/{id}/void body.
#[derive(Debug, Deserialize, Serialize, ToSchema)]
pub struct VoidCreditNoteRequest {
    #[serde(flatten, default)]
    pub instant: MutationParams,
}

/// Instant-first mutation response (IF2) for credit-note mutations.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CreditNoteMutationResponse {
    #[serde(flatten)]
    pub credit_note: CreditNote,
    pub mutation: instant::MutationMeta,
}

/// Apply/refund response: the credit plus the affected invoice (and the
/// receipt for applies) so the client reconciles both sides in one shot.
#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct CreditNoteAllocationResponse {
    #[serde(flatten)]
    pub credit_note: CreditNote,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invoice: Option<Invoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment: Option<InvoicePayment>,
    pub mutation: instant::MutationMeta,
}

// --- router -------------------------------------------------------------------

/// The credit-notes slice of the `/api` surface, built per generation so
/// both mounts register identical routes through one merge line.
pub fn routes(gen: ApiGeneration) -> Router<AppState> {
    let base = gen.base();
    Router::new()
        .route(&format!("{base}/credit-notes"), get(list).post(issue))
        .route(&format!("{base}/credit-notes/{{id}}"), get(get_one))
        .route(&format!("{base}/credit-notes/{{id}}/apply"), post(apply))
        .route(&format!("{base}/credit-notes/{{id}}/refund"), post(refund))
        .route(&format!("{base}/credit-notes/{{id}}/void"), post(void))
}

// --- handlers -----------------------------------------------------------------

/// POST /api/credit-notes — issue a client credit through the
/// instant-first write path. Physical-line metadata stays a financial record
/// on this compatibility route; stock and custody effects are issued through
/// `POST /api/credit-notes/physical`.
#[utoipa::path(
    operation_id = "credit_notes_issue",
    post,
    path = "/api/credit-notes",
    tag = "billing",
    security(("bearer" = [])),
    request_body = IssueCreditNoteRequest,
    responses(
        (status = 200, body = CreditNoteMutationResponse),
        (status = 404, description = "client or invoice not visible in scope"),
        (status = 409, description = "idempotency key reused"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn issue(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<IssueCreditNoteRequest>,
) -> ApiResult<Json<CreditNoteMutationResponse>> {
    issue_inner(state, extensions, req, false).await
}

/// POST /api/credit-notes/physical — the version-safe path for issuing a
/// credit that carries a physical disposition. An older API instance has no
/// route here and answers 404 before writing, so a new Web client cannot
/// mistake an ignored disposition for completion; this handler validates and
/// writes both the credit and its physical consequence.
#[utoipa::path(
    operation_id = "credit_notes_issue_physical",
    post,
    path = "/api/credit-notes/physical",
    tag = "billing",
    security(("bearer" = [])),
    request_body = IssueCreditNoteRequest,
    responses(
        (status = 200, body = CreditNoteMutationResponse),
        (status = 403, description = "caller lacks stock:move or a disposition permission"),
        (status = 404, description = "client or invoice not visible in scope"),
        (status = 409, description = "idempotency key reused"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn issue_physical(
    State(state): State<AppState>,
    extensions: Extensions,
    Json(req): Json<IssueCreditNoteRequest>,
) -> ApiResult<Json<CreditNoteMutationResponse>> {
    if !req.lines.iter().any(|line| line.physical) {
        return Err(ApiError::Validation(
            "the physical credit path needs at least one physical line".into(),
        ));
    }
    issue_inner(state, extensions, req, true).await
}

async fn issue_inner(
    state: AppState,
    extensions: Extensions,
    req: IssueCreditNoteRequest,
    apply_physical: bool,
) -> ApiResult<Json<CreditNoteMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Create))?;
    require_permission(&authed.principal, Permission::ViewFinancials)?;
    if req.total_minor <= 0 {
        return Err(ApiError::Validation("total_minor must be positive".into()));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let fingerprint = match (apply_physical, serde_json::to_value(&req)) {
        // The compatibility route keeps the original request fingerprint. The
        // physical route namespaces its fingerprint so the same key and payload
        // submitted on the other route is a typed 409, never a financial-only
        // replay that silently skipped the stock disposition.
        (true, Ok(request)) => serde_json::json!({ "route": "physical", "request": request }),
        (false, request) => request.unwrap_or(Value::Null),
        (true, Err(_)) => Value::Null,
    };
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

        // Client must exist in scope, including restricted-client visibility.
        crate::routes::clients::require_client_visible(
            &mut ctx.tx,
            ctx.org_id,
            req.client_id,
            &authed.principal,
        )
        .await
        .map_err(instant::mutation_scope_err)?;

        // Currency doctrine (ADR 0002): the credit never converts. A
        // credit riding an invoice adopts the invoice's currency; a
        // free-standing credit names its own.
        let supplied_fx = req.fx_rate.is_some()
            || req.fx_rate_date.is_some()
            || req.fx_source.is_some();
        if req.invoice_id.is_some() && supplied_fx {
            return Err(ApiError::Validation(
                "invoice-linked credit notes inherit the issuing invoice's FX snapshot; \
                 do not supply fx_rate, fx_rate_date or fx_source"
                    .into(),
            ));
        }
        // Match invoice issuance's lock order: lock the linked invoice row
        // before the organization row. The invoice lock also serializes
        // concurrent credits against the same invoice for cumulative rounding.
        if let Some(invoice_id) = req.invoice_id {
            core_db::invoices::lock_invoice_for_issue(&mut ctx.tx, ctx.org_id, invoice_id)
                .await
                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        }
        // The base read, explicit rate conversion and INSERT must share one
        // exclusive organization lock: the credit also updates the org
        // number sequence, and two concurrent issues must serialize before
        // either holds a conflicting lock. change_base_currency waits on it.
        core_db::orgs::lock_base_currency_scope(&mut ctx.tx, ctx.org_id).await?;
        let base_raw = core_db::fx::base_currency(&mut *ctx.tx, ctx.org_id).await?;
        let base = CurrencyCode::new_document(&base_raw)?.as_str().to_string();
        let (currency, invoice_snapshot, invoice_allocation) = match req.invoice_id {
            Some(invoice_id) => {
                let invoice = core_db::invoices::get_invoice(&mut *ctx.tx, ctx.org_id, invoice_id)
                    .await
                    .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
                if invoice.client_id != req.client_id {
                    return Err(ApiError::Validation(
                        "invoice does not belong to the credit's client".into(),
                    ));
                }
                let invoice_currency =
                    CurrencyCode::new_document(&invoice.currency)?.as_str().to_string();
                if let Some(named) = req.currency.as_deref() {
                    let named = CurrencyCode::new_document(named)?.as_str().to_string();
                    if named != invoice_currency {
                        return Err(ApiError::Validation(format!(
                            "currency {named} does not match the invoice's currency {}",
                            invoice.currency
                        )));
                    }
                }
                let (snapshot, allocation) = if invoice_currency == base {
                    (None, None)
                } else {
                    match (
                        invoice.fx_rate_used.clone(),
                        invoice.fx_rate_date,
                        invoice.fx_source.clone(),
                    ) {
                        (Some(rate), Some(date), Some(source)) => {
                            let base_total = invoice.base_total_minor.ok_or_else(|| {
                                ApiError::Validation(
                                    "originating invoice has no locked base total; cannot inherit"
                                        .into(),
                                )
                            })?;
                            let prior_credit_minor =
                                core_db::credit_notes::issued_credit_total_for_invoice(
                                    &mut ctx.tx,
                                    ctx.org_id,
                                    invoice.id,
                                )
                                .await
                                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
                            let prior_credit_base =
                                core_db::credit_notes::issued_credit_base_total_for_invoice(
                                    &mut ctx.tx,
                                    ctx.org_id,
                                    invoice.id,
                                )
                                .await
                                .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
                            (
                                Some((rate, date, source)),
                                Some((
                                    invoice.total_minor,
                                    base_total,
                                    prior_credit_minor,
                                    prior_credit_base,
                                )),
                            )
                        }
                        _ => {
                            return Err(ApiError::Validation(
                                "originating invoice has no locked FX snapshot; cannot inherit"
                                    .into(),
                            ))
                        }
                    }
                };
                (invoice_currency, snapshot, allocation)
            }
            None => {
                let asked = req.currency.clone().ok_or_else(|| {
                    ApiError::Validation(
                        "currency is required for a credit note without an invoice".into(),
                    )
                })?;
                let normalized = CurrencyCode::new_document(&asked)?.as_str().to_string();
                if normalized == base {
                    if supplied_fx {
                        return Err(ApiError::Validation(
                            "base-currency credit notes do not carry an FX snapshot".into(),
                        ));
                    }
                    (normalized, None, None)
                } else {
                    let raw_rate = req.fx_rate.as_deref().ok_or_else(|| {
                        ApiError::Validation(
                            "a foreign-currency credit note without an invoice requires an \
                             explicit fx_rate"
                                .into(),
                        )
                    })?;
                    let from = CurrencyCode::new_document(&normalized)?;
                    let to = CurrencyCode::new_document(&base)?;
                    let rate = FxRate::new(from, to, raw_rate)
                        .map_err(|e| ApiError::Validation(e.to_string()))?;
                    let date = req
                        .fx_rate_date
                        .unwrap_or_else(|| chrono::Utc::now().date_naive());
                    let source = req
                        .fx_source
                        .as_deref()
                        .map(str::trim)
                        .filter(|source| !source.is_empty())
                        .unwrap_or("manual")
                        .to_string();
                    (normalized, Some((rate.db_text(), date, source)), None)
                }
            }
        };
        let convert_snapshot_minor = |amount_minor: i64,
                                      snapshot: &(String, NaiveDate, String)|
         -> ApiResult<i64> {
            let from = CurrencyCode::new_document(&currency)?;
            let to = CurrencyCode::new_document(&base)?;
            let rate = FxRate::from_db_text(from.clone(), to, &snapshot.0)
                .map_err(|e| ApiError::Validation(e.to_string()))?;
            let converted = Money::new(amount_minor, from)
                .convert(&rate)
                .map_err(|e| ApiError::Validation(e.to_string()))?;
            Ok(converted.minor)
        };

        // The lines must account for the whole credit: a document and its
        // detail that disagree are two answers to one question.
        if !req.lines.is_empty() {
            let sum = req.lines.iter().try_fold(0i64, |acc, line| {
                acc.checked_add(line.amount_minor)
            });
            match sum {
                Some(sum) if sum == req.total_minor => {}
                Some(sum) => {
                    return Err(ApiError::Validation(format!(
                        "the lines sum to {sum} but total_minor is {}",
                        req.total_minor
                    )))
                }
                None => {
                    return Err(ApiError::Validation(
                        "the lines sum beyond the money range".into(),
                    ))
                }
            }
        }
        // Reserve the credit-note number before the physical-source row locks:
        // candidate invoicing takes the org sequence first and the cost line
        // second, so the reverse order here would form a lock cycle.
        let number = core_db::invoices::next_number(&mut *ctx.tx, ctx.org_id, "CRN-").await?;
        let id = Uuid::now_v7();
        let mut lines: Vec<CreditNoteLine> = Vec::with_capacity(req.lines.len());
        let mut physical_work: Vec<core_db::credit_notes::PhysicalCreditDisposition> =
            Vec::new();
        let mut physical_sources: std::collections::HashSet<Uuid> =
            std::collections::HashSet::new();
        for (position, line) in req.lines.iter().enumerate() {
            if !is_credit_line_source_kind(&line.source_kind) {
                return Err(ApiError::Validation(format!(
                    "source_kind must be one of {}",
                    CREDIT_LINE_SOURCE_KINDS.join(", ")
                )));
            }
            if line.amount_minor <= 0 {
                return Err(ApiError::Validation(
                    "a credit line carries a positive amount".into(),
                ));
            }
            if line.quantity_minutes < 0 {
                return Err(ApiError::Validation(
                    "quantity_minutes cannot be negative".into(),
                ));
            }
            if !core_db::credit_notes::source_for_client_in_org(
                &mut ctx.tx,
                ctx.org_id,
                req.client_id,
                &line.source_kind,
                line.source_id,
            )
            .await?
            {
                return Err(ApiError::Validation(format!(
                    "source {} {} is not this client's row in this organisation",
                    line.source_kind, line.source_id
                )));
            }
            // A line that names an invoice line must agree with it: the same
            // document the credit is raised against, the same client, and the
            // same source. Otherwise the credit would correct one charge while
            // claiming another.
            if let Some(invoice_line_id) = line.invoice_line_id {
                check_invoice_line_binding(
                    &mut ctx.tx,
                    ctx.org_id,
                    req.client_id,
                    req.invoice_id,
                    &line.source_kind,
                    line.source_id,
                    invoice_line_id,
                )
                .await?;
            }
            match (line.physical, line.disposition.as_deref()) {
                (true, Some(disposition)) if is_credit_line_disposition(disposition) => {}
                (true, Some(disposition)) => {
                    return Err(ApiError::Validation(format!(
                        "disposition must be one of sale_stock, pool, refurbishment, parts, ewaste (got {disposition})"
                    )))
                }
                (true, None) => {
                    return Err(ApiError::Validation(
                        "a physical credit line names what happened to the unit".into(),
                    ))
                }
                (false, Some(_)) => {
                    return Err(ApiError::Validation(
                        "a service credit line carries no disposition".into(),
                    ))
                }
                (false, None) => {}
            }
            if !line.physical
                && (line.location_id.is_some()
                    || line.condition_grade.is_some()
                    || line.data_wipe_ref.is_some()
                    || line.stores_data.is_some()
                    || line.weight.is_some()
                    || line.weight_g.is_some()
                    || line.data_bearing.is_some()
                    || line.data_destruction_required.is_some())
            {
                return Err(ApiError::Validation(
                    "disposition details apply only to a physical credit line".into(),
                ));
            }
            let line_id = Uuid::now_v7();
            let mut invoice_line_id = line.invoice_line_id;
            let mut physical_weight_ng: Option<i128> = None;
            if line.physical && apply_physical {
                let disposition = line.disposition.as_deref().unwrap_or_default();
                require_physical_permission(&authed.principal, disposition)?;
                if line.source_kind != "ticket_cost_line" {
                    return Err(ApiError::Conflict(
                        "a physical credit must correct a priced cost line (ticket_cost_line)"
                            .into(),
                    ));
                }
                let source = core_db::credit_notes::physical_source(
                    &mut ctx.tx,
                    ctx.org_id,
                    line.source_id,
                )
                .await?
                .ok_or_else(|| {
                    ApiError::Conflict(
                        "a physical credit must correct a priced cost line that exists".into(),
                    )
                })?;
                if let Some(ticket_id) = source.ticket_id {
                    let ticket = crate::routes::costs::ticket_for_board_check(
                        &mut ctx.tx,
                        &authed.principal,
                        ctx.org_id,
                        ticket_id,
                        BoardOp::View,
                    )
                    .await?;
                    crate::routes::tickets::require_ticket_visible(
                        &mut ctx.tx,
                        ctx.org_id,
                        &ticket,
                        &authed.principal,
                    )
                    .await?;
                }
                if let Some(project_id) = source.project_id {
                    crate::routes::stock::project_for_stock_draw(
                        &mut ctx.tx,
                        &authed.principal,
                        ctx.org_id,
                        project_id,
                    )
                    .await?;
                }
                let movement_id = source.stock_movement_id.ok_or_else(|| {
                    ApiError::Conflict(
                        "a physical credit must correct a stock consumption; this line did not come from stock"
                            .into(),
                    )
                })?;
                if !physical_sources.insert(line.source_id)
                    || core_db::credit_notes::cost_line_credited(
                        &mut ctx.tx,
                        ctx.org_id,
                        line.source_id,
                    )
                    .await?
                {
                    return Err(ApiError::UniqueConflict {
                        kind: "unit_already_credited",
                        message: "that unit has already been credited and disposed of",
                    });
                }
                if invoice_line_id.is_none() {
                    if let Some(derived) = source.invoice_line_id {
                        check_invoice_line_binding(
                            &mut ctx.tx,
                            ctx.org_id,
                            req.client_id,
                            req.invoice_id,
                            &line.source_kind,
                            line.source_id,
                            derived,
                        )
                        .await?;
                        invoice_line_id = Some(derived);
                    }
                }
                match disposition {
                    "sale_stock" => {
                        if line.location_id.is_none() {
                            return Err(ApiError::Validation(
                                "a sale_stock credit line needs the location to restock into"
                                    .into(),
                            ));
                        }
                    }
                    "pool" | "refurbishment" | "parts" | "ewaste"
                        if line.location_id.is_some() =>
                    {
                        return Err(ApiError::Validation(
                            "location_id applies only to a sale_stock credit line".into(),
                        ));
                    }
                    "pool" | "refurbishment" | "parts" | "ewaste" => {}
                    _ => {}
                }
                if disposition != "pool" {
                    if line.stores_data.is_some() {
                        return Err(ApiError::Validation(
                            "stores_data applies only to a pool credit line".into(),
                        ));
                    }
                    if line.condition_grade.is_some() || line.data_wipe_ref.is_some() {
                        return Err(ApiError::Validation(
                            "condition_grade and data_wipe_ref apply only to a pool credit line"
                                .into(),
                        ));
                    }
                }
                if let Some(grade) = line.condition_grade.as_deref() {
                    let grade = grade.trim();
                    if !grade.is_empty() && !core_domain::entities::is_valid_return_condition(grade)
                    {
                        return Err(ApiError::Validation(
                            "condition_grade must be one of: good, fair, damaged".into(),
                        ));
                    }
                }
                if let Some(wipe) = line.data_wipe_ref.as_deref() {
                    let wipe = wipe.trim();
                    if wipe.chars().count() > 200 {
                        return Err(ApiError::Validation(
                            "data_wipe_ref must be at most 200 characters".into(),
                        ));
                    }
                }
                if disposition == "pool" {
                    let Some(stores_data) = line.stores_data else {
                        return Err(ApiError::Validation(
                            "answer stores_data on a pool credit line: true or false decides whether the unit needs wipe evidence"
                                .into(),
                        ));
                    };
                    let has_wipe = line
                        .data_wipe_ref
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|wipe| !wipe.is_empty());
                    if stores_data && !has_wipe {
                        return Err(ApiError::Validation(
                            "a device that stores data needs its wipe evidence before it returns to the pool".into(),
                        ));
                    }
                }
                if line.weight.is_some() && line.weight_g.is_some() {
                    return Err(ApiError::Validation(
                        "send either weight or weight_g, not both".into(),
                    ));
                }
                if disposition == "ewaste" {
                    physical_weight_ng = crate::weight::resolve_mass_input_wide(
                        line.weight.as_ref(),
                        line.weight_g,
                        "credit line weight",
                    )?;
                    if line.data_destruction_required == Some(true)
                        && line.data_bearing != Some(true)
                    {
                        return Err(ApiError::Validation(
                            "data_destruction_required needs data_bearing".into(),
                        ));
                    }
                } else {
                    if line.weight.is_some() || line.weight_g.is_some() {
                        return Err(ApiError::Validation(
                            "weight applies only to an ewaste credit line".into(),
                        ));
                    }
                    if line.data_bearing == Some(true)
                        || line.data_destruction_required == Some(true)
                    {
                        return Err(ApiError::Validation(
                            "data-bearing flags apply only to an ewaste credit line".into(),
                        ));
                    }
                }
                let grade = line
                    .condition_grade
                    .as_deref()
                    .map(str::trim)
                    .filter(|g| !g.is_empty())
                    .map(str::to_string);
                let wipe = line
                    .data_wipe_ref
                    .as_deref()
                    .map(str::trim)
                    .filter(|w| !w.is_empty())
                    .map(str::to_string);
                physical_work.push(core_db::credit_notes::PhysicalCreditDisposition {
                    credit_note_id: id,
                    credit_note_line_id: line_id,
                    credit_note_number: String::new(),
                    client_id: req.client_id,
                    source_id: line.source_id,
                    stock_movement_id: movement_id,
                    disposition: disposition.to_string(),
                    location_id: line.location_id,
                    condition_grade: grade,
                    data_wipe_ref: wipe,
                    weight_ng: physical_weight_ng,
                    data_bearing: disposition == "ewaste" && line.data_bearing == Some(true),
                    data_destruction_required: disposition == "ewaste"
                        && line.data_destruction_required == Some(true),
                    user_id,
                    user_display_name: authed.principal.user.display_name.clone(),
                });
            }
            let base_amount_minor = match invoice_snapshot.as_ref() {
                Some(snapshot) => {
                    let computed = convert_snapshot_minor(line.amount_minor, snapshot)?;
                    if let Some(supplied) = line.base_amount_minor {
                        if supplied != computed {
                            return Err(ApiError::Validation(format!(
                                "line base_amount_minor {supplied} does not match the locked \
                                 FX conversion {computed}"
                            )));
                        }
                    }
                    Some(computed)
                }
                None => {
                    if line.base_amount_minor.is_some() {
                        return Err(ApiError::Validation(
                            "base-currency credit lines do not carry base_amount_minor".into(),
                        ));
                    }
                    None
                }
            };
            lines.push(CreditNoteLine {
                id: line_id,
                org_id: ctx.org_id,
                credit_note_id: id,
                source_kind: line.source_kind.clone(),
                source_id: line.source_id,
                invoice_line_id,
                description: line.description.trim().to_string(),
                quantity_minutes: line.quantity_minutes,
                amount_minor: line.amount_minor,
                base_amount_minor,
                fx_rate_used: invoice_snapshot.as_ref().map(|s| s.0.clone()),
                fx_rate_date: invoice_snapshot.as_ref().map(|s| s.1),
                fx_source: invoice_snapshot.as_ref().map(|s| s.2.clone()),
                physical: line.physical,
                disposition: line.disposition.clone(),
                position: position as i32,
                created_at: chrono::Utc::now(),
            });
        }

        if !lines.is_empty() {
            if let Some((invoice_total, _, prior_credit_minor, _)) = invoice_allocation {
                let Some(cumulative_credit) = prior_credit_minor.checked_add(req.total_minor) else {
                    return Err(ApiError::Validation(
                        "credit total exceeds the money range".into(),
                    ));
                };
                if invoice_total > 0 && cumulative_credit > invoice_total {
                    return Err(ApiError::Validation(format!(
                        "credit notes against this invoice would total {cumulative_credit}, exceeding the invoice total {invoice_total}"
                    )));
                }
            }
        }
        let base_total_minor = match invoice_snapshot.as_ref() {
            Some(snapshot) => {
                if lines.is_empty() {
                    if let Some((
                        invoice_total,
                        invoice_base_total,
                        prior_credit_minor,
                        prior_credit_base,
                    )) = invoice_allocation
                    {
                        if invoice_total <= 0 {
                            return Err(ApiError::Validation(
                                "originating invoice total must be positive to allocate a credit"
                                    .into(),
                            ));
                        }
                        let Some(cumulative_credit) =
                            prior_credit_minor.checked_add(req.total_minor)
                        else {
                            return Err(ApiError::Validation(
                                "credit total exceeds the money range".into(),
                            ));
                        };
                        if cumulative_credit > invoice_total {
                            return Err(ApiError::Validation(format!(
                                "credit notes against this invoice would total {cumulative_credit}, exceeding the invoice total {invoice_total}"
                            )));
                        }
                        // Target base for all issued credits against the invoice,
                        // then subtract the base surviving credits already hold.
                        // A voided credit can leave the surviving base above the
                        // target, so the new credit's own base floors at zero.
                        let target = core_domain::fx::div_half_even(
                            cumulative_credit as i128 * invoice_base_total as i128,
                            invoice_total as i128,
                        );
                        let target = i64::try_from(target).map_err(|_| {
                            ApiError::Validation(
                                "credit base total exceeds the money range".into(),
                            )
                        })?;
                        Some(if target > prior_credit_base {
                            target.checked_sub(prior_credit_base).ok_or_else(|| {
                                ApiError::Validation(
                                    "credit base total exceeds the money range".into(),
                                )
                            })?
                        } else {
                            0
                        })
                    } else {
                        Some(convert_snapshot_minor(req.total_minor, snapshot)?)
                    }
                } else {
                    Some(
                        lines
                            .iter()
                            .try_fold(0i64, |acc, line| {
                                acc.checked_add(line.base_amount_minor.unwrap_or(0))
                            })
                            .ok_or_else(|| {
                                ApiError::Validation(
                                    "the line base amounts sum beyond the money range".into(),
                                )
                            })?,
                    )
                }
            }
            None => None,
        };
        let note = CreditNote {
            id,
            org_id: ctx.org_id,
            number,
            client_id: req.client_id,
            issued_against_invoice_id: req.invoice_id,
            status: CreditNoteStatus::Issued,
            currency,
            total_minor: req.total_minor,
            applied_minor: 0,
            refunded_minor: 0,
            reason: req.reason.clone(),
            fx_rate_used: invoice_snapshot.as_ref().map(|s| s.0.clone()),
            fx_rate_date: invoice_snapshot.as_ref().map(|s| s.1),
            fx_source: invoice_snapshot.as_ref().map(|s| s.2.clone()),
            base_total_minor,
            created_by: Some(user_id),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        note.validate().map_err(ApiError::from)?;
        core_db::credit_notes::insert_credit_note(&mut *ctx.tx, &note).await?;
        core_db::credit_notes::insert_lines(&mut ctx.tx, ctx.org_id, id, &lines).await?;
        for work in &mut physical_work {
            work.credit_note_number = note.number.clone();
            let outcome =
                core_db::credit_notes::apply_physical_disposition(&mut ctx.tx, ctx.org_id, work)
                    .await?;
            if let Some(movement) = outcome.stock_movement.as_ref() {
                crate::routes::stock::emit_movement_side_effects(&mut ctx, org_id, movement, None)
                    .await?;
            }
        }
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
            types::CREDIT_NOTE_ISSUED,
            ENTITY,
            Some(id.to_string().as_str()),
            &serde_json::to_value(CreditNoteIssued {
                credit_note_id: id,
                number: note.number.clone(),
                client_id: note.client_id,
                invoice_id: note.issued_against_invoice_id,
                currency: note.currency.clone(),
                total_minor: note.total_minor,
                reason: note.reason.clone(),
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &core_domain::entities::AuditEvent {
                id: Uuid::now_v7(),
                org_id: ctx.org_id,
                actor: core_domain::entities::Actor::Human(user_id),
                action: "billing.credit_note_issued".to_string(),
                entity_type: Some(ENTITY.to_string()),
                entity_id: Some(id.to_string()),
                detail: serde_json::json!({
                    "number": note.number,
                    "client_id": note.client_id,
                    "total_minor": note.total_minor,
                    "currency": note.currency,
                }),
                ip: None,
                occurred_at: note.created_at,
            },
        )
        .await?;
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY,
                entity_id: id,
                op: "create",
                seq: write_seq,
                before: None,
                after: serde_json::to_value(&note).unwrap_or(Value::Null),
                updated_at: note.updated_at,
                key: key.as_deref(),
                payload: &note,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(CreditNoteMutationResponse {
                credit_note: note,
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

/// GET /api/credit-notes — newest first, client/status filters.
#[utoipa::path(
    operation_id = "credit_notes_list",
    get,
    path = "/api/credit-notes",
    tag = "billing",
    security(("bearer" = [])),
    params(CreditNoteListQuery),
    responses((status = 200, body = [CreditNote]))
)]
pub async fn list(
    State(state): State<AppState>,
    extensions: Extensions,
    Query(q): Query<CreditNoteListQuery>,
) -> ApiResult<Json<Vec<CreditNote>>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::View))?;
    let filters = core_db::credit_notes::CreditNoteFilters {
        client_id: q.client_id,
        status: q.status,
    };
    // RLS-scoped read (pool carries no app.org_id GUC).
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(
        &mut tx,
        authed.principal.user.org_id,
        authed.principal.user.id,
    )
    .await
    .map_err(ApiError::from)?;
    let notes = core_db::credit_notes::list_credit_notes(
        &mut *tx,
        authed.principal.user.org_id,
        &filters,
        200,
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(notes))
}

/// GET /api/credit-notes/{id} — the credit plus its application ledger.
#[utoipa::path(
    operation_id = "credit_notes_get",
    get,
    path = "/api/credit-notes/{id}",
    tag = "billing",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    responses(
        (status = 200, body = CreditNoteDetail),
        (status = 404, description = "not visible in scope")
    )
)]
pub async fn get_one(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<CreditNoteDetail>> {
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
    let note =
        core_db::credit_notes::get_credit_note(&mut *tx, authed.principal.user.org_id, id).await?;
    let applications =
        core_db::credit_notes::list_applications(&mut *tx, authed.principal.user.org_id, id)
            .await?;
    let lines =
        core_db::credit_notes::list_lines(&mut *tx, authed.principal.user.org_id, id).await?;
    tx.commit().await.map_err(ApiError::from)?;
    let remaining_minor = note.remaining_minor();
    Ok(Json(CreditNoteDetail {
        credit_note: note,
        remaining_minor,
        applications,
        lines,
    }))
}

/// POST /api/credit-notes/{id}/apply — allocate part of the remaining
/// credit onto an issued invoice. The allocation inserts a real payment
/// receipt (provider `credit_note`) through the same apply path as
/// ordinary payments, then moves the credit's counter in the SAME
/// transaction (both compare-and-set: over-allocation is impossible).
#[utoipa::path(
    operation_id = "credit_notes_apply",
    post,
    path = "/api/credit-notes/{id}/apply",
    tag = "billing",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = ApplyCreditNoteRequest,
    responses(
        (status = 200, body = CreditNoteAllocationResponse),
        (status = 404, description = "credit note or invoice not visible in scope"),
        (status = 409, description = "not enough remaining credit, invoice not payable, version conflict, or idempotency key reused"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn apply(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<ApplyCreditNoteRequest>,
) -> ApiResult<Json<CreditNoteAllocationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Create))?;
    require_permission(&authed.principal, Permission::ViewFinancials)?;
    if req.amount_minor <= 0 {
        return Err(ApiError::Validation("amount_minor must be positive".into()));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: "credit_note_allocation",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        core_db::credit_notes::lock_credit_note(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let note = core_db::credit_notes::get_credit_note(&mut *ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if note.status != CreditNoteStatus::Issued {
            return Err(ApiError::Conflict(
                "credit note is void; no credit remains to apply".into(),
            ));
        }
        let invoice = core_db::invoices::get_invoice(&mut *ctx.tx, org_id, req.invoice_id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if invoice.client_id != note.client_id {
            return Err(ApiError::Validation(
                "invoice does not belong to the credit note's client".into(),
            ));
        }
        if !invoice.currency.eq_ignore_ascii_case(&note.currency) {
            return Err(ApiError::Validation(format!(
                "invoice currency {} does not match the credit note's currency {}",
                invoice.currency, note.currency
            )));
        }
        if invoice.status != InvoiceStatus::Issued {
            return Err(ApiError::Conflict(format!(
                "credit can only apply to issued invoices; this one is {}",
                invoice.status.as_str()
            )));
        }
        let outstanding = invoice.total_minor.saturating_sub(invoice.total_paid_minor);
        if req.amount_minor > outstanding {
            return Err(ApiError::Conflict(format!(
                "allocation exceeds the invoice's outstanding balance ({outstanding} minor units)"
            )));
        }
        if req.amount_minor > note.remaining_minor() {
            return Err(ApiError::Conflict(format!(
                "allocation exceeds the credit's remaining value ({} minor units)",
                note.remaining_minor()
            )));
        }

        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: ENTITY,
                entity_id: id,
                version: req.instant.version,
            },
        )
        .await?;

        // The money move: a real receipt through the ordinary payment
        // path (paid-state transition + overpayment guards included). The
        // receipt reuses the credit's locked historical snapshot; it never
        // locks a fresh rate over an earlier document.
        let base = core_db::fx::base_currency(&mut *ctx.tx, org_id).await?;
        let note_is_base = CurrencyCode::new_document(&note.currency)?.as_str()
            == CurrencyCode::new_document(&base)?.as_str();
        let (payment_rate, payment_date, payment_source, payment_base) = if note_is_base {
            (None, None, None, None)
        } else {
            match (
                note.fx_rate_used.as_deref(),
                note.fx_rate_date,
                note.fx_source.as_deref(),
            ) {
                (Some(rate_text), Some(date), Some(source)) => {
                    let from = CurrencyCode::new_document(&note.currency)?;
                    let to = CurrencyCode::new_document(&base)?;
                    let _rate = FxRate::from_db_text(from, to, rate_text)
                        .map_err(|e| ApiError::Validation(e.to_string()))?;
                    let locked_base_total = note.base_total_minor.ok_or_else(|| {
                        ApiError::Validation(
                            "credit note has no locked base total; cannot apply without one".into(),
                        )
                    })?;
                    if note.total_minor <= 0 {
                        return Err(ApiError::Validation(
                            "credit note total must be positive to allocate a receipt".into(),
                        ));
                    }
                    let applied_after = note
                        .applied_minor
                        .checked_add(req.amount_minor)
                        .ok_or_else(|| {
                            ApiError::Validation(
                                "credit application exceeds the money range".into(),
                            )
                        })?;
                    let before = core_domain::fx::div_half_even(
                        note.applied_minor as i128 * locked_base_total as i128,
                        note.total_minor as i128,
                    );
                    let after = core_domain::fx::div_half_even(
                        applied_after as i128 * locked_base_total as i128,
                        note.total_minor as i128,
                    );
                    let base_amount = i64::try_from(after - before).map_err(|_| {
                        ApiError::Validation(
                            "credit application base amount exceeds the money range".into(),
                        )
                    })?;
                    (
                        Some(rate_text.to_string()),
                        Some(date),
                        Some(source.to_string()),
                        Some(base_amount),
                    )
                }
                _ => {
                    return Err(ApiError::Validation(
                        "credit note has no locked FX snapshot; a foreign-currency credit \
                             cannot be applied without its historical rate"
                            .into(),
                    ))
                }
            }
        };
        let payment = InvoicePayment {
            id: Uuid::now_v7(),
            org_id,
            invoice_id: req.invoice_id,
            amount_minor: req.amount_minor,
            currency: note.currency.clone(),
            fx_rate_used: payment_rate,
            fx_rate_date: payment_date,
            fx_source: payment_source,
            base_amount_minor: payment_base,
            provider: CREDIT_PROVIDER.to_string(),
            provider_ref: Some(note.number.clone()),
            notes: None,
            received_at: chrono::Utc::now(),
            created_by: Some(user_id),
        };
        core_db::invoices::insert_payment(&mut *ctx.tx, &payment).await?;
        // The allocation was checked against this invoice's total, so the
        // total is part of the predicate: an invoice edited or settled
        // between the read and here refuses with a typed 409 instead of
        // consuming credit against a total that no longer exists.
        let after_invoice = core_db::invoices::apply_payment_total_expecting(
            &mut ctx.tx,
            org_id,
            req.invoice_id,
            req.amount_minor,
            invoice.total_minor,
        )
        .await?;

        // The credit-side counter: compare-and-set on remaining value.
        let after_note =
            core_db::credit_notes::apply_credit(&mut *ctx.tx, org_id, id, req.amount_minor)
                .await?
                .ok_or_else(|| {
                    ApiError::Conflict(
                        "credit note no longer has enough remaining value; retry".into(),
                    )
                })?;

        // The credit-side ledger row.
        let application = CreditNoteApplication {
            id: Uuid::now_v7(),
            org_id,
            credit_note_id: id,
            invoice_id: req.invoice_id,
            amount_minor: req.amount_minor,
            payment_id: Some(payment.id),
            created_by: Some(user_id),
            created_at: chrono::Utc::now(),
        };
        core_db::credit_notes::insert_application(&mut *ctx.tx, &application).await?;

        // Co-emissions: the invoice receipt (same payload shape as the
        // payment path) + the credit-side allocation.
        ctx.emit(
            types::INVOICE_PAYMENT_RECORDED,
            "invoice_payment",
            Some(payment.id.to_string().as_str()),
            &serde_json::to_value(InvoicePaymentRecorded {
                payment: payment.clone(),
                invoice_status: after_invoice.status.as_str().to_string(),
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        ctx.emit(
            types::CREDIT_NOTE_APPLIED,
            ENTITY,
            Some(id.to_string().as_str()),
            &serde_json::to_value(CreditNoteApplied {
                credit_note_id: id,
                credit_note_number: after_note.number.clone(),
                invoice_id: req.invoice_id,
                amount_minor: req.amount_minor,
                currency: after_note.currency.clone(),
                applied_minor: after_note.applied_minor,
                remaining_minor: after_note.remaining_minor(),
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &core_domain::entities::AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: core_domain::entities::Actor::Human(user_id),
                action: "billing.credit_note_applied".to_string(),
                entity_type: Some(ENTITY.to_string()),
                entity_id: Some(id.to_string()),
                detail: serde_json::json!({
                    "number": after_note.number,
                    "invoice_id": req.invoice_id,
                    "amount_minor": req.amount_minor,
                }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;

        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY,
                entity_id: id,
                op: "credit_apply",
                seq: write_seq,
                before: Some(serde_json::to_value(&note).unwrap_or(Value::Null)),
                after: serde_json::to_value(&after_note).unwrap_or(Value::Null),
                updated_at: after_note.updated_at,
                key: key.as_deref(),
                payload: &AllocationPayload {
                    credit_note: &after_note,
                    invoice: &after_invoice,
                    payment: &payment,
                },
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(CreditNoteAllocationResponse {
                credit_note: after_note,
                invoice: Some(after_invoice),
                payment: Some(payment),
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

/// The stored allocation payload (metadata merges in on record) so a
/// replay deserializes into [`CreditNoteAllocationResponse`] verbatim.
#[derive(Debug, Serialize)]
struct AllocationPayload<'a> {
    credit_note: &'a CreditNote,
    invoice: &'a Invoice,
    payment: &'a InvoicePayment,
}

/// POST /api/credit-notes/{id}/refund — pay part of the remaining credit
/// back to the client. v1 approves the refund locally (none-mode
/// provider, exactly like charges); the amount may never exceed the
/// remaining credit.
#[utoipa::path(
    operation_id = "credit_notes_refund",
    post,
    path = "/api/credit-notes/{id}/refund",
    tag = "billing",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = RefundCreditNoteRequest,
    responses(
        (status = 200, body = CreditNoteAllocationResponse),
        (status = 404, description = "credit note not visible in scope"),
        (status = 409, description = "not enough remaining credit, version conflict, or idempotency key reused"),
        (status = 422, description = "validation failure")
    )
)]
pub async fn refund(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<RefundCreditNoteRequest>,
) -> ApiResult<Json<CreditNoteAllocationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Create))?;
    require_permission(&authed.principal, Permission::ViewFinancials)?;
    if req.amount_minor <= 0 {
        return Err(ApiError::Validation("amount_minor must be positive".into()));
    }
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
    let fingerprint = serde_json::to_value(&req).unwrap_or(Value::Null);
    let key = req.instant.idempotency_key.clone();

    let outcome = org_tx::with_org_tx(&state, org_id, user_id, |mut ctx| async move {
        if let InstantClaim::Replay(stored) = instant::claim(
            &mut ctx,
            instant::ClaimSpec {
                entity: "credit_note_allocation",
                entity_id: Some(id),
                key: key.as_deref(),
                fingerprint: &fingerprint,
            },
        )
        .await?
        {
            return Ok((ctx, MutationOutcome::Replayed(stored)));
        }
        core_db::credit_notes::lock_credit_note(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let note = core_db::credit_notes::get_credit_note(&mut *ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if note.status != CreditNoteStatus::Issued {
            return Err(ApiError::Conflict(
                "credit note is void; no credit remains to refund".into(),
            ));
        }
        if req.amount_minor > note.remaining_minor() {
            return Err(ApiError::Conflict(format!(
                "refund exceeds the credit's remaining value ({} minor units)",
                note.remaining_minor()
            )));
        }
        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: ENTITY,
                entity_id: id,
                version: req.instant.version,
            },
        )
        .await?;
        let after =
            core_db::credit_notes::refund_credit(&mut *ctx.tx, org_id, id, req.amount_minor)
                .await?
                .ok_or_else(|| {
                    ApiError::Conflict(
                        "credit note no longer has enough remaining value; retry".into(),
                    )
                })?;
        ctx.emit(
            types::CREDIT_NOTE_REFUNDED,
            ENTITY,
            Some(id.to_string().as_str()),
            &serde_json::to_value(CreditNoteRefunded {
                credit_note_id: id,
                credit_note_number: after.number.clone(),
                amount_minor: req.amount_minor,
                currency: after.currency.clone(),
                refunded_minor: after.refunded_minor,
                remaining_minor: after.remaining_minor(),
            })
            .unwrap_or_else(|_| serde_json::json!({})),
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &core_domain::entities::AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: core_domain::entities::Actor::Human(user_id),
                action: "billing.credit_note_refunded".to_string(),
                entity_type: Some(ENTITY.to_string()),
                entity_id: Some(id.to_string()),
                detail: serde_json::json!({
                    "number": after.number,
                    "amount_minor": req.amount_minor,
                    "notes": req.notes,
                }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY,
                entity_id: id,
                op: "credit_refund",
                seq: write_seq,
                before: Some(serde_json::to_value(&note).unwrap_or(Value::Null)),
                after: serde_json::to_value(&after).unwrap_or(Value::Null),
                updated_at: after.updated_at,
                key: key.as_deref(),
                payload: &RefundPayload {
                    credit_note: &after,
                },
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(CreditNoteAllocationResponse {
                credit_note: after,
                invoice: None,
                payment: None,
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

/// The stored refund payload (metadata merges in on record).
#[derive(Debug, Serialize)]
struct RefundPayload<'a> {
    credit_note: &'a CreditNote,
}

/// POST /api/credit-notes/{id}/void — withdraw a note that has moved
/// nothing. Terminal.
#[utoipa::path(
    operation_id = "credit_notes_void",
    post,
    path = "/api/credit-notes/{id}/void",
    tag = "billing",
    security(("bearer" = [])),
    params(("id" = Uuid, Path)),
    request_body = VoidCreditNoteRequest,
    responses(
        (status = 200, body = CreditNoteMutationResponse),
        (status = 404, description = "credit note not visible in scope"),
        (status = 409, description = "already void, has allocations, version conflict, or idempotency key reused")
    )
)]
pub async fn void(
    State(state): State<AppState>,
    extensions: Extensions,
    Path(id): Path<Uuid>,
    Json(req): Json<VoidCreditNoteRequest>,
) -> ApiResult<Json<CreditNoteMutationResponse>> {
    let authed = authed::<crate::auth::AuthedUser>(&extensions)?;
    require_permission(&authed.principal, commercial(Action::Edit))?;
    require_permission(&authed.principal, Permission::ViewFinancials)?;
    let org_id = authed.principal.user.org_id;
    let user_id = authed.principal.user.id;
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
        core_db::credit_notes::lock_credit_note(&mut ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        let note = core_db::credit_notes::get_credit_note(&mut *ctx.tx, org_id, id)
            .await
            .map_err(|e| instant::mutation_scope_err(ApiError::from(e)))?;
        if note.status != CreditNoteStatus::Issued {
            return Err(ApiError::Conflict("credit note is already void".into()));
        }
        if note.applied_minor > 0 || note.refunded_minor > 0 {
            return Err(ApiError::Conflict(
                "a credit note with allocations cannot be voided; issue a reversal credit instead"
                    .into(),
            ));
        }
        if core_db::credit_notes::has_physical_disposition(&mut ctx.tx, org_id, id).await? {
            return Err(ApiError::Conflict(
                "a credit note that committed a physical disposition cannot be voided".into(),
            ));
        }
        let write_seq = instant::entity_seq(
            &mut ctx,
            instant::SeqSpec {
                entity: ENTITY,
                entity_id: id,
                version: req.instant.version,
            },
        )
        .await?;
        let after = core_db::credit_notes::void_credit_note(&mut *ctx.tx, org_id, id)
            .await?
            .ok_or_else(|| {
                ApiError::Conflict("credit note left its voidable state; retry".into())
            })?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &core_domain::entities::AuditEvent {
                id: Uuid::now_v7(),
                org_id,
                actor: core_domain::entities::Actor::Human(user_id),
                action: "billing.credit_note_voided".to_string(),
                entity_type: Some(ENTITY.to_string()),
                entity_id: Some(id.to_string()),
                detail: serde_json::json!({ "number": after.number }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;
        let mutation = instant::record(
            &mut ctx,
            instant::RecordSpec {
                entity: ENTITY,
                entity_id: id,
                op: "void",
                seq: write_seq,
                before: Some(serde_json::to_value(&note).unwrap_or(Value::Null)),
                after: serde_json::to_value(&after).unwrap_or(Value::Null),
                updated_at: after.updated_at,
                key: key.as_deref(),
                payload: &after,
                provenance: Default::default(),
            },
        )
        .await?;
        Ok((
            ctx,
            MutationOutcome::Applied(CreditNoteMutationResponse {
                credit_note: after,
                mutation,
            }),
        ))
    })
    .await?;

    Ok(Json(outcome.into_response()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_service_credit_serialization_omits_new_optional_fields() {
        let req: IssueCreditNoteRequest = serde_json::from_value(serde_json::json!({
            "client_id": Uuid::nil(),
            "total_minor": 100,
            "currency": "USD",
            "lines": [{
                "source_kind": "contract_line",
                "source_id": Uuid::nil(),
                "description": "Goodwill",
                "amount_minor": 100
            }],
            "idempotency_key": "legacy-key"
        }))
        .expect("legacy request parses");
        let serialized = serde_json::to_value(&req).expect("request serializes");
        let line = &serialized["lines"][0];
        for field in [
            "location_id",
            "condition_grade",
            "data_wipe_ref",
            "stores_data",
            "weight",
            "weight_g",
            "data_bearing",
            "data_destruction_required",
        ] {
            assert!(
                line.get(field).is_none(),
                "{field} must stay out of legacy request fingerprints"
            );
        }
        assert_eq!(line["disposition"], Value::Null);
    }
}
