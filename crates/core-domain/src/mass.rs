//! Unit-aware mass: exact integer nanograms, canonical unit vocabulary and the
//! wire shapes shared by stock, purchasing and e-waste.
//!
//! The canonical value is integer nanograms (`weight_ng`, a `bigint` in the
//! database). No float ever takes part in a conversion or an allocation: every
//! factor is an integer and every product is computed in `i128`.
//!
//! Display values are decimal strings in an effective unit and are for reading
//! only. The canonical decimal string (`weight_ng`) is the lossless value, so
//! a reader never has to recover precision from a rounded display.

use crate::error::DomainError;
use serde::{Deserialize, Serialize};

/// Nanograms in one gram.
pub const NANOGRAMS_PER_GRAM: i128 = 1_000_000_000;
/// Nanograms in one kilogram.
pub const NANOGRAMS_PER_KILOGRAM: i128 = 1_000_000_000_000;
/// Nanograms in one international avoirdupois pound (exact by definition:
/// 0.45359237 kg).
pub const NANOGRAMS_PER_POUND: i128 = 453_592_370_000;

/// The supported mass units. No ounces, stones or tonnes.
pub const MASS_UNITS: [&str; 3] = ["g", "kg", "lb"];

/// The org unit used when nothing overrides it.
pub const DEFAULT_MASS_UNIT: WeightUnit = WeightUnit::Gram;

/// A mass unit. Serializes as its lowercase symbol (`g`, `kg`, `lb`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum WeightUnit {
    #[serde(rename = "g")]
    Gram,
    #[serde(rename = "kg")]
    Kilogram,
    #[serde(rename = "lb")]
    Pound,
}

impl Default for WeightUnit {
    fn default() -> Self {
        DEFAULT_MASS_UNIT
    }
}

impl WeightUnit {
    pub const ALL: [WeightUnit; 3] = [WeightUnit::Gram, WeightUnit::Kilogram, WeightUnit::Pound];

    pub const fn as_str(self) -> &'static str {
        match self {
            WeightUnit::Gram => "g",
            WeightUnit::Kilogram => "kg",
            WeightUnit::Pound => "lb",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, DomainError> {
        match raw.trim() {
            "g" => Ok(WeightUnit::Gram),
            "kg" => Ok(WeightUnit::Kilogram),
            "lb" => Ok(WeightUnit::Pound),
            other => Err(DomainError::Validation(format!(
                "mass unit must be one of g, kg, lb (got {other:?})"
            ))),
        }
    }

    /// Exact nanograms per unit.
    pub const fn nanograms_per_unit(self) -> i128 {
        match self {
            WeightUnit::Gram => NANOGRAMS_PER_GRAM,
            WeightUnit::Kilogram => NANOGRAMS_PER_KILOGRAM,
            WeightUnit::Pound => NANOGRAMS_PER_POUND,
        }
    }

    /// Decimal places the display formatter may use for this unit. Every unit
    /// keeps one nanogram visible; a pound's three extra digits come from its
    /// 453,592,370,000-nanogram factor.
    const fn display_scale(self) -> u32 {
        match self {
            WeightUnit::Gram => 9,
            WeightUnit::Kilogram => 12,
            WeightUnit::Pound => 12,
        }
    }
}

impl std::fmt::Display for WeightUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for WeightUnit {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        WeightUnit::parse(s)
    }
}

/// The unit an order uses: its own override when set, otherwise the org unit.
pub const fn effective_weight_unit(
    org_unit: WeightUnit,
    order_override: Option<WeightUnit>,
) -> WeightUnit {
    match order_override {
        Some(unit) => unit,
        None => org_unit,
    }
}

/// The read shape of a mass on the wire: the display value in its unit and the
/// canonical nanogram value as a decimal string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MassView {
    /// Display value in `unit`; rounded for display only, never the stored
    /// source of truth.
    pub value: String,
    pub unit: WeightUnit,
    /// Canonical integer nanograms as a decimal string.
    pub weight_ng: String,
}

impl MassView {
    pub fn from_nanograms(weight_ng: i128, unit: WeightUnit) -> Self {
        Self {
            value: format_mass_display(weight_ng, unit),
            unit,
            weight_ng: weight_ng.to_string(),
        }
    }

    pub fn from_i64(weight_ng: i64, unit: WeightUnit) -> Self {
        Self::from_nanograms(i128::from(weight_ng), unit)
    }

