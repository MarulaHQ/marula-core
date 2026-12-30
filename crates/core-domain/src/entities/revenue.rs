//! Recurring-revenue version facts shared by the API, events and read models.

use crate::entities::contract::{BillingFrequency, ContractStatus, ContractType};
use crate::ids::{ClientId, ContractId, OrgId, UserId};
use crate::revenue::MovementKind;
use chrono::{DateTime, NaiveDate, Utc};

/// One immutable, effective-dated recurring-revenue version of a contract.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ContractRevenueVersion {
    #[cfg_attr(feature = "openapi", schema(value_type = uuid::Uuid))]
    pub id: uuid::Uuid,
    #[cfg_attr(feature = "openapi", schema(value_type = uuid::Uuid))]
    pub org_id: OrgId,
    #[cfg_attr(feature = "openapi", schema(value_type = uuid::Uuid))]
    pub contract_id: ContractId,
    #[cfg_attr(feature = "openapi", schema(value_type = uuid::Uuid))]
    pub client_id: ClientId,
    pub version_no: i32,
    /// `live` for API writes, `backfill` for the migration's opening version.
    pub origin: String,
    pub movement: MovementKind,
    pub contract_type: ContractType,
    pub contract_status: ContractStatus,
    /// True when the version is active recurring revenue.
    pub included: bool,
    pub currency: String,
    pub billing_frequency: Option<BillingFrequency>,
    pub period_amount_minor: i64,
    pub monthly_amount_minor: i64,
    pub unit_price_minor: Option<i64>,
    pub unit_quantity: Option<i64>,
    pub contract_effective_from: NaiveDate,
    pub contract_effective_until: Option<NaiveDate>,
    pub version_effective_on: NaiveDate,
    pub base_currency: String,
    /// NULL when the version is foreign-currency and no locked rate was
    /// available; never silently converted on read.
    pub base_monthly_amount_minor: Option<i64>,
    /// Stored at 12 decimal places when a locked snapshot exists.
    pub fx_rate_used: Option<String>,
    pub fx_rate_date: Option<NaiveDate>,
    pub fx_source: Option<String>,
    pub recorded_at: DateTime<Utc>,
    #[cfg_attr(feature = "openapi", schema(value_type = Option<uuid::Uuid>))]
    pub recorded_by: Option<UserId>,
}

/// History coverage start for an org's recurring-revenue facts.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ContractRevenueCoverage {
    #[cfg_attr(feature = "openapi", schema(value_type = uuid::Uuid))]
    pub org_id: OrgId,
    pub coverage_starts_on: NaiveDate,
    pub origin: String,
    pub recorded_at: DateTime<Utc>,
}
