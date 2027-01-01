//! Pure tax domain types (issue #426).
//!
//! No I/O, no clocks and no floating point live here. Every monetary amount is
//! integer minor units via [`Money`]; rates are integer parts per 1e8.

use crate::error::DomainError;
use crate::money::{CurrencyCode, Money};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

macro_rules! string_enum {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
        #[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            #[default]
            $($variant),+
        }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];
            pub const fn as_str(self) -> &'static str {
                match self { $($name::$variant => $text),+ }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
        impl std::str::FromStr for $name {
            type Err = DomainError;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
                    $($text => Ok($name::$variant),)+
                    other => Err(DomainError::Validation(format!(
                        concat!("invalid ", stringify!($name), ": {}"), other
                    ))),
                }
            }
        }
    };
}

string_enum!(TaxPricingBehavior {
    Exclusive => "exclusive",
    Inclusive => "inclusive",
    Inherit => "inherit",
});

string_enum!(TaxTreatment {
    Standard => "standard",
    Reduced => "reduced",
    Zero => "zero",
    Exempt => "exempt",
    ReverseCharge => "reverse_charge",
    OutsideScope => "outside_scope",
});

string_enum!(TaxDocumentKind {
    Quote => "quote",
    Invoice => "invoice",
    CreditNote => "credit_note",
    PurchaseBill => "purchase_bill",
    Preview => "preview",
});

string_enum!(TaxStatus {
    Final => "final",
    Estimated => "estimated",
    NeedsReview => "needs_review",
});

string_enum!(TaxRoundingPolicy {
    PerLine => "per_line",
    PerGroup => "per_group",
    PerDocument => "per_document",
});

string_enum!(TaxBaseKind {
    Net => "net",
    NetPlusPrior => "net_plus_prior",
});

string_enum!(TaxJurisdictionLevel {
    Country => "country",
    Region => "region",
    County => "county",
    City => "city",
    District => "district",
});

