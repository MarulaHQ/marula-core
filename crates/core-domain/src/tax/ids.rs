//! Offline tax-ID format and checksum validation for the approved markets.
//!
//! Format/checksum work is delegated to `stdnum` 0.2.0 behind this stable
//! adapter; NZBN has no stdnum scheme and is checked locally. These checks are
//! facts about shape/checksum only, never an online registry verification.

use super::types::TaxIdValidation;
use crate::error::DomainError;
use std::str::FromStr;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, Default,
)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum TaxIdType {
    #[default]
    EuVat,
    GbVat,
    AuAbn,
    NzGst,
    Nzbn,
    CaBn,
    CaGst,
    ZaVat,
}

impl TaxIdType {
    pub const ALL: &'static [TaxIdType] = &[
        TaxIdType::EuVat,
        TaxIdType::GbVat,
        TaxIdType::AuAbn,
        TaxIdType::NzGst,
        TaxIdType::Nzbn,
        TaxIdType::CaBn,
        TaxIdType::CaGst,
        TaxIdType::ZaVat,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            TaxIdType::EuVat => "eu_vat",
            TaxIdType::GbVat => "gb_vat",
            TaxIdType::AuAbn => "au_abn",
            TaxIdType::NzGst => "nz_gst",
            TaxIdType::Nzbn => "nzbn",
            TaxIdType::CaBn => "ca_bn",
            TaxIdType::CaGst => "ca_gst",
            TaxIdType::ZaVat => "za_vat",
        }
    }
}

impl std::fmt::Display for TaxIdType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaxIdType {
    type Err = DomainError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "eu_vat" | "vat" | "eu" => Ok(TaxIdType::EuVat),
            "gb_vat" | "uk_vat" => Ok(TaxIdType::GbVat),
            "au_abn" | "abn" => Ok(TaxIdType::AuAbn),
            "nz_gst" | "nz_ird" | "ird" => Ok(TaxIdType::NzGst),
            "nzbn" => Ok(TaxIdType::Nzbn),
            "ca_bn" => Ok(TaxIdType::CaBn),
            "ca_gst" | "gst_hst" => Ok(TaxIdType::CaGst),
            "za_vat" => Ok(TaxIdType::ZaVat),
            other => Err(DomainError::Validation(format!(
                "unknown tax id type: {other}"
            ))),
        }
    }
}

fn invalid(format: &str, reason: &str) -> TaxIdValidation {
    TaxIdValidation {
        valid: false,
        normalized: None,
        format: format.to_string(),
        source: "offline".into(),
        reason: Some(reason.to_string()),
    }
}

fn validate_stdnum(key: &str, value: &str, format: &str) -> TaxIdValidation {
    let Some(validator) = stdnum::find(key) else {
        return invalid(format, "no offline validator for this market");
    };
    match validator.validate(value) {
        Ok(valid) => TaxIdValidation {
            valid: true,
            normalized: Some(valid.compact.to_ascii_uppercase()),
            format: format.to_string(),
            source: format!("stdnum:{key}"),
            reason: None,
        },
        Err(err) => invalid(format, &err.to_string()),
    }
}

