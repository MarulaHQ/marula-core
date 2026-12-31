//! Shared helpers for the business-analytics report and BI dataset surfaces.
//!
//! Purpose: one place for month-window validation, restricted-client
//! visibility and the small numeric helpers the analytics reports share.
//! Every statement these routes execute reads ONLY `ops.v1_*` read-model
//! views; restricted-client visibility is resolved separately from the
//! client directory and applied as a parameter to those view queries.

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use core_domain::entities::Principal;
use uuid::Uuid;

/// Maximum inclusive month span accepted by the month-bucketed reports.
pub const MAX_MONTH_SPAN: i32 = 36;

/// First day of the month containing `date`.
#[must_use]
pub fn first_of_month(date: NaiveDate) -> NaiveDate {
    NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date)
}

/// Shifts a first-of-month date by `delta` months, keeping day 1. Returns
/// `None` when the shifted month is outside `NaiveDate`'s representable
/// calendar (callers that walk a month range must not silently stall).
#[must_use]
pub fn checked_shift_month(month: NaiveDate, delta: i32) -> Option<NaiveDate> {
    let zero = i64::from(month.year()) * 12 + i64::from(month.month() - 1) + i64::from(delta);
    let year = i32::try_from(zero.div_euclid(12)).ok()?;
    let month_no = u32::try_from(zero.rem_euclid(12) + 1).ok()?;
    NaiveDate::from_ymd_opt(year, month_no, 1)
}

/// Shifts a first-of-month date by `delta` months, keeping day 1.
#[must_use]
pub fn shift_month(month: NaiveDate, delta: i32) -> NaiveDate {
    checked_shift_month(month, delta).unwrap_or(month)
}

/// Last day of the month starting at `month`.
#[must_use]
pub fn end_of_month(month: NaiveDate) -> NaiveDate {
    shift_month(first_of_month(month), 1) - chrono::Duration::days(1)
}

/// Inclusive whole-month difference `(to_month - from_month)`.
#[must_use]
pub fn months_between(from: NaiveDate, to: NaiveDate) -> i32 {
    let a = first_of_month(from);
    let b = first_of_month(to);
    (b.year() - a.year()) * 12
        + (i32::try_from(b.month()).unwrap_or(1) - i32::try_from(a.month()).unwrap_or(1))
}

/// Resolves a month-bucketed window. Defaults to the trailing 12 months
/// ending in the current UTC month; the inclusive span is capped at
/// [`MAX_MONTH_SPAN`]. Both returned dates are first-of-month.
pub fn resolve_month_range(
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    now: DateTime<Utc>,
) -> ApiResult<(NaiveDate, NaiveDate)> {
    let current = first_of_month(now.date_naive());
    let (start, end) = match (from, to) {
        (None, None) => (shift_month(current, -11), current),
        (Some(f), None) => (first_of_month(f), current),
        (None, Some(t)) => {
            let t = first_of_month(t);
            (t, t)
        }
        (Some(f), Some(t)) => (first_of_month(f), first_of_month(t)),
    };
    if end < start {
        return Err(ApiError::Validation(format!(
            "to ({end}) must not precede from ({start})"
        )));
    }
    let span = months_between(start, end) + 1;
    if span > MAX_MONTH_SPAN {
        return Err(ApiError::Validation(format!(
            "window spans {span} months; maximum is {MAX_MONTH_SPAN}"
        )));
    }
    if checked_shift_month(end, 1).is_none() {
        return Err(ApiError::Validation(format!(
            "to month {end} has no representable successor"
        )));
    }
    Ok((start, end))
}

/// Restricted clients the caller may not see. Owner/Admin bypass the
/// restriction exactly like `clients::require_client_visible`; everyone else
/// (including a machine principal, whose synthetic id matches no user list)
/// receives the restricted client ids to exclude from view queries.
pub async fn restricted_client_ids(
    state: &AppState,
    org_id: Uuid,
    principal: &Principal,
) -> ApiResult<Vec<Uuid>> {
    if principal.is_owner_or_admin() {
        return Ok(Vec::new());
    }
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, org_id, principal.user.id)
        .await
        .map_err(ApiError::from)?;
    let clients = core_db::clients::list_clients(&mut *tx, org_id).await?;
    tx.rollback().await.map_err(ApiError::from)?;
    Ok(clients
        .into_iter()
        .filter(|c| !c.restricted_to.is_empty() && !c.restricted_to.contains(&principal.user.id))
        .map(|c| c.id)
        .collect())
}

/// Rejects a requested client id that names a restricted client outside the
/// caller's visibility, as a bare NotFound (same rule as the clients route).
pub fn require_visible_client_filter(excluded: &[Uuid], client_id: Option<Uuid>) -> ApiResult<()> {
    if let Some(id) = client_id {
        if excluded.contains(&id) {
            return Err(ApiError::NotFound);
        }
    }
    Ok(())
}

/// Ratio in percent rounded to two decimals; `None` when the denominator is 0.
#[must_use]
pub fn pct(numerator: i64, denominator: i64) -> Option<f64> {
    if denominator <= 0 {
        return None;
    }
    let value = (numerator as f64) * 100.0 / (denominator as f64);
    Some((value * 100.0).round() / 100.0)
}

/// Month bucket label for a datetime/date pair used by report responses.
#[must_use]
pub fn month_bucket(date: NaiveDate) -> NaiveDate {
    first_of_month(date)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_month_range_rejects_an_end_month_without_a_successor() {
        let err = resolve_month_range(Some(NaiveDate::MAX), Some(NaiveDate::MAX), Utc::now())
            .expect_err("max representable month must not loop");
        assert!(err.to_string().contains("representable successor"), "{err}");
    }
}
