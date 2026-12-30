//! Recurring-revenue version persistence (issue #527): append-only contract
//! revenue facts and the per-org coverage row.

use crate::{DbError, DbResult};
use chrono::{DateTime, NaiveDate, Utc};
use core_domain::entities::{
    BillingFrequency, ContractRevenueVersion, ContractStatus, ContractType,
};
use core_domain::revenue::MovementKind;
use sqlx::Postgres;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
struct RevenueVersionRow {
    id: Uuid,
    org_id: Uuid,
    contract_id: Uuid,
    client_id: Uuid,
    version_no: i32,
    origin: String,
    movement: String,
    contract_type: String,
    contract_status: String,
    included: bool,
    currency: String,
    billing_frequency: Option<String>,
    period_amount_minor: i64,
    monthly_amount_minor: i64,
    unit_price_minor: Option<i64>,
    unit_quantity: Option<i64>,
    contract_effective_from: NaiveDate,
    contract_effective_until: Option<NaiveDate>,
    version_effective_on: NaiveDate,
    base_currency: String,
    base_monthly_amount_minor: Option<i64>,
    fx_rate_used: Option<String>,
    fx_rate_date: Option<NaiveDate>,
    fx_source: Option<String>,
    recorded_at: DateTime<Utc>,
    recorded_by: Option<Uuid>,
}

fn corrupt(message: impl Into<String>) -> DbError {
    DbError::Corrupt(message.into())
}

fn version_from_row(row: RevenueVersionRow) -> DbResult<ContractRevenueVersion> {
    let movement = MovementKind::from_str(&row.movement)
        .map_err(|_| corrupt(format!("unknown revenue movement: {}", row.movement)))?;
    let contract_type = ContractType::from_str(&row.contract_type)
        .map_err(|_| corrupt(format!("unknown contract type: {}", row.contract_type)))?;
    let contract_status = ContractStatus::from_str(&row.contract_status)
        .map_err(|_| corrupt(format!("unknown contract status: {}", row.contract_status)))?;
    let billing_frequency = match row.billing_frequency {
        Some(value) => Some(
            BillingFrequency::from_str(&value)
                .map_err(|_| corrupt(format!("unknown billing frequency: {value}")))?,
        ),
        None => None,
    };
    Ok(ContractRevenueVersion {
        id: row.id,
        org_id: row.org_id,
        contract_id: row.contract_id,
        client_id: row.client_id,
        version_no: row.version_no,
        origin: row.origin,
        movement,
        contract_type,
        contract_status,
        included: row.included,
        currency: row.currency,
        billing_frequency,
        period_amount_minor: row.period_amount_minor,
        monthly_amount_minor: row.monthly_amount_minor,
        unit_price_minor: row.unit_price_minor,
        unit_quantity: row.unit_quantity,
        contract_effective_from: row.contract_effective_from,
        contract_effective_until: row.contract_effective_until,
        version_effective_on: row.version_effective_on,
        base_currency: row.base_currency,
        base_monthly_amount_minor: row.base_monthly_amount_minor,
        fx_rate_used: row.fx_rate_used,
        fx_rate_date: row.fx_rate_date,
        fx_source: row.fx_source,
        recorded_at: row.recorded_at,
        recorded_by: row.recorded_by,
    })
}

/// The latest version of a contract, if it has any revenue history.
pub async fn latest_version<'e, E>(
    executor: E,
    org_id: Uuid,
    contract_id: Uuid,
) -> DbResult<Option<ContractRevenueVersion>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let row = sqlx::query_as!(
        RevenueVersionRow,
        r#"SELECT id, org_id, contract_id, client_id, version_no, origin, movement,
                  contract_type, contract_status, included, currency, billing_frequency,
                  period_amount_minor, monthly_amount_minor, unit_price_minor,
                  unit_quantity, contract_effective_from, contract_effective_until,
                  version_effective_on, base_currency, base_monthly_amount_minor,
                  fx_rate_used::text AS fx_rate_used, fx_rate_date, fx_source,
                  recorded_at, recorded_by
           FROM contract_revenue_versions
           WHERE org_id = $1 AND contract_id = $2
           ORDER BY version_no DESC
           LIMIT 1"#,
        org_id,
        contract_id,
    )
    .fetch_optional(executor)
    .await?;
    row.map(version_from_row).transpose()
}

/// True when any earlier version of this contract was included in MRR. The
/// movement classifier uses this to tell a resumed draft from a first-time
/// activation.
pub async fn has_included_before<'e, E>(
    executor: E,
    org_id: Uuid,
    contract_id: Uuid,
) -> DbResult<bool>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let exists = sqlx::query_scalar!(
        r#"SELECT EXISTS(
             SELECT 1 FROM contract_revenue_versions
             WHERE org_id = $1 AND contract_id = $2 AND included
           ) AS "exists!""#,
        org_id,
        contract_id,
    )
    .fetch_one(executor)
    .await?;
    Ok(exists)
}

pub async fn next_version_no<'e, E>(executor: E, org_id: Uuid, contract_id: Uuid) -> DbResult<i32>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let next = sqlx::query_scalar!(
        r#"SELECT COALESCE(MAX(version_no), 0) + 1 AS "next!: i32"
           FROM contract_revenue_versions
           WHERE org_id = $1 AND contract_id = $2"#,
        org_id,
        contract_id,
    )
    .fetch_one(executor)
    .await?;
    Ok(next)
}

pub async fn insert_version<'e, E>(executor: E, version: &ContractRevenueVersion) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query!(
        r#"INSERT INTO contract_revenue_versions
             (id, org_id, contract_id, client_id, version_no, origin, movement,
              contract_type, contract_status, included, currency, billing_frequency,
              period_amount_minor, monthly_amount_minor, unit_price_minor, unit_quantity,
              contract_effective_from, contract_effective_until, version_effective_on,
              base_currency, base_monthly_amount_minor,
              fx_rate_used, fx_rate_date, fx_source, recorded_at, recorded_by)
           VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                   $17, $18, $19, $20, $21, $22::text::numeric, $23, $24, $25, $26)"#,
        version.id,
        version.org_id,
        version.contract_id,
        version.client_id,
        version.version_no,
        version.origin,
        version.movement.as_str(),
        version.contract_type.as_str(),
        version.contract_status.as_str(),
        version.included,
        version.currency,
        version.billing_frequency.map(|f| f.as_str()),
        version.period_amount_minor,
        version.monthly_amount_minor,
        version.unit_price_minor,
        version.unit_quantity,
        version.contract_effective_from,
        version.contract_effective_until,
        version.version_effective_on,
        version.base_currency,
        version.base_monthly_amount_minor,
        version.fx_rate_used.as_deref(),
        version.fx_rate_date,
        version.fx_source,
        version.recorded_at,
        version.recorded_by,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Records the org's revenue-history coverage start once. Pre-existing orgs
/// already have a backfill row, so this is a no-op for them; a new org's first
/// live version establishes the start date.
pub async fn ensure_coverage<'e, E>(
    executor: E,
    org_id: Uuid,
    coverage_starts_on: NaiveDate,
) -> DbResult<()>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query!(
        r#"INSERT INTO contract_revenue_coverage (org_id, coverage_starts_on, origin)
           VALUES ($1, $2, 'live')
           ON CONFLICT (org_id) DO NOTHING"#,
        org_id,
        coverage_starts_on,
    )
    .execute(executor)
    .await?;
    Ok(())
}