    pub fn optional(weight_ng: Option<i64>, unit: WeightUnit) -> Option<Self> {
        weight_ng.map(|ng| Self::from_i64(ng, unit))
    }
}

/// The write shape of a mass: exactly one of `{value, unit}` or `{weight_ng}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct MassInput {
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub unit: Option<WeightUnit>,
    /// Canonical integer nanograms as a decimal string.
    #[serde(default)]
    pub weight_ng: Option<String>,
}

impl MassInput {
    /// Parses the single accepted form into canonical nanograms.
    pub fn parse(&self) -> Result<i64, DomainError> {
        match (&self.value, self.unit, &self.weight_ng) {
            (Some(value), Some(unit), None) => parse_mass_decimal(value, unit),
            (None, None, Some(weight_ng)) => parse_weight_ng(weight_ng),
            (Some(_), None, None) => Err(DomainError::Validation(
                "weight value needs a unit (g, kg or lb)".into(),
            )),
            (None, Some(_), None) => {
                Err(DomainError::Validation("weight unit needs a value".into()))
            }
            (None, None, None) => Err(DomainError::Validation(
                "weight needs either value and unit, or weight_ng".into(),
            )),
            _ => Err(DomainError::Validation(
                "weight accepts either value and unit, or weight_ng, not both".into(),
            )),
        }
    }

    /// Parses the same accepted forms for e-waste's wider canonical range.
    pub fn parse_wide(&self) -> Result<i128, DomainError> {
        match (&self.value, self.unit, &self.weight_ng) {
            (Some(value), Some(unit), None) => parse_mass_decimal_wide(value, unit),
            (None, None, Some(weight_ng)) => parse_weight_ng_wide(weight_ng),
            (Some(_), None, None) => Err(DomainError::Validation(
                "weight value needs a unit (g, kg or lb)".into(),
            )),
            (None, Some(_), None) => {
                Err(DomainError::Validation("weight unit needs a value".into()))
            }
            (None, None, None) => Err(DomainError::Validation(
                "weight needs either value and unit, or weight_ng".into(),
            )),
            _ => Err(DomainError::Validation(
                "weight accepts either value and unit, or weight_ng, not both".into(),
            )),
        }
    }
}

/// Parses a positive decimal value in `unit` into canonical nanograms.
///
/// Rejects empty input, signs, exponents, zero, negatives, malformed decimals,
/// values whose product is not a whole number of nanograms, and values outside
/// the signed 64-bit nanogram range.
pub fn parse_mass_decimal(value: &str, unit: WeightUnit) -> Result<i64, DomainError> {
    positive_i64(parse_mass_decimal_scaled(value, unit)?)
}

/// Parses a positive decimal value in `unit` into canonical nanograms up to
/// the `numeric(38,0)` e-waste storage ceiling. Used only by e-waste custody,
/// whose legacy whole-gram range can exceed the signed 64-bit nanogram range.
pub fn parse_mass_decimal_wide(value: &str, unit: WeightUnit) -> Result<i128, DomainError> {
    positive_ewaste(parse_mass_decimal_scaled(value, unit)?)
}

fn parse_mass_decimal_scaled(value: &str, unit: WeightUnit) -> Result<i128, DomainError> {
    let text = value.trim();
    if text.is_empty() {
        return Err(DomainError::Validation("weight value is required".into()));
    }
    if text.starts_with('+') || text.starts_with('-') {
        return Err(DomainError::Validation(
            "weight must be a positive decimal without a sign".into(),
        ));
    }
    if text.contains('e') || text.contains('E') {
        return Err(DomainError::Validation(
            "weight must be a plain decimal, not an exponent".into(),
        ));
    }
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) => {
            if whole.is_empty()
                || fraction.is_empty()
                || fraction.contains('.')
                || !fraction.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(DomainError::Validation(format!(
                    "weight {text:?} is not a valid decimal"
                )));
            }
            (whole, fraction.trim_end_matches('0'))
        }
        None => (text, ""),
    };
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DomainError::Validation(format!(
            "weight {text:?} is not a valid decimal"
        )));
    }
    let fractional_digits: u32 = u32::try_from(fraction.len())
        .map_err(|_| DomainError::Validation("weight is out of range".into()))?;
    if fractional_digits > 36 {
        return Err(DomainError::Validation("weight is out of range".into()));
    }
    let mut scaled: i128 = 0;
    for b in whole.bytes().chain(fraction.bytes()) {
        let digit = i128::from(b - b'0');
        scaled = scaled
            .checked_mul(10)
            .and_then(|v| v.checked_add(digit))
            .ok_or_else(|| DomainError::Validation("weight is out of range".into()))?;
    }
    if scaled == 0 {
        return Err(DomainError::Validation(
            "weight must be greater than zero".into(),
        ));
    }
    let denominator = 10i128
        .checked_pow(fractional_digits)
        .ok_or_else(|| DomainError::Validation("weight is out of range".into()))?;
    let numerator = scaled
        .checked_mul(unit.nanograms_per_unit())
        .ok_or_else(|| DomainError::Validation("weight is out of range".into()))?;
    if numerator % denominator != 0 {
        return Err(DomainError::Validation(
            "weight is more precise than one nanogram".into(),
        ));
    }
    Ok(numerator / denominator)
}