/// Validate one tax identifier for a country and type. The caller stores the
/// returned fact; this function performs no I/O and never echoes the raw value
/// in an error reason.
pub fn validate_tax_id(country: &str, kind: TaxIdType, value: &str) -> TaxIdValidation {
    let cc = country.trim().to_ascii_uppercase();
    let trimmed = value.trim().to_ascii_uppercase();
    if trimmed.is_empty() {
        return invalid(kind.as_str(), "tax id is required");
    }
    let expected_country = match kind {
        TaxIdType::EuVat => None,
        TaxIdType::GbVat => Some("GB"),
        TaxIdType::AuAbn => Some("AU"),
        TaxIdType::NzGst | TaxIdType::Nzbn => Some("NZ"),
        TaxIdType::CaBn | TaxIdType::CaGst => Some("CA"),
        TaxIdType::ZaVat => Some("ZA"),
    };
    if let Some(expected) = expected_country {
        if cc != expected {
            return invalid(
                kind.as_str(),
                &format!("{} does not belong to country {}", kind.as_str(), cc),
            );
        }
    }
    match kind {
        TaxIdType::EuVat => {
            // `eu_vat` is keyed by ISO code (GR for Greece), while Greek
            // invoices prefix the identifier with EL. Keep the registry key
            // and the invoice prefix separate; accept both spellings.
            let (lookup, prefix) = if cc == "GR" || cc == "EL" {
                ("GR", "EL")
            } else {
                (cc.as_str(), cc.as_str())
            };
            let Some(keys) = stdnum::eu_vat().get(lookup) else {
                return invalid("eu_vat", "country is not in the EU VAT table");
            };
            let mut last_reason = "invalid format".to_string();
            for key in keys {
                let candidate = trimmed
                    .strip_prefix(prefix)
                    .or_else(|| trimmed.strip_prefix(&cc))
                    .unwrap_or(&trimmed);
                let result = validate_stdnum(key, candidate, "eu_vat");
                if result.valid {
                    let mut normalized = result;
                    if let Some(compact) = normalized.normalized.clone() {
                        normalized.normalized = Some(format!("{prefix}{compact}"));
                    }
                    return normalized;
                }
                last_reason = result.reason.unwrap_or(last_reason);
            }
            invalid("eu_vat", &last_reason)
        }
        TaxIdType::GbVat => validate_stdnum("gb/vat", &trimmed, "gb_vat"),
        TaxIdType::AuAbn => validate_stdnum("au/abn", &trimmed, "au_abn"),
        TaxIdType::NzGst => validate_stdnum("nz/ird", &trimmed, "nz_gst"),
        TaxIdType::Nzbn => {
            if !trimmed
                .chars()
                .all(|c| c.is_ascii_digit() || c == ' ' || c == '-')
            {
                return invalid("nzbn", "NZBN must be 13 digits");
            }
            let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
            if digits.len() == 13 {
                TaxIdValidation {
                    valid: true,
                    normalized: Some(digits),
                    format: "nzbn".into(),
                    source: "offline:format".into(),
                    reason: None,
                }
            } else {
                invalid("nzbn", "NZBN must be 13 digits")
            }
        }
        TaxIdType::CaBn => validate_stdnum("ca/bn", &trimmed, "ca_bn"),
        TaxIdType::CaGst => validate_stdnum("ca/gst", &trimmed, "ca_gst"),
        TaxIdType::ZaVat => validate_stdnum("za/vat", &trimmed, "za_vat"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_approved_market_ids() {
        let au = validate_tax_id("AU", TaxIdType::AuAbn, "51 824 753 556");
        assert!(au.valid, "{au:?}");
        assert_eq!(au.normalized.as_deref(), Some("51824753556"));

        let gb = validate_tax_id("GB", TaxIdType::GbVat, "GB 999 0000 05");
        assert!(gb.valid, "{gb:?}");

        let za = validate_tax_id("ZA", TaxIdType::ZaVat, "4123456789");
        assert!(za.valid, "{za:?}");

        let de = validate_tax_id("DE", TaxIdType::EuVat, "DE 136 695 976");
        assert!(de.valid, "{de:?}");

        let gr = validate_tax_id("GR", TaxIdType::EuVat, "EL 123456783");
        assert!(gr.valid, "{gr:?}");
        assert_eq!(gr.normalized.as_deref(), Some("EL123456783"));

        let nzbn = validate_tax_id("NZ", TaxIdType::Nzbn, "9429 0000 0000 0");
        assert!(nzbn.valid, "{nzbn:?}");

        let nzbn_letters = validate_tax_id("NZ", TaxIdType::Nzbn, "INVALID-9429000000000");
        assert!(!nzbn_letters.valid, "{nzbn_letters:?}");

        let bad = validate_tax_id("AU", TaxIdType::AuAbn, "12345");
        assert!(!bad.valid);
        assert!(bad.normalized.is_none());

        let wrong_country = validate_tax_id("FR", TaxIdType::Nzbn, "9429000000000");
        assert!(!wrong_country.valid, "{wrong_country:?}");
        assert!(wrong_country.reason.is_some());
    }

    #[test]
    fn rejects_unsupported_eu_country() {
        let result = validate_tax_id("US", TaxIdType::EuVat, "123456789");
        assert!(!result.valid);
        assert!(result.reason.is_some());
    }
}
