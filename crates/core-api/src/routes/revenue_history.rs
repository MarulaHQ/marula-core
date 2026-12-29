//! Recurring-revenue version write path (issue #527).
//!
//! Kept as one helper so contract create and update append facts identically:
//! both compare a fresh snapshot against the latest version, skip MRR-neutral
//! edits, classify the movement with the pure domain function, lock or mark
//! FX explicitly, append the version, ensure the org coverage row, and emit
//! `contract.revenue_changed` in the caller's transaction.

use crate::error::{ApiError, ApiResult};
use crate::org_tx::OrgTx;
use chrono::{NaiveDate, Utc};
use core_domain::entities::{Contract, ContractRevenueVersion, ContractType};
use core_domain::events::{types, ContractRevenueChanged};
use core_domain::revenue::{
    classify_movement, is_mrr_contract_type, unit_quantity, RevenueSnapshot,
};
use uuid::Uuid;

fn snapshot_from_version(version: &ContractRevenueVersion) -> RevenueSnapshot {
    RevenueSnapshot {
        client_id: version.client_id,
        contract_type: version.contract_type,
        status: version.contract_status,
        currency: version.currency.clone(),
        billing_frequency: version.billing_frequency,
        effective_from: version.contract_effective_from,
        effective_until: version.contract_effective_until,
        period_amount_minor: version.period_amount_minor,
        monthly_amount_minor: version.monthly_amount_minor,
        unit_price_minor: version.unit_price_minor,
        unit_quantity: version.unit_quantity,
        included: version.included,
    }
}

/// Appends a version when the contract's MRR facts changed (or when a first
/// recurring-revenue version is created / a contract leaves MRR), and emits
/// the outbox event in the same transaction. Returns `None` when the edit is
/// MRR-neutral and no fact row is written.
pub(crate) async fn append_contract_revenue_version(
    ctx: &mut OrgTx<'_>,
    contract: &Contract,
    actor_user_id: Uuid,
    today_utc: NaiveDate,
) -> ApiResult<Option<ContractRevenueVersion>> {
    let org_id = ctx.org_id;
    let latest =
        core_db::revenue_history::latest_version(&mut *ctx.tx, org_id, contract.id).await?;
    let current_is_mrr = is_mrr_contract_type(contract.contract_type);

    // A non-MRR contract with no revenue history (or still non-MRR) is not
    // tracked; only its invoice lines carry its money.
    if latest.is_none() && !current_is_mrr {
        return Ok(None);
    }
    if let Some(previous) = &latest {
        if !is_mrr_contract_type(previous.contract_type) && !current_is_mrr {
            return Ok(None);
        }
    }

    let per_unit_quantity = if contract.contract_type == ContractType::PerUnit {
        let counts =
            core_db::contracts::count_units(&mut ctx.tx, org_id, contract.client_id).await?;
        Some(unit_quantity(contract, counts.devices, counts.users))
    } else {
        None
    };
    let snapshot = RevenueSnapshot::from_contract(contract, per_unit_quantity)
        .map_err(|e| ApiError::Validation(format!("contract revenue fact is incomplete: {e}")))?;

    let previous_snapshot = latest.as_ref().map(snapshot_from_version);
    if let Some(previous) = &previous_snapshot {
        if previous.same_mrr_facts(&snapshot) {
            return Ok(None);
        }
    }

    let had_included_before = if latest.is_some() {
        core_db::revenue_history::has_included_before(&mut *ctx.tx, org_id, contract.id).await?
    } else {
        false
    };
    let movement = match previous_snapshot.as_ref() {
        Some(previous) => classify_movement(Some(previous), &snapshot, had_included_before),
        None => classify_movement(None, &snapshot, had_included_before),
    };

    // A live version takes effect from the UTC date it is recorded, or from
    // the contract's start date when that lies further ahead. Backdated edits
    // never rewrite the past; the failure path records new facts forward.
    let version_effective_on = if contract.effective_from > today_utc {
        contract.effective_from
    } else {
        today_utc
    };

    let (base_currency, locked) = crate::routes::fx::lock_snapshot_allow_unconverted(
        &mut ctx.tx,
        org_id,
        snapshot.monthly_amount_minor,
        &contract.currency,
        today_utc,
    )
    .await?;
    let (base_monthly_amount_minor, fx_rate_used, fx_rate_date, fx_source) =
        if contract.currency == base_currency {
            (Some(snapshot.monthly_amount_minor), None, None, None)
        } else if let Some(lock) = locked {
            (
                Some(lock.base_amount_minor),
                Some(lock.rate_used),
                Some(lock.rate_date),
                Some(lock.source),
            )
        } else {
            (None, None, None, None)
        };

    let version_no =
        core_db::revenue_history::next_version_no(&mut *ctx.tx, org_id, contract.id).await?;
    let version = ContractRevenueVersion {
        id: Uuid::now_v7(),
        org_id,
        contract_id: contract.id,
        client_id: contract.client_id,
        version_no,
        origin: "live".into(),
        movement,
        contract_type: contract.contract_type,
        contract_status: contract.status,
        included: snapshot.included,
        currency: contract.currency.clone(),
        billing_frequency: contract.billing_frequency,
        period_amount_minor: snapshot.period_amount_minor,
        monthly_amount_minor: snapshot.monthly_amount_minor,
        unit_price_minor: if contract.contract_type == ContractType::PerUnit {
            contract.unit_price_minor
        } else {
            None
        },
        unit_quantity: per_unit_quantity,
        contract_effective_from: contract.effective_from,
        contract_effective_until: contract.effective_until,
        version_effective_on,
        base_currency,
        base_monthly_amount_minor,
        fx_rate_used,
        fx_rate_date,
        fx_source,
        recorded_at: Utc::now(),
        recorded_by: Some(actor_user_id),
    };
    core_db::revenue_history::insert_version(&mut *ctx.tx, &version).await?;
    core_db::revenue_history::ensure_coverage(&mut *ctx.tx, org_id, today_utc).await?;
    ctx.emit(
        types::CONTRACT_REVENUE_CHANGED,
        "contract",
        Some(contract.id.to_string().as_str()),
        &serde_json::to_value(ContractRevenueChanged {
            version: version.clone(),
        })
        .unwrap_or_else(|_| serde_json::json!({})),
    )
    .await?;
    Ok(Some(version))
}