/// The legacy whole-gram ceiling in nanograms. E-waste's canonical column is
/// `numeric(38,0)`, but its not-null legacy `weight_g` mirror is a bigint, so
/// keeping new writes inside this range keeps both representations exact.
pub const MAX_EWASTE_WEIGHT_NG: i128 = i64::MAX as i128 * NANOGRAMS_PER_GRAM;

fn positive_ewaste(nanograms: i128) -> Result<i128, DomainError> {
    if nanograms <= 0 {
        return Err(DomainError::Validation(
            "weight must be greater than zero".into(),
        ));
    }
    if nanograms > MAX_EWASTE_WEIGHT_NG {
        return Err(DomainError::Validation("weight is out of range".into()));
    }
    Ok(nanograms)
}

/// Parses a canonical positive nanogram count given as a decimal integer string.
pub fn parse_weight_ng(text: &str) -> Result<i64, DomainError> {
    positive_i64(parse_weight_ng_scaled(text)?)
}

/// Parses a canonical positive nanogram count up to the e-waste ceiling.
pub fn parse_weight_ng_wide(text: &str) -> Result<i128, DomainError> {
    positive_ewaste(parse_weight_ng_scaled(text)?)
}

fn parse_weight_ng_scaled(text: &str) -> Result<i128, DomainError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(DomainError::Validation("weight_ng is required".into()));
    }
    if trimmed.starts_with('+') || trimmed.starts_with('-') || trimmed.contains('.') {
        return Err(DomainError::Validation(
            "weight_ng must be a positive whole number of nanograms".into(),
        ));
    }
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DomainError::Validation(
            "weight_ng must be a positive whole number of nanograms".into(),
        ));
    }
    let parsed = trimmed
        .parse::<i128>()
        .map_err(|_| DomainError::Validation("weight is out of range".into()))?;
    if parsed == 0 {
        return Err(DomainError::Validation(
            "weight must be greater than zero".into(),
        ));
    }
    Ok(parsed)
}

fn positive_i64(nanograms: i128) -> Result<i64, DomainError> {
    if nanograms <= 0 {
        return Err(DomainError::Validation(
            "weight must be greater than zero".into(),
        ));
    }
    i64::try_from(nanograms).map_err(|_| DomainError::Validation("weight is out of range".into()))
}

