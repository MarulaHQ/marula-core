//! Shared weight resolution for the API: the organisation weight unit and the
//! exact parsing of the write shapes (including the deprecated whole-gram
//! input alias retained only where an existing caller sends it).

use crate::error::{ApiError, ApiResult};
use core_domain::mass::{MassInput, WeightUnit, NANOGRAMS_PER_GRAM};
use uuid::Uuid;

/// Resolves the organisation's display/entry weight unit once for a request.
/// A missing or unreadable stored override falls back to the registry default
/// (`g`), because the canonical value stored on every row is nanograms.
pub async fn org_weight_unit(conn: &mut sqlx::PgConnection, org_id: Uuid) -> ApiResult<WeightUnit> {
    core_db::settings::org_weight_unit(&mut *conn, org_id)
        .await
        .map_err(ApiError::from)
}

fn legacy_grams_to_ng(grams: i64, field: &str) -> ApiResult<i64> {
    if grams <= 0 {
        return Err(ApiError::Validation(format!(
            "{field}: weight_g must be a positive number of whole grams"
        )));
    }
    let ng = i128::from(grams) * NANOGRAMS_PER_GRAM;
    i64::try_from(ng).map_err(|_| ApiError::Validation(format!("{field}: weight is out of range")))
}

fn legacy_grams_to_ng_wide(grams: i64, field: &str) -> ApiResult<i128> {
    if grams <= 0 {
        return Err(ApiError::Validation(format!(
            "{field}: weight_g must be a positive number of whole grams"
        )));
    }
    Ok(i128::from(grams) * NANOGRAMS_PER_GRAM)
}

/// E-waste's write resolver keeps the legacy whole-gram range: its canonical
/// column is `numeric(38,0)`, so a migrated weight above the i64 nanogram
/// ceiling is still writable and disposible. Stock keeps the narrower i64 path.
pub fn resolve_mass_input_wide(
    weight: Option<&MassInput>,
    legacy_weight_g: Option<i64>,
    field: &str,
) -> ApiResult<Option<i128>> {
    if weight.is_some() && legacy_weight_g.is_some() {
        return Err(ApiError::Validation(format!(
            "{field}: send either weight or the deprecated weight_g, not both"
        )));
    }
    if let Some(input) = weight {
        return input
            .parse_wide()
            .map(Some)
            .map_err(|error| ApiError::Validation(format!("{field}: {error}")));
    }
    match legacy_weight_g {
        Some(grams) => legacy_grams_to_ng_wide(grams, field).map(Some),
        None => Ok(None),
    }
}

/// Parses an optional write-shape weight plus the deprecated whole-gram alias.
/// `None` means neither was sent. Sending both shapes in one request is refused.
pub fn resolve_mass_input(
    weight: Option<&MassInput>,
    legacy_weight_g: Option<i64>,
    field: &str,
) -> ApiResult<Option<i64>> {
    if weight.is_some() && legacy_weight_g.is_some() {
        return Err(ApiError::Validation(format!(
            "{field}: send either weight or the deprecated weight_g, not both"
        )));
    }
    if let Some(input) = weight {
        return input
            .parse()
            .map(Some)
            .map_err(|error| ApiError::Validation(format!("{field}: {error}")));
    }
    match legacy_weight_g {
        Some(grams) => legacy_grams_to_ng(grams, field).map(Some),
        None => Ok(None),
    }
}

/// Tri-state PATCH resolution for a weight: `None` leaves the stored value
/// alone, `Some(None)` clears it, `Some(Some(ng))` sets it. Both the new shape
/// and the deprecated whole-gram alias cannot appear in one request.
pub fn resolve_mass_patch(
    weight: &Option<Option<MassInput>>,
    legacy_weight_g: &Option<Option<i64>>,
    field: &str,
) -> ApiResult<Option<Option<i64>>> {
    if weight.is_some() && legacy_weight_g.is_some() {
        return Err(ApiError::Validation(format!(
            "{field}: send either weight or the deprecated weight_g, not both"
        )));
    }
    if let Some(change) = weight {
        return match change {
            None => Ok(Some(None)),
            Some(input) => input
                .parse()
                .map(|ng| Some(Some(ng)))
                .map_err(|error| ApiError::Validation(format!("{field}: {error}"))),
        };
    }
    match legacy_weight_g {
        Some(None) => Ok(Some(None)),
        Some(Some(grams)) => legacy_grams_to_ng(*grams, field).map(|ng| Some(Some(ng))),
        None => Ok(None),
    }
}
