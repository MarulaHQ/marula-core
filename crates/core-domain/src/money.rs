//! Money: integer minor units + ISO 4217 currency code. Floats are forbidden
//! anywhere near amounts (§5).

use crate::error::DomainError;
use crate::iso4217::{self, CurrencyKind};
use std::fmt;
use std::str::FromStr;

/// ISO 4217 code, always uppercase, three letters, and present in the pinned
/// [`crate::iso4217`] table.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct CurrencyCode(String);

impl CurrencyCode {
    /// Normalizes ASCII lowercase to uppercase and requires a known ISO 4217
    /// table code (standard, fund, or special).
    pub fn new(code: &str) -> Result<Self, DomainError> {
        let c = code.to_ascii_uppercase();
        if iso4217::lookup(&c).is_some() {
            Ok(Self(c))
        } else {
            Err(DomainError::InvalidCurrency(code.to_string()))
        }
    }

    /// Like [`Self::new`], but rejects fund, precious-metal, and special/
    /// no-currency codes. Use this wherever a code prices a document or line.
    pub fn new_document(code: &str) -> Result<Self, DomainError> {
        let parsed = Self::new(code)?;
        parsed.ensure_document_allowed()?;
        Ok(parsed)
    }

    /// Parses a code already stored on a historical document: any three ASCII
    /// letters (normalized to uppercase), including legacy codes outside the
    /// pinned ISO table or fund codes that predate the document restriction.
    /// Authoring paths use [`Self::new_document`]; this exists only so stored
    /// rows remain readable and editable without rewriting their currency.
    pub fn parse_historical(code: &str) -> Result<Self, DomainError> {
        let c = code.to_ascii_uppercase();
        if c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()) {
            Ok(Self(c))
        } else {
            Err(DomainError::InvalidCurrency(code.to_string()))
        }
    }

    /// Rejects a fund or special code carried by an already-validated
    /// `CurrencyCode`. Standard fiat codes pass.
    pub fn ensure_document_allowed(&self) -> Result<(), DomainError> {
        match iso4217::lookup(&self.0) {
            Some(entry) if entry.kind == CurrencyKind::Standard => Ok(()),
            Some(_) => Err(DomainError::CurrencyNotAllowedForDocument(self.0.clone())),
            None => Err(DomainError::InvalidCurrency(self.0.clone())),
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Number of minor units per major unit for the currency (2 for USD/EUR,
    /// 0 for JPY, 3 for KWD/BHD, 4 for CLF/UYW). Reads the pinned ISO table.
    /// A historical code outside the table keeps the pre-table two-decimal
    /// display so stored documents render unchanged; new documents cannot
    /// carry one because [`Self::new_document`] rejects it.
    pub fn exponent(&self) -> u32 {
        iso4217::lookup(&self.0)
            .map(|entry| u32::from(entry.minor_units))
            .unwrap_or(2)
    }
}

impl TryFrom<String> for CurrencyCode {
    type Error = DomainError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(&value)
    }
}

impl TryFrom<&str> for CurrencyCode {
    type Error = DomainError;
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl fmt::Display for CurrencyCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for CurrencyCode {
    type Err = DomainError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// An amount of money in minor units (e.g. cents). `i128` internally to make
/// accumulation overflow implausible; serializes as `{ minor, currency }`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Money {
    pub minor: i64,
    pub currency: CurrencyCode,
}

impl Money {
    pub const fn zero(currency: CurrencyCode) -> Self {
        Self { minor: 0, currency }
    }

    pub fn new(minor: i64, currency: CurrencyCode) -> Self {
        Self { minor, currency }
    }

    /// Parses a decimal major-unit string ("149.99", "-12.50") into minor units.
    pub fn parse_major(s: &str, currency: &CurrencyCode) -> Result<Self, DomainError> {
        let exp = currency.exponent();
        let (neg, body) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        let (whole, frac) = match body.split_once('.') {
            Some((w, f)) => (w, f.to_string()),
            None => (body, String::new()),
        };
        if frac.len() > exp as usize {
            return Err(DomainError::Validation(format!(
                "too many decimal places for {currency} (max {exp})"
            )));
        }
        let whole: i64 = whole
            .parse()
            .map_err(|_| DomainError::Validation(format!("invalid amount: {s}")))?;
        let mut frac_val: i64 = if frac.is_empty() {
            0
        } else {
            frac.parse()
                .map_err(|_| DomainError::Validation(format!("invalid amount: {s}")))?
        };
        for _ in frac.len() as u32..exp {
            frac_val *= 10;
        }
        let minor = whole
            .checked_mul(10_i64.pow(exp))
            .and_then(|w| w.checked_add(frac_val))
            .ok_or_else(|| DomainError::MoneyOverflow(s.to_string(), currency.to_string()))?;
        Ok(Self {
            minor: if neg { -minor } else { minor },
            currency: currency.clone(),
        })
    }

    pub fn checked_add(&self, other: &Self) -> Result<Self, DomainError> {
        if self.currency != other.currency {
            return Err(DomainError::CurrencyMismatch(
                self.currency.to_string(),
                other.currency.to_string(),
            ));
        }
        self.minor
            .checked_add(other.minor)
            .map(|m| Self {
                minor: m,
                currency: self.currency.clone(),
            })
            .ok_or_else(|| {
                DomainError::MoneyOverflow(self.minor.to_string(), other.minor.to_string())
            })
    }

    pub fn checked_sub(&self, other: &Self) -> Result<Self, DomainError> {
        if self.currency != other.currency {
            return Err(DomainError::CurrencyMismatch(
                self.currency.to_string(),
                other.currency.to_string(),
            ));
        }
        self.minor
            .checked_sub(other.minor)
            .map(|m| Self {
                minor: m,
                currency: self.currency.clone(),
            })
            .ok_or_else(|| {
                DomainError::MoneyOverflow(self.minor.to_string(), other.minor.to_string())
            })
    }

    /// Percentage applied with banker's rounding (round-half-even) to keep
    /// invoice totals stable under summation.
    pub fn percent(&self, pct: i64) -> Result<Self, DomainError> {
        let raw = (self.minor as i128) * (pct as i128);
        let mut q = raw.div_euclid(100);
        let r = raw.rem_euclid(100);
        if r > 50 || (r == 50 && q % 2 != 0) {
            q += 1;
        }
        let minor = i64::try_from(q)
            .map_err(|_| DomainError::MoneyOverflow(raw.to_string(), "percent".into()))?;
        Ok(Self {
            minor,
            currency: self.currency.clone(),
        })
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let exp = self.currency.exponent();
        let sign = if self.minor < 0 { "-" } else { "" };
        let abs = self.minor.unsigned_abs();
        if exp == 0 {
            write!(f, "{sign}{abs}")?;
        } else {
            let scale = 10_u64.pow(exp);
            write!(
                f,
                "{sign}{}.{:0width$}",
                abs / scale,
                abs % scale,
                width = exp as usize
            )?;
        }
        write!(f, " {}", self.currency)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn usd() -> CurrencyCode {
        CurrencyCode::new("USD").unwrap()
    }

    #[test]
    fn parses_major_units() {
        let m = Money::parse_major("149.99", &usd()).unwrap();
        assert_eq!(m.minor, 14999);
        assert_eq!(m.to_string(), "149.99 USD");
    }

    #[test]
    fn rejects_excess_precision() {
        assert!(Money::parse_major("1.999", &usd()).is_err());
        // JPY has exponent 0
        let jpy = CurrencyCode::new("JPY").unwrap();
        assert!(Money::parse_major("1000", &jpy).unwrap().minor == 1000);
        assert!(Money::parse_major("1000.5", &jpy).is_err());
    }

    #[test]
    fn currency_codes_follow_the_iso_table() {
        for (code, exp) in [
            ("USD", 2),
            ("EUR", 2),
            ("JPY", 0),
            ("KRW", 0),
            ("BIF", 0),
            ("UGX", 0),
            ("VUV", 0),
            ("KWD", 3),
            ("BHD", 3),
            ("JOD", 3),
            ("CLF", 4),
            ("UYW", 4),
        ] {
            let c = CurrencyCode::new(code).unwrap();
            assert_eq!(c.exponent(), exp, "{code}");
        }
        assert_eq!(CurrencyCode::new("usd").unwrap().as_str(), "USD");
        assert!(matches!(
            CurrencyCode::new("ZZZ"),
            Err(DomainError::InvalidCurrency(_))
        ));
        assert!(matches!(
            CurrencyCode::new("US"),
            Err(DomainError::InvalidCurrency(_))
        ));
        assert!(matches!(
            CurrencyCode::new("US1"),
            Err(DomainError::InvalidCurrency(_))
        ));
    }

    #[test]
    fn document_currency_rejects_fund_and_special_codes() {
        assert!(CurrencyCode::new_document("USD").is_ok());
        assert!(CurrencyCode::new_document("eur").is_ok());
        for code in ["CLF", "UYW", "CHE", "XAU", "XDR", "XTS", "XXX"] {
            assert!(
                matches!(
                    CurrencyCode::new_document(code),
                    Err(DomainError::CurrencyNotAllowedForDocument(_))
                ),
                "{code} must be rejected for documents"
            );
            let parsed = CurrencyCode::new(code).unwrap();
            assert!(matches!(
                parsed.ensure_document_allowed(),
                Err(DomainError::CurrencyNotAllowedForDocument(_))
            ));
        }
    }

    #[test]
    fn display_handles_all_exponents() {
        let jpy = CurrencyCode::new("JPY").unwrap();
        assert_eq!(Money::new(1000, jpy.clone()).to_string(), "1000 JPY");
        assert_eq!(Money::new(-1000, jpy).to_string(), "-1000 JPY");
        let kwd = CurrencyCode::new("KWD").unwrap();
        assert_eq!(Money::new(1234, kwd).to_string(), "1.234 KWD");
        let clf = CurrencyCode::new("CLF").unwrap();
        assert_eq!(Money::new(12345, clf).to_string(), "1.2345 CLF");
        let usd = usd();
        assert_eq!(Money::new(1234, usd.clone()).to_string(), "12.34 USD");
        assert_eq!(
            Money::parse_major("1000", &CurrencyCode::new("JPY").unwrap())
                .unwrap()
                .minor,
            1000
        );
        assert_eq!(
            Money::parse_major("1.2345", &CurrencyCode::new("CLF").unwrap())
                .unwrap()
                .minor,
            12345
        );
    }

    #[test]
    fn serde_rejects_unknown_currency() {
        assert!(serde_json::from_str::<CurrencyCode>("\"USD\"").is_ok());
        assert!(serde_json::from_str::<CurrencyCode>("\"ZZZ\"").is_err());
        assert!(serde_json::from_str::<CurrencyCode>("\"usd\"")
            .map(|c| c.as_str().to_string())
            .is_ok());
        let money = Money::new(100, usd());
        assert!(serde_json::from_str::<Money>(&serde_json::to_string(&money).unwrap()).is_ok());
        let bad = r#"{"minor":100,"currency":"ZZZ"}"#;
        assert!(serde_json::from_str::<Money>(bad).is_err());
    }

    #[test]
    fn percent_rounds_half_even() {
        let m = Money::new(125, usd()); // 1.25
        assert_eq!(m.percent(10).unwrap().minor, 12); // 12.5 → 12 (even)
        let m2 = Money::new(175, usd()); // 1.75 → 17.5 → 18 (even)
        assert_eq!(m2.percent(10).unwrap().minor, 18);
    }

    proptest! {
        #[test]
        fn add_then_sub_is_identity(a in -10_000_000_i64..10_000_000_i64, b in -10_000_000_i64..10_000_000_i64) {
            let x = Money::new(a, usd());
            let y = Money::new(b, usd());
            let sum = x.checked_add(&y).unwrap();
            prop_assert_eq!(sum.checked_sub(&y).unwrap(), x);
        }

        #[test]
        fn parse_display_roundtrip(minor in -10_000_000_i64..10_000_000_i64) {
            let m = Money::new(minor, usd());
            let s = m.to_string();
            let (amt, cur) = s.rsplit_once(' ').unwrap();
            let reparsed = Money::parse_major(amt, &CurrencyCode::new(cur).unwrap()).unwrap();
            prop_assert_eq!(reparsed, m);
        }

        /// Addition is associative while the sums stay inside i64: the
        /// three-term range here tops out at 9e9, far from the edge, so the
        /// only thing the law can be testing is the arithmetic itself.
        #[test]
        fn addition_is_associative(
            a in -3_000_000_000_i64..3_000_000_000_i64,
            b in -3_000_000_000_i64..3_000_000_000_i64,
            c in -3_000_000_000_i64..3_000_000_000_i64,
        ) {
            let (x, y, z) = (Money::new(a, usd()), Money::new(b, usd()), Money::new(c, usd()));
            let left = x.checked_add(&y).unwrap().checked_add(&z).unwrap();
            let right = x.checked_add(&y.checked_add(&z).unwrap()).unwrap();
            prop_assert_eq!(left, right);
        }

        /// `percent` is banker's rounding at the minor-unit boundary: the
        /// rounded answer is never more than half a minor unit from the exact
        /// product, and negating the amount negates the result. Both laws
        /// fail for a truncating implementation, which is what keeps invoice
        /// totals stable when a discount is applied to a credit.
        #[test]
        fn percent_is_within_half_a_minor_unit_and_sign_symmetric(
            amount in -1_000_000_000_i64..1_000_000_000_i64,
            pct in 0i64..=100,
        ) {
            let m = Money::new(amount, usd());
            let rounded = m.percent(pct).unwrap();
            let exact = (amount as i128) * (pct as i128);
            let error = (rounded.minor as i128) * 100 - exact;
            prop_assert!(
                error.abs() <= 50,
                "percent({pct}) of {amount} is {} minor, off by {error}/100",
                rounded.minor
            );
            prop_assert_eq!(
                Money::new(-amount, usd()).percent(pct).unwrap().minor,
                -rounded.minor
            );
            prop_assert_eq!(m.percent(100).unwrap(), m.clone());
            prop_assert_eq!(m.percent(0).unwrap(), Money::zero(usd()));
        }
    }
}