/// Formats canonical nanograms in `unit` for display.
///
/// Rounds half up at the unit's display scale, trims trailing zeros, and
/// returns a plain decimal string (`1.5`, `453.59237`, `0`). The result is a
/// display value; the canonical decimal string is the stored fact.
pub fn format_mass_display(weight_ng: i128, unit: WeightUnit) -> String {
    if weight_ng == 0 {
        return "0".into();
    }
    let negative = weight_ng < 0;
    let magnitude = weight_ng.unsigned_abs();
    let factor = unit.nanograms_per_unit() as u128;
    let scale_digits = unit.display_scale();
    let scale = 10u128.pow(scale_digits);
    let whole = magnitude / factor;
    let remainder = magnitude % factor;
    let numerator = remainder.saturating_mul(scale);
    let mut fraction = (numerator + factor / 2) / factor;
    let mut whole = whole;
    if fraction >= scale {
        fraction -= scale;
        whole += 1;
    }
    let frac_text = if fraction == 0 {
        String::new()
    } else {
        let padded = format!("{fraction:0width$}", width = scale_digits as usize);
        padded.trim_end_matches('0').to_string()
    };
    let sign = if negative { "-" } else { "" };
    if frac_text.is_empty() {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{frac_text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_factors_are_the_contract() {
        assert_eq!(NANOGRAMS_PER_GRAM, 1_000_000_000);
        assert_eq!(NANOGRAMS_PER_KILOGRAM, 1_000_000_000_000);
        assert_eq!(NANOGRAMS_PER_POUND, 453_592_370_000);
        assert_eq!(WeightUnit::Gram.nanograms_per_unit(), NANOGRAMS_PER_GRAM);
        assert_eq!(
            WeightUnit::Kilogram.nanograms_per_unit(),
            NANOGRAMS_PER_KILOGRAM
        );
        assert_eq!(WeightUnit::Pound.nanograms_per_unit(), NANOGRAMS_PER_POUND);
        assert_eq!(MASS_UNITS, ["g", "kg", "lb"]);
        for unit in WeightUnit::ALL {
            assert_eq!(WeightUnit::parse(unit.as_str()).unwrap(), unit);
            assert_eq!(unit.as_str().parse::<WeightUnit>().unwrap(), unit);
        }
    }

    #[test]
    fn one_pound_round_trips_through_kg_and_g() {
        let pound = parse_mass_decimal("1", WeightUnit::Pound).unwrap();
        assert_eq!(pound, 453_592_370_000);
        assert_eq!(
            format_mass_display(i128::from(pound), WeightUnit::Pound),
            "1"
        );
        assert_eq!(
            format_mass_display(i128::from(pound), WeightUnit::Kilogram),
            "0.45359237"
        );
        assert_eq!(
            format_mass_display(i128::from(pound), WeightUnit::Gram),
            "453.59237"
        );
        assert_eq!(
            parse_mass_decimal("0.45359237", WeightUnit::Kilogram).unwrap(),
            pound
        );
        assert_eq!(
            parse_mass_decimal("453.59237", WeightUnit::Gram).unwrap(),
            pound
        );
    }

    #[test]
    fn fractional_pounds_and_kilograms_are_exact() {
        assert_eq!(
            parse_mass_decimal("0.5", WeightUnit::Pound).unwrap(),
            226_796_185_000
        );
        assert_eq!(
            format_mass_display(226_796_185_000, WeightUnit::Pound),
            "0.5"
        );
        assert_eq!(
            parse_mass_decimal("1.5", WeightUnit::Kilogram).unwrap(),
            1_500_000_000_000
        );
        assert_eq!(
            format_mass_display(1_500_000_000_000, WeightUnit::Kilogram),
            "1.5"
        );
        assert_eq!(
            parse_mass_decimal("0.001", WeightUnit::Kilogram).unwrap(),
            1_000_000_000
        );
        assert_eq!(
            parse_mass_decimal("1", WeightUnit::Gram).unwrap(),
            1_000_000_000
        );
    }

    #[test]
    fn parsing_refuses_bad_input_and_sub_nanogram_values() {
        for bad in [
            "", " ", "-1", "+1", "0", "0.0", "1e3", "1E3", "1.2.3", "abc", ".5", "1.", "1 g",
            "00.000",
        ] {
            assert!(
                parse_mass_decimal(bad, WeightUnit::Gram).is_err(),
                "{bad:?} must be refused"
            );
        }
        // 10^-10 g = 0.1 ng, not a whole nanogram.
        match parse_mass_decimal("0.0000000001", WeightUnit::Gram) {
            Err(DomainError::Validation(message)) => {
                assert!(message.contains("nanogram"), "{message}")
            }
            other => panic!("expected sub-nanogram refusal, got {other:?}"),
        }
        assert!(parse_mass_decimal("0.000000001", WeightUnit::Gram).is_ok());
        assert!(parse_mass_decimal("9223372036", WeightUnit::Gram).is_ok());
        assert!(parse_mass_decimal("9223372037", WeightUnit::Gram).is_err());
        // Trailing fractional zeros normalize before the checked product, so
        // equivalent decimals take the same path as the short form.
        assert_eq!(
            parse_mass_decimal("1.000000000000000000000000000", WeightUnit::Kilogram).unwrap(),
            parse_mass_decimal("1", WeightUnit::Kilogram).unwrap()
        );
        assert_eq!(
            parse_mass_decimal("0002.500000000000000000000000", WeightUnit::Gram).unwrap(),
            parse_mass_decimal("2.5", WeightUnit::Gram).unwrap()
        );
        assert_eq!(
            parse_mass_decimal("453.592370000000000000000000", WeightUnit::Gram).unwrap(),
            parse_mass_decimal("0.45359237", WeightUnit::Kilogram).unwrap()
        );
        assert!(parse_weight_ng("0").is_err());
        assert!(parse_weight_ng("-1").is_err());
        assert!(parse_weight_ng("1.5").is_err());
        assert!(parse_weight_ng("9223372036854775808").is_err());
        assert_eq!(parse_weight_ng("1500000000000").unwrap(), 1_500_000_000_000);
    }

    #[test]
    fn wide_e_waste_range_preserves_the_legacy_gram_ceiling() {
        // 10,000,000,000 g is above the i64 nanogram ceiling but valid in the
        // legacy whole-gram range and in e-waste's numeric canonical column.
        assert!(parse_mass_decimal("10000000000", WeightUnit::Gram).is_err());
        assert_eq!(
            parse_mass_decimal_wide("10000000000", WeightUnit::Gram).unwrap(),
            10_000_000_000_000_000_000
        );
        assert_eq!(
            parse_weight_ng_wide("10000000000000000000").unwrap(),
            10_000_000_000_000_000_000
        );
        assert!(parse_weight_ng("10000000000000000000").is_err());
        assert_eq!(
            parse_mass_decimal_wide("9223372036854775807", WeightUnit::Gram).unwrap(),
            MAX_EWASTE_WEIGHT_NG
        );
        assert!(parse_mass_decimal_wide("9223372036854775808", WeightUnit::Gram).is_err());
        assert!(parse_mass_decimal_wide("0", WeightUnit::Gram).is_err());
        assert!(parse_weight_ng_wide("0").is_err());
    }

    #[test]
    fn write_shape_accepts_exactly_one_form() {
        let by_value = MassInput {
            value: Some("1.5".into()),
            unit: Some(WeightUnit::Kilogram),
            weight_ng: None,
        };
        assert_eq!(by_value.parse().unwrap(), 1_500_000_000_000);
        let by_ng = MassInput {
            value: None,
            unit: None,
            weight_ng: Some("1500000000000".into()),
        };
        assert_eq!(by_ng.parse().unwrap(), 1_500_000_000_000);
        let both = MassInput {
            value: Some("1.5".into()),
            unit: Some(WeightUnit::Kilogram),
            weight_ng: Some("1500000000000".into()),
        };
        assert!(both.parse().is_err());
        let no_unit = MassInput {
            value: Some("1.5".into()),
            unit: None,
            weight_ng: None,
        };
        assert!(no_unit.parse().is_err());
        let empty = MassInput {
            value: None,
            unit: None,
            weight_ng: None,
        };
        assert!(empty.parse().is_err());
        let huge = MassInput {
            value: Some("10000000000".into()),
            unit: Some(WeightUnit::Gram),
            weight_ng: None,
        };
        assert!(huge.parse().is_err());
        assert_eq!(huge.parse_wide().unwrap(), 10_000_000_000_000_000_000);
    }

    #[test]
    fn display_is_deterministic_and_keeps_the_canonical_value_separate() {
        assert_eq!(format_mass_display(0, WeightUnit::Gram), "0");
        assert_eq!(format_mass_display(1, WeightUnit::Gram), "0.000000001");
        assert_eq!(format_mass_display(1, WeightUnit::Pound), "0.000000000002");
        assert_eq!(format_mass_display(2_000_000_000, WeightUnit::Gram), "2");
        assert_eq!(
            format_mass_display(2_000_000_000, WeightUnit::Kilogram),
            "0.002"
        );
        assert_eq!(
            format_mass_display(1_000_000_000, WeightUnit::Gram),
            format_mass_display(1_000_000_000, WeightUnit::Gram)
        );
        let view = MassView::from_i64(1_500_000_000, WeightUnit::Gram);
        assert_eq!(
            view,
            MassView {
                value: "1.5".into(),
                unit: WeightUnit::Gram,
                weight_ng: "1500000000".into(),
            }
        );
        assert_eq!(MassView::optional(None, WeightUnit::Gram), None);
        // Serializes the unit as its symbol, not its Rust variant name.
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["unit"], serde_json::json!("g"));
        assert_eq!(json["weight_ng"], serde_json::json!("1500000000"));
    }
}