string_enum!(CustomerType {
    B2b => "b2b",
    B2c => "b2c",
    Any => "any",
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxJurisdiction {
    pub country: String,
    pub region: Option<String>,
    pub county: Option<String>,
    pub city: Option<String>,
    pub district: Option<String>,
}

impl TaxJurisdiction {
    pub fn country(country: &str) -> Self {
        Self {
            country: country.to_ascii_uppercase(),
            region: None,
            county: None,
            city: None,
            district: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxLocation {
    pub country: String,
    pub region: Option<String>,
    pub postal_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxRegistration {
    pub kind: String,
    pub country: String,
    pub region: Option<String>,
    pub scheme: Option<String>,
    pub active: bool,
    pub effective_from: Option<NaiveDate>,
    pub effective_to: Option<NaiveDate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxNexus {
    pub kind: String,
    pub country: String,
    pub region: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxSellerProfile {
    pub legal_name: Option<String>,
    pub country: Option<String>,
    pub region: Option<String>,
    pub registrations: Vec<TaxRegistration>,
    pub nexus: Vec<TaxNexus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxExemption {
    #[cfg_attr(feature = "openapi", schema(value_type = uuid::Uuid))]
    pub id: Uuid,
    pub jurisdiction_country: String,
    pub jurisdiction_region: Option<String>,
    pub scope: Option<String>,
    pub exemption_type: String,
    pub status: String,
    pub issued_on: Option<NaiveDate>,
    pub expires_on: Option<NaiveDate>,
    pub voided: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxCustomerProfile {
    pub legal_name: Option<String>,
    pub country: Option<String>,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub is_business: bool,
    pub tax_id: Option<String>,
    pub tax_id_type: Option<String>,
    pub tax_id_valid: bool,
    pub exemptions: Vec<TaxExemption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxCodeRef {
    #[cfg_attr(feature = "openapi", schema(value_type = Option<uuid::Uuid>))]
    pub id: Option<Uuid>,
    pub code: String,
    pub category: String,
    pub default_treatment: TaxTreatment,
    pub default_pricing_behavior: TaxPricingBehavior,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxRequestLine {
    pub id: String,
    pub description: String,
    /// Quantity in thousandths of a unit (1.5 = 1500).
    pub quantity_milli: i64,
    /// Unit price in minor units.
    pub unit_amount_minor: i64,
    pub tax_code: TaxCodeRef,
    pub pricing_behavior: TaxPricingBehavior,
    /// Discount allocation in minor units, applied before tax.
    pub discount_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxRequest {
    pub document_kind: TaxDocumentKind,
    #[cfg_attr(feature = "openapi", schema(value_type = Option<uuid::Uuid>))]
    pub document_id: Option<Uuid>,
    pub currency: CurrencyCode,
    pub tax_point: NaiveDate,
    pub seller: TaxSellerProfile,
    pub customer: Option<TaxCustomerProfile>,
    pub ship_to: Option<TaxLocation>,
    pub lines: Vec<TaxRequestLine>,
    pub source_assessment: Option<Box<TaxAssessment>>,
    /// Explicit request rounding policy. When `None`, the engine derives the
    /// policy from the matched active rate components: every component must
    /// agree (or the request is rejected), and no applicable component falls
    /// back to `per_line`.
    pub rounding_policy: Option<TaxRoundingPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxRateComponent {
    pub authority: String,
    pub level: TaxJurisdictionLevel,
    pub component_order: i32,
    pub base_kind: TaxBaseKind,
    /// Integer parts per 1e8 (20% = 20_000_000).
    pub rate_e8: i64,
    pub effective_from: Option<NaiveDate>,
    pub effective_to: Option<NaiveDate>,
    /// Default rounding policy for this component when the assessment request
    /// does not set one. An explicit request policy overrides it.
    pub rounding_policy: TaxRoundingPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxRule {
    #[cfg_attr(feature = "openapi", schema(value_type = uuid::Uuid))]
    pub id: Uuid,
    pub jurisdiction: TaxJurisdiction,
    pub customer_type: CustomerType,
    pub requested_treatment: Option<TaxTreatment>,
    pub treatment: TaxTreatment,
    pub priority: i32,
    pub effective_from: Option<NaiveDate>,
    pub effective_to: Option<NaiveDate>,
    pub requires_cross_border: bool,
    pub code_category: Option<String>,
    pub legal_mention: Option<String>,
    pub rates: Vec<TaxRateComponent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxTableSnapshot {
    #[cfg_attr(feature = "openapi", schema(value_type = Option<uuid::Uuid>))]
    pub release_id: Option<Uuid>,
    pub label: String,
    pub content_hash: String,
    pub rules: Vec<TaxRule>,
    pub operator_verify_required: bool,
    pub source_notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxLineComponent {
    pub authority: String,
    pub level: TaxJurisdictionLevel,
    pub treatment: TaxTreatment,
    pub base_kind: TaxBaseKind,
    pub rate_e8: i64,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub base: Money,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub tax: Money,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxLineAssessment {
    pub line_id: String,
    pub description: String,
    pub treatment: TaxTreatment,
    pub pricing_behavior: TaxPricingBehavior,
    pub included_in_price: bool,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub base: Money,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub tax: Money,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub gross: Money,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub rounding_adjustment: Money,
    pub rate_e8: i64,
    #[cfg_attr(feature = "openapi", schema(value_type = Option<uuid::Uuid>))]
    pub exemption_id: Option<Uuid>,
    pub legal_mention: Option<String>,
    pub components: Vec<TaxLineComponent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxJurisdictionTotal {
    pub authority: String,
    pub level: TaxJurisdictionLevel,
    pub treatment: TaxTreatment,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub base: Money,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub tax: Money,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxMissingFact {
    pub code: String,
    pub line_id: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxAssessment {
    pub status: TaxStatus,
    pub currency: CurrencyCode,
    pub lines: Vec<TaxLineAssessment>,
    pub jurisdictions: Vec<TaxJurisdictionTotal>,
    pub missing_facts: Vec<TaxMissingFact>,
    pub legal_mentions: Vec<String>,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub subtotal_net: Money,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub tax_total: Money,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub gross_total: Money,
    #[cfg_attr(feature = "openapi", schema(value_type = Money))]
    pub rounding_adjustment: Money,
    pub rounding_policy: TaxRoundingPolicy,
    pub provider: String,
    #[cfg_attr(feature = "openapi", schema(value_type = Option<uuid::Uuid>))]
    pub release_id: Option<Uuid>,
    pub release_hash: Option<String>,
    pub is_credit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TaxError {
    #[error("invalid tax request: {0}")]
    InvalidRequest(String),
    #[error("tax calculation failed: {0}")]
    Calculation(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxIdValidation {
    pub valid: bool,
    pub normalized: Option<String>,
    pub format: String,
    pub source: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxReleaseView {
    #[cfg_attr(feature = "openapi", schema(value_type = uuid::Uuid))]
    pub id: Uuid,
    pub label: String,
    pub status: String,
    pub published_at: Option<DateTime<Utc>>,
    pub content_hash: Option<String>,
    pub source_notes: Option<String>,
    pub starter_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct StarterTaxCode {
    pub code: String,
    pub label: String,
    pub category: String,
    pub default_treatment: TaxTreatment,
    pub default_pricing_behavior: TaxPricingBehavior,
}
