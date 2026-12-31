//! Tax foundation persistence (issue #426; migrations 0340/0341).
//!
//! Query style: this module uses runtime `sqlx::query_as` / `sqlx::query`
//! statements because the lane pauses before gate-approved database access,
//! so the offline `.sqlx/` cache cannot be regenerated here. Every statement
//! uses bound parameters and an explicit `org_id` predicate on top of RLS;
//! the projection lists are closed constants or fixed SQL. Convert fixed
//! statements to checked macros during the gate phase if required.

use crate::{DbError, DbResult};
use chrono::{DateTime, NaiveDate, Utc};
use core_domain::tax::{
    CustomerType, TaxAssessment, TaxBaseKind, TaxJurisdictionLevel, TaxPricingBehavior,
    TaxRateComponent, TaxRoundingPolicy, TaxRule, TaxTableSnapshot, TaxTreatment,
};
use serde_json::Value;
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OrgTaxProfileRow {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub base_currency: String,
    pub legal_name: Option<String>,
    pub legal_address_line1: Option<String>,
    pub legal_address_line2: Option<String>,
    pub legal_city: Option<String>,
    pub legal_region: Option<String>,
    pub legal_postal_code: Option<String>,
    pub legal_country: Option<String>,
    pub tax_contact_email: Option<String>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxRegistrationRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub kind: String,
    pub country: String,
    pub region: Option<String>,
    pub scheme: Option<String>,
    pub registration_number: String,
    pub effective_from: Option<NaiveDate>,
    pub effective_to: Option<NaiveDate>,
    pub status: String,
    pub verified_at: Option<DateTime<Utc>>,
    pub source: Option<String>,
    pub notes: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxNexusRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub kind: String,
    pub country: String,
    pub region: Option<String>,
    pub threshold_amount_minor: Option<i64>,
    pub threshold_currency: Option<String>,
    pub threshold_source: Option<String>,
    pub review_on: Option<NaiveDate>,
    pub next_review_on: Option<NaiveDate>,
    pub notes: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ClientTaxProfileRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub client_id: Uuid,
    pub legal_name: Option<String>,
    pub address_line1: Option<String>,
    pub address_line2: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub tax_id_type: Option<String>,
    pub tax_id_value: Option<String>,
    pub tax_id_normalized: Option<String>,
    pub tax_id_validation_status: Option<String>,
    pub tax_id_validation_source: Option<String>,
    pub tax_id_validated_at: Option<DateTime<Utc>>,
    pub default_tax_code_id: Option<Uuid>,
    pub notes: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct VendorTaxProfileRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub vendor_id: Uuid,
    pub legal_name: Option<String>,
    pub address_line1: Option<String>,
    pub address_line2: Option<String>,
    pub city: Option<String>,
    pub region: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub tax_id_type: Option<String>,
    pub tax_id_value: Option<String>,
    pub tax_id_normalized: Option<String>,
    pub tax_id_validation_status: Option<String>,
    pub tax_id_validation_source: Option<String>,
    pub tax_id_validated_at: Option<DateTime<Utc>>,
    pub default_tax_treatment: Option<String>,
    pub notes: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxExemptionRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub client_id: Uuid,
    pub jurisdiction_country: String,
    pub jurisdiction_region: Option<String>,
    pub scope: Option<String>,
    pub exemption_type: String,
    pub certificate_number: String,
    pub issued_on: Option<NaiveDate>,
    pub expires_on: Option<NaiveDate>,
    pub status: String,
    pub verified_by: Option<Uuid>,
    pub verified_at: Option<DateTime<Utc>>,
    pub voided_at: Option<DateTime<Utc>>,
    pub voided_by: Option<Uuid>,
    pub void_reason: Option<String>,
    pub supersedes_id: Option<Uuid>,
    pub notes: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub attachment_id: Option<Uuid>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxCodeRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub code: String,
    pub label: String,
    pub category: String,
    pub default_treatment: String,
    pub default_pricing_behavior: String,
    pub active: bool,
    pub retired_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxCodeMappingRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub tax_code_id: Uuid,
    pub target_kind: String,
    pub target_key: String,
    pub external_code: String,
    pub external_label: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxReleaseRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub label: String,
    pub status: String,
    pub published_at: Option<DateTime<Utc>>,
    pub content_hash: Option<String>,
    pub source_notes: Option<String>,
    pub starter_key: Option<String>,
    pub copied_from_release_id: Option<Uuid>,
    pub operator_verify_required: bool,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxRuleRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub release_id: Uuid,
    pub country: String,
    pub region: Option<String>,
    pub county: Option<String>,
    pub city: Option<String>,
    pub district: Option<String>,
    pub customer_type: String,
    pub requested_treatment: Option<String>,
    pub treatment: String,
    pub priority: i32,
    pub effective_from: Option<NaiveDate>,
    pub effective_to: Option<NaiveDate>,
    pub requires_cross_border: bool,
    pub code_category: Option<String>,
    pub legal_mention: Option<String>,
    pub place_of_supply: Value,
    pub source_notes: Option<String>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxRateRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub release_id: Uuid,
    pub rule_id: Uuid,
    pub authority: String,
    pub level: String,
    pub component_order: i32,
    pub base_kind: String,
    pub rate_e8: i64,
    pub effective_from: Option<NaiveDate>,
    pub effective_to: Option<NaiveDate>,
    pub rounding_policy: String,
    pub source: Option<String>,
}

#[derive(Debug, Clone, FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxOrgSettingsRow {
    pub org_id: Uuid,
    pub selected_release_id: Option<Uuid>,
    pub provider_key: String,
    pub updated_by: Option<Uuid>,
    pub updated_at: DateTime<Utc>,
}

pub struct NewRegistration<'a> {
    pub id: Option<Uuid>,
    pub kind: &'a str,
    pub country: &'a str,
    pub region: Option<&'a str>,
    pub scheme: Option<&'a str>,
    pub registration_number: &'a str,
    pub effective_from: Option<NaiveDate>,
    pub effective_to: Option<NaiveDate>,
    pub status: &'a str,
    pub source: Option<&'a str>,
    pub notes: Option<&'a str>,
}

pub struct NewNexus<'a> {
    pub id: Option<Uuid>,
    pub kind: &'a str,
    pub country: &'a str,
    pub region: Option<&'a str>,
    pub threshold_amount_minor: Option<i64>,
    pub threshold_currency: Option<&'a str>,
    pub threshold_source: Option<&'a str>,
    pub review_on: Option<NaiveDate>,
    pub next_review_on: Option<NaiveDate>,
    pub notes: Option<&'a str>,
}

pub struct ClientProfileInput<'a> {
    pub legal_name: Option<&'a str>,
    pub address_line1: Option<&'a str>,
    pub address_line2: Option<&'a str>,
    pub city: Option<&'a str>,
    pub region: Option<&'a str>,
    pub postal_code: Option<&'a str>,
    pub country: Option<&'a str>,
    pub tax_id_type: Option<&'a str>,
    pub tax_id_value: Option<&'a str>,
    pub tax_id_normalized: Option<&'a str>,
    pub tax_id_validation_status: Option<&'a str>,
    pub tax_id_validation_source: Option<&'a str>,
    pub default_tax_code_id: Option<Uuid>,
    pub notes: Option<&'a str>,
}

pub struct VendorProfileInput<'a> {
    pub legal_name: Option<&'a str>,
    pub address_line1: Option<&'a str>,
    pub address_line2: Option<&'a str>,
    pub city: Option<&'a str>,
    pub region: Option<&'a str>,
    pub postal_code: Option<&'a str>,
    pub country: Option<&'a str>,
    pub tax_id_type: Option<&'a str>,
    pub tax_id_value: Option<&'a str>,
    pub tax_id_normalized: Option<&'a str>,
    pub tax_id_validation_status: Option<&'a str>,
    pub tax_id_validation_source: Option<&'a str>,
    pub default_tax_treatment: Option<&'a str>,
    pub notes: Option<&'a str>,
}

pub struct NewExemption<'a> {
    pub id: Uuid,
    pub client_id: Uuid,
    pub jurisdiction_country: &'a str,
    pub jurisdiction_region: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub exemption_type: &'a str,
    pub certificate_number: &'a str,
    pub issued_on: Option<NaiveDate>,
    pub expires_on: Option<NaiveDate>,
    pub supersedes_id: Option<Uuid>,
    pub notes: Option<&'a str>,
}

pub struct NewTaxCode<'a> {
    pub id: Option<Uuid>,
    pub code: &'a str,
    pub label: &'a str,
    pub category: &'a str,
    pub default_treatment: &'a str,
    pub default_pricing_behavior: &'a str,
}

pub async fn get_org_tax_profile(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> DbResult<OrgTaxProfileRow> {
    sqlx::query_as(
        "SELECT id, name, slug, base_currency, legal_name, legal_address_line1,
                legal_address_line2, legal_city, legal_region, legal_postal_code,
                legal_country, tax_contact_email
           FROM orgs WHERE id = $1",
    )
    .bind(org_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

#[allow(clippy::too_many_arguments)]
pub async fn update_org_tax_profile(
    conn: &mut PgConnection,
    org_id: Uuid,
    legal_name: Option<&str>,
    line1: Option<&str>,
    line2: Option<&str>,
    city: Option<&str>,
    region: Option<&str>,
    postal: Option<&str>,
    country: Option<&str>,
    email: Option<&str>,
) -> DbResult<OrgTaxProfileRow> {
    sqlx::query_as(
        "UPDATE orgs SET legal_name = $2, legal_address_line1 = $3,
                legal_address_line2 = $4, legal_city = $5, legal_region = $6,
                legal_postal_code = $7, legal_country = $8, tax_contact_email = $9
          WHERE id = $1
          RETURNING id, name, slug, base_currency, legal_name, legal_address_line1,
                    legal_address_line2, legal_city, legal_region, legal_postal_code,
                    legal_country, tax_contact_email",
    )
    .bind(org_id)
    .bind(legal_name)
    .bind(line1)
    .bind(line2)
    .bind(city)
    .bind(region)
    .bind(postal)
    .bind(country)
    .bind(email)
    .fetch_one(&mut *conn)
    .await
    .map_err(DbError::from)
}

pub async fn list_registrations(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> DbResult<Vec<TaxRegistrationRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, kind, country, region, scheme, registration_number,
                effective_from, effective_to, status, verified_at, source, notes,
                created_by, created_at, updated_at
           FROM tax_registrations WHERE org_id = $1 ORDER BY country, kind, id",
    )
    .bind(org_id)
    .fetch_all(&mut *conn)
    .await?)
}

pub async fn get_registration(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<TaxRegistrationRow> {
    sqlx::query_as(
        "SELECT id, org_id, kind, country, region, scheme, registration_number,
                effective_from, effective_to, status, verified_at, source, notes,
                created_by, created_at, updated_at
           FROM tax_registrations WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn upsert_registration(
    conn: &mut PgConnection,
    org_id: Uuid,
    created_by: Uuid,
    input: &NewRegistration<'_>,
) -> DbResult<TaxRegistrationRow> {
    let id = input.id.unwrap_or_else(Uuid::now_v7);
    sqlx::query_as(
        "INSERT INTO tax_registrations
            (id, org_id, kind, country, region, scheme, registration_number,
             effective_from, effective_to, status, source, notes, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
         ON CONFLICT (id) DO UPDATE SET
            kind = EXCLUDED.kind, country = EXCLUDED.country, region = EXCLUDED.region,
            scheme = EXCLUDED.scheme, registration_number = EXCLUDED.registration_number,
            effective_from = EXCLUDED.effective_from, effective_to = EXCLUDED.effective_to,
            status = EXCLUDED.status, source = EXCLUDED.source, notes = EXCLUDED.notes,
            updated_at = now()
         WHERE tax_registrations.org_id = EXCLUDED.org_id
         RETURNING id, org_id, kind, country, region, scheme, registration_number,
                   effective_from, effective_to, status, verified_at, source, notes,
                   created_by, created_at, updated_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(input.kind)
    .bind(input.country.to_ascii_uppercase())
    .bind(input.region)
    .bind(input.scheme)
    .bind(input.registration_number)
    .bind(input.effective_from)
    .bind(input.effective_to)
    .bind(input.status)
    .bind(input.source)
    .bind(input.notes)
    .bind(created_by)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn list_nexus(conn: &mut PgConnection, org_id: Uuid) -> DbResult<Vec<TaxNexusRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, kind, country, region, threshold_amount_minor,
                threshold_currency, threshold_source, review_on, next_review_on,
                notes, created_by, created_at, updated_at
           FROM tax_nexus WHERE org_id = $1 ORDER BY country, kind, id",
    )
    .bind(org_id)
    .fetch_all(&mut *conn)
    .await?)
}

pub async fn upsert_nexus(
    conn: &mut PgConnection,
    org_id: Uuid,
    created_by: Uuid,
    input: &NewNexus<'_>,
) -> DbResult<TaxNexusRow> {
    let id = input.id.unwrap_or_else(Uuid::now_v7);
    sqlx::query_as(
        "INSERT INTO tax_nexus
            (id, org_id, kind, country, region, threshold_amount_minor,
             threshold_currency, threshold_source, review_on, next_review_on,
             notes, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
         ON CONFLICT (id) DO UPDATE SET
            kind = EXCLUDED.kind, country = EXCLUDED.country, region = EXCLUDED.region,
            threshold_amount_minor = EXCLUDED.threshold_amount_minor,
            threshold_currency = EXCLUDED.threshold_currency,
            threshold_source = EXCLUDED.threshold_source,
            review_on = EXCLUDED.review_on, next_review_on = EXCLUDED.next_review_on,
            notes = EXCLUDED.notes, updated_at = now()
         WHERE tax_nexus.org_id = EXCLUDED.org_id
         RETURNING id, org_id, kind, country, region, threshold_amount_minor,
                   threshold_currency, threshold_source, review_on, next_review_on,
                   notes, created_by, created_at, updated_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(input.kind)
    .bind(input.country.to_ascii_uppercase())
    .bind(input.region)
    .bind(input.threshold_amount_minor)
    .bind(input.threshold_currency)
    .bind(input.threshold_source)
    .bind(input.review_on)
    .bind(input.next_review_on)
    .bind(input.notes)
    .bind(created_by)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn get_client_profile(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
) -> DbResult<Option<ClientTaxProfileRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, client_id, legal_name, address_line1, address_line2,
                city, region, postal_code, country, tax_id_type, tax_id_value,
                tax_id_normalized, tax_id_validation_status, tax_id_validation_source,
                tax_id_validated_at, default_tax_code_id, notes, created_by,
                created_at, updated_at
           FROM client_tax_profiles WHERE org_id = $1 AND client_id = $2",
    )
    .bind(org_id)
    .bind(client_id)
    .fetch_optional(&mut *conn)
    .await?)
}

pub async fn upsert_client_profile(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    created_by: Uuid,
    input: &ClientProfileInput<'_>,
) -> DbResult<ClientTaxProfileRow> {
    sqlx::query_as(
        "INSERT INTO client_tax_profiles
            (id, org_id, client_id, legal_name, address_line1, address_line2,
             city, region, postal_code, country, tax_id_type, tax_id_value,
             tax_id_normalized, tax_id_validation_status, tax_id_validation_source,
             tax_id_validated_at, default_tax_code_id, notes, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15, now(),$16,$17,$18)
         ON CONFLICT (org_id, client_id) DO UPDATE SET
            legal_name = EXCLUDED.legal_name, address_line1 = EXCLUDED.address_line1,
            address_line2 = EXCLUDED.address_line2, city = EXCLUDED.city,
            region = EXCLUDED.region, postal_code = EXCLUDED.postal_code,
            country = EXCLUDED.country, tax_id_type = EXCLUDED.tax_id_type,
            tax_id_value = EXCLUDED.tax_id_value,
            tax_id_normalized = EXCLUDED.tax_id_normalized,
            tax_id_validation_status = EXCLUDED.tax_id_validation_status,
            tax_id_validation_source = EXCLUDED.tax_id_validation_source,
            tax_id_validated_at = now(),
            default_tax_code_id = EXCLUDED.default_tax_code_id,
            notes = EXCLUDED.notes, updated_at = now()
         RETURNING id, org_id, client_id, legal_name, address_line1, address_line2,
                   city, region, postal_code, country, tax_id_type, tax_id_value,
                   tax_id_normalized, tax_id_validation_status, tax_id_validation_source,
                   tax_id_validated_at, default_tax_code_id, notes, created_by,
                   created_at, updated_at",
    )
    .bind(Uuid::now_v7())
    .bind(org_id)
    .bind(client_id)
    .bind(input.legal_name)
    .bind(input.address_line1)
    .bind(input.address_line2)
    .bind(input.city)
    .bind(input.region)
    .bind(input.postal_code)
    .bind(input.country)
    .bind(input.tax_id_type)
    .bind(input.tax_id_value)
    .bind(input.tax_id_normalized)
    .bind(input.tax_id_validation_status)
    .bind(input.tax_id_validation_source)
    .bind(input.default_tax_code_id)
    .bind(input.notes)
    .bind(created_by)
    .fetch_one(&mut *conn)
    .await
    .map_err(DbError::from)
}

pub async fn get_vendor_profile(
    conn: &mut PgConnection,
    org_id: Uuid,
    vendor_id: Uuid,
) -> DbResult<Option<VendorTaxProfileRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, vendor_id, legal_name, address_line1, address_line2,
                city, region, postal_code, country, tax_id_type, tax_id_value,
                tax_id_normalized, tax_id_validation_status, tax_id_validation_source,
                tax_id_validated_at, default_tax_treatment, notes, created_by,
                created_at, updated_at
           FROM vendor_tax_profiles WHERE org_id = $1 AND vendor_id = $2",
    )
    .bind(org_id)
    .bind(vendor_id)
    .fetch_optional(&mut *conn)
    .await?)
}

pub async fn upsert_vendor_profile(
    conn: &mut PgConnection,
    org_id: Uuid,
    vendor_id: Uuid,
    created_by: Uuid,
    input: &VendorProfileInput<'_>,
) -> DbResult<VendorTaxProfileRow> {
    sqlx::query_as(
        "INSERT INTO vendor_tax_profiles
            (id, org_id, vendor_id, legal_name, address_line1, address_line2,
             city, region, postal_code, country, tax_id_type, tax_id_value,
             tax_id_normalized, tax_id_validation_status, tax_id_validation_source,
             tax_id_validated_at, default_tax_treatment, notes, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15, now(),$16,$17,$18)
         ON CONFLICT (org_id, vendor_id) DO UPDATE SET
            legal_name = EXCLUDED.legal_name, address_line1 = EXCLUDED.address_line1,
            address_line2 = EXCLUDED.address_line2, city = EXCLUDED.city,
            region = EXCLUDED.region, postal_code = EXCLUDED.postal_code,
            country = EXCLUDED.country, tax_id_type = EXCLUDED.tax_id_type,
            tax_id_value = EXCLUDED.tax_id_value,
            tax_id_normalized = EXCLUDED.tax_id_normalized,
            tax_id_validation_status = EXCLUDED.tax_id_validation_status,
            tax_id_validation_source = EXCLUDED.tax_id_validation_source,
            tax_id_validated_at = now(),
            default_tax_treatment = EXCLUDED.default_tax_treatment,
            notes = EXCLUDED.notes, updated_at = now()
         RETURNING id, org_id, vendor_id, legal_name, address_line1, address_line2,
                   city, region, postal_code, country, tax_id_type, tax_id_value,
                   tax_id_normalized, tax_id_validation_status, tax_id_validation_source,
                   tax_id_validated_at, default_tax_treatment, notes, created_by,
                   created_at, updated_at",
    )
    .bind(Uuid::now_v7())
    .bind(org_id)
    .bind(vendor_id)
    .bind(input.legal_name)
    .bind(input.address_line1)
    .bind(input.address_line2)
    .bind(input.city)
    .bind(input.region)
    .bind(input.postal_code)
    .bind(input.country)
    .bind(input.tax_id_type)
    .bind(input.tax_id_value)
    .bind(input.tax_id_normalized)
    .bind(input.tax_id_validation_status)
    .bind(input.tax_id_validation_source)
    .bind(input.default_tax_treatment)
    .bind(input.notes)
    .bind(created_by)
    .fetch_one(&mut *conn)
    .await
    .map_err(DbError::from)
}

pub async fn list_exemptions(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Option<Uuid>,
) -> DbResult<Vec<TaxExemptionRow>> {
    Ok(sqlx::query_as(
        "SELECT e.id, e.org_id, e.client_id, e.jurisdiction_country,
                e.jurisdiction_region, e.scope, e.exemption_type,
                e.certificate_number, e.issued_on, e.expires_on, e.status,
                e.verified_by, e.verified_at, e.voided_at, e.voided_by,
                e.void_reason, e.supersedes_id, e.notes, e.created_by,
                e.created_at, e.updated_at,
                (SELECT a.id FROM attachments a
                  WHERE a.org_id = e.org_id AND a.tax_exemption_id = e.id
                  LIMIT 1) AS attachment_id
           FROM tax_exemptions e
          WHERE e.org_id = $1 AND ($2::uuid IS NULL OR e.client_id = $2)
          ORDER BY e.created_at DESC, e.id",
    )
    .bind(org_id)
    .bind(client_id)
    .fetch_all(&mut *conn)
    .await?)
}

pub async fn get_exemption(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<TaxExemptionRow> {
    sqlx::query_as(
        "SELECT e.id, e.org_id, e.client_id, e.jurisdiction_country,
                e.jurisdiction_region, e.scope, e.exemption_type,
                e.certificate_number, e.issued_on, e.expires_on, e.status,
                e.verified_by, e.verified_at, e.voided_at, e.voided_by,
                e.void_reason, e.supersedes_id, e.notes, e.created_by,
                e.created_at, e.updated_at,
                (SELECT a.id FROM attachments a
                  WHERE a.org_id = e.org_id AND a.tax_exemption_id = e.id
                  LIMIT 1) AS attachment_id
           FROM tax_exemptions e WHERE e.org_id = $1 AND e.id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn insert_exemption(
    conn: &mut PgConnection,
    org_id: Uuid,
    created_by: Uuid,
    input: &NewExemption<'_>,
) -> DbResult<TaxExemptionRow> {
    sqlx::query(
        "INSERT INTO tax_exemptions
            (id, org_id, client_id, jurisdiction_country, jurisdiction_region,
             scope, exemption_type, certificate_number, issued_on, expires_on,
             supersedes_id, notes, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
    )
    .bind(input.id)
    .bind(org_id)
    .bind(input.client_id)
    .bind(input.jurisdiction_country.to_ascii_uppercase())
    .bind(input.jurisdiction_region)
    .bind(input.scope)
    .bind(input.exemption_type)
    .bind(input.certificate_number)
    .bind(input.issued_on)
    .bind(input.expires_on)
    .bind(input.supersedes_id)
    .bind(input.notes)
    .bind(created_by)
    .execute(&mut *conn)
    .await?;
    get_exemption(conn, org_id, input.id).await
}

pub async fn verify_exemption(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    actor: Uuid,
) -> DbResult<TaxExemptionRow> {
    let res = sqlx::query(
        "UPDATE tax_exemptions SET status = 'verified', verified_by = $3,
                verified_at = now(), updated_at = now()
          WHERE org_id = $1 AND id = $2 AND status = 'recorded' AND voided_at IS NULL",
    )
    .bind(org_id)
    .bind(id)
    .bind(actor)
    .execute(&mut *conn)
    .await?;
    let row = get_exemption(conn, org_id, id).await?;
    if res.rows_affected() == 0 {
        // Deliberate idempotence for an already-verified certificate; a
        // revoked or otherwise invalid transition is a conflict.
        if row.status == "verified" && row.voided_at.is_none() {
            return Ok(row);
        }
        return Err(DbError::Conflict(
            "only a recorded exemption certificate can be verified".into(),
        ));
    }
    Ok(row)
}

pub async fn void_exemption(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    actor: Uuid,
    reason: &str,
) -> DbResult<TaxExemptionRow> {
    let res = sqlx::query(
        "UPDATE tax_exemptions SET status = 'revoked', voided_at = now(),
                voided_by = $3, void_reason = $4, updated_at = now()
          WHERE org_id = $1 AND id = $2 AND voided_at IS NULL",
    )
    .bind(org_id)
    .bind(id)
    .bind(actor)
    .bind(reason)
    .execute(&mut *conn)
    .await?;
    let row = get_exemption(conn, org_id, id).await?;
    if res.rows_affected() == 0 {
        return Err(DbError::Conflict(
            "only a live exemption certificate can be voided".into(),
        ));
    }
    Ok(row)
}

pub async fn get_exemption_attachment(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<Option<Uuid>> {
    let row: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM attachments WHERE org_id = $1 AND tax_exemption_id = $2")
            .bind(org_id)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    Ok(row.map(|r| r.0))
}

pub async fn link_exemption_attachment(
    conn: &mut PgConnection,
    org_id: Uuid,
    exemption_id: Uuid,
    attachment_id: Uuid,
) -> DbResult<()> {
    sqlx::query(
        "UPDATE attachments SET tax_exemption_id = $3
          WHERE org_id = $1 AND id = $2 AND tax_exemption_id IS NULL",
    )
    .bind(org_id)
    .bind(attachment_id)
    .bind(exemption_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn list_tax_codes(conn: &mut PgConnection, org_id: Uuid) -> DbResult<Vec<TaxCodeRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, code, label, category, default_treatment,
                default_pricing_behavior, active, retired_at, created_by,
                created_at, updated_at
           FROM tax_codes WHERE org_id = $1 ORDER BY active DESC, code, id",
    )
    .bind(org_id)
    .fetch_all(&mut *conn)
    .await?)
}

pub async fn get_tax_code(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<TaxCodeRow> {
    sqlx::query_as(
        "SELECT id, org_id, code, label, category, default_treatment,
                default_pricing_behavior, active, retired_at, created_by,
                created_at, updated_at
           FROM tax_codes WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn upsert_tax_code(
    conn: &mut PgConnection,
    org_id: Uuid,
    created_by: Uuid,
    input: &NewTaxCode<'_>,
) -> DbResult<TaxCodeRow> {
    let id = input.id.unwrap_or_else(Uuid::now_v7);
    sqlx::query_as(
        "INSERT INTO tax_codes
            (id, org_id, code, label, category, default_treatment,
             default_pricing_behavior, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
         ON CONFLICT (id) DO UPDATE SET
            code = EXCLUDED.code, label = EXCLUDED.label,
            category = EXCLUDED.category, default_treatment = EXCLUDED.default_treatment,
            default_pricing_behavior = EXCLUDED.default_pricing_behavior,
            updated_at = now()
         WHERE tax_codes.org_id = EXCLUDED.org_id AND tax_codes.active
         RETURNING id, org_id, code, label, category, default_treatment,
                   default_pricing_behavior, active, retired_at, created_by,
                   created_at, updated_at",
    )
    .bind(id)
    .bind(org_id)
    .bind(input.code.trim().to_ascii_lowercase())
    .bind(input.label)
    .bind(input.category)
    .bind(input.default_treatment)
    .bind(input.default_pricing_behavior)
    .bind(created_by)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn retire_tax_code(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<TaxCodeRow> {
    sqlx::query_as(
        "UPDATE tax_codes SET active = false, retired_at = now(), updated_at = now()
          WHERE org_id = $1 AND id = $2 AND active
          RETURNING id, org_id, code, label, category, default_treatment,
                    default_pricing_behavior, active, retired_at, created_by,
                    created_at, updated_at",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn list_code_mappings(
    conn: &mut PgConnection,
    org_id: Uuid,
    tax_code_id: Uuid,
) -> DbResult<Vec<TaxCodeMappingRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, tax_code_id, target_kind, target_key, external_code,
                external_label, created_by, created_at, updated_at
           FROM tax_code_mappings
          WHERE org_id = $1 AND tax_code_id = $2
          ORDER BY target_kind, target_key, id",
    )
    .bind(org_id)
    .bind(tax_code_id)
    .fetch_all(&mut *conn)
    .await?)
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_code_mapping(
    conn: &mut PgConnection,
    org_id: Uuid,
    tax_code_id: Uuid,
    created_by: Uuid,
    target_kind: &str,
    target_key: &str,
    external_code: &str,
    external_label: Option<&str>,
) -> DbResult<TaxCodeMappingRow> {
    sqlx::query_as(
        "INSERT INTO tax_code_mappings
            (id, org_id, tax_code_id, target_kind, target_key, external_code,
             external_label, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
         ON CONFLICT (org_id, tax_code_id, target_kind, target_key) DO UPDATE SET
            external_code = EXCLUDED.external_code,
            external_label = EXCLUDED.external_label, updated_at = now()
         RETURNING id, org_id, tax_code_id, target_kind, target_key, external_code,
                   external_label, created_by, created_at, updated_at",
    )
    .bind(Uuid::now_v7())
    .bind(org_id)
    .bind(tax_code_id)
    .bind(target_kind)
    .bind(target_key)
    .bind(external_code)
    .bind(external_label)
    .bind(created_by)
    .fetch_one(&mut *conn)
    .await
    .map_err(DbError::from)
}

pub async fn delete_code_mapping(
    conn: &mut PgConnection,
    org_id: Uuid,
    tax_code_id: Uuid,
    mapping_id: Uuid,
) -> DbResult<()> {
    let res = sqlx::query(
        "DELETE FROM tax_code_mappings WHERE org_id = $1 AND tax_code_id = $2 AND id = $3",
    )
    .bind(org_id)
    .bind(tax_code_id)
    .bind(mapping_id)
    .execute(&mut *conn)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

pub async fn list_releases(conn: &mut PgConnection, org_id: Uuid) -> DbResult<Vec<TaxReleaseRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, label, status, published_at, content_hash,
                source_notes, starter_key, copied_from_release_id,
                operator_verify_required, created_by, created_at, updated_at
           FROM tax_table_releases WHERE org_id = $1
          ORDER BY created_at DESC, id",
    )
    .bind(org_id)
    .fetch_all(&mut *conn)
    .await?)
}

pub async fn get_release(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<TaxReleaseRow> {
    sqlx::query_as(
        "SELECT id, org_id, label, status, published_at, content_hash,
                source_notes, starter_key, copied_from_release_id,
                operator_verify_required, created_by, created_at, updated_at
           FROM tax_table_releases WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn list_release_rules(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
) -> DbResult<Vec<TaxRuleRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, release_id, country, region, county, city, district,
                customer_type, requested_treatment, treatment, priority,
                effective_from, effective_to, requires_cross_border,
                code_category, legal_mention, place_of_supply, source_notes
           FROM tax_rules WHERE org_id = $1 AND release_id = $2
          ORDER BY priority DESC, country, id",
    )
    .bind(org_id)
    .bind(release_id)
    .fetch_all(&mut *conn)
    .await?)
}

pub async fn list_release_rates(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
) -> DbResult<Vec<TaxRateRow>> {
    Ok(sqlx::query_as(
        "SELECT id, org_id, release_id, rule_id, authority, level,
                component_order, base_kind, rate_e8, effective_from,
                effective_to, rounding_policy, source
           FROM tax_rates WHERE org_id = $1 AND release_id = $2
          ORDER BY rule_id, component_order, id",
    )
    .bind(org_id)
    .bind(release_id)
    .fetch_all(&mut *conn)
    .await?)
}

pub async fn load_release_snapshot(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
) -> DbResult<TaxTableSnapshot> {
    let release = get_release(conn, org_id, release_id).await?;
    let rules = list_release_rules(conn, org_id, release_id).await?;
    let rates = list_release_rates(conn, org_id, release_id).await?;
    let mut out = Vec::with_capacity(rules.len());
    for r in rules {
        let comps: Vec<TaxRateComponent> = rates
            .iter()
            .filter(|x| x.rule_id == r.id)
            .map(|x| TaxRateComponent {
                authority: x.authority.clone(),
                level: x
                    .level
                    .parse::<TaxJurisdictionLevel>()
                    .unwrap_or(TaxJurisdictionLevel::Country),
                component_order: x.component_order,
                base_kind: x
                    .base_kind
                    .parse::<TaxBaseKind>()
                    .unwrap_or(TaxBaseKind::Net),
                rate_e8: x.rate_e8,
                effective_from: x.effective_from,
                effective_to: x.effective_to,
                rounding_policy: x
                    .rounding_policy
                    .parse::<TaxRoundingPolicy>()
                    .unwrap_or(TaxRoundingPolicy::PerLine),
            })
            .collect();
        out.push(TaxRule {
            id: r.id,
            jurisdiction: core_domain::tax::TaxJurisdiction {
                country: r.country,
                region: r.region,
                county: r.county,
                city: r.city,
                district: r.district,
            },
            customer_type: r
                .customer_type
                .parse::<CustomerType>()
                .unwrap_or(CustomerType::Any),
            requested_treatment: r
                .requested_treatment
                .and_then(|v| v.parse::<TaxTreatment>().ok()),
            treatment: r
                .treatment
                .parse::<TaxTreatment>()
                .unwrap_or(TaxTreatment::Standard),
            priority: r.priority,
            effective_from: r.effective_from,
            effective_to: r.effective_to,
            requires_cross_border: r.requires_cross_border,
            code_category: r.code_category,
            legal_mention: r.legal_mention,
            rates: comps,
        });
    }
    Ok(TaxTableSnapshot {
        release_id: Some(release.id),
        label: release.label,
        content_hash: release.content_hash.unwrap_or_default(),
        rules: out,
        operator_verify_required: release.operator_verify_required,
        source_notes: release.source_notes,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn create_draft_release(
    conn: &mut PgConnection,
    org_id: Uuid,
    created_by: Uuid,
    label: &str,
    source_notes: Option<&str>,
    starter_key: Option<&str>,
    copied_from: Option<Uuid>,
    snapshot: &TaxTableSnapshot,
) -> DbResult<TaxReleaseRow> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tax_table_releases
            (id, org_id, label, status, source_notes, starter_key,
             copied_from_release_id, operator_verify_required, created_by)
         VALUES ($1,$2,$3,'draft',$4,$5,$6,$7,$8)",
    )
    .bind(id)
    .bind(org_id)
    .bind(label)
    .bind(source_notes)
    .bind(starter_key)
    .bind(copied_from)
    .bind(snapshot.operator_verify_required)
    .bind(created_by)
    .execute(&mut *conn)
    .await?;
    write_release_children(conn, org_id, id, snapshot).await?;
    get_release(conn, org_id, id).await
}

pub async fn replace_draft_release(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
    label: &str,
    source_notes: Option<&str>,
    snapshot: &TaxTableSnapshot,
) -> DbResult<TaxReleaseRow> {
    let res = sqlx::query(
        "UPDATE tax_table_releases SET label = $3, source_notes = $4,
                operator_verify_required = $5, updated_at = now()
          WHERE org_id = $1 AND id = $2 AND status = 'draft'",
    )
    .bind(org_id)
    .bind(release_id)
    .bind(label)
    .bind(source_notes)
    .bind(snapshot.operator_verify_required)
    .execute(&mut *conn)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    sqlx::query("DELETE FROM tax_rules WHERE org_id = $1 AND release_id = $2")
        .bind(org_id)
        .bind(release_id)
        .execute(&mut *conn)
        .await?;
    write_release_children(conn, org_id, release_id, snapshot).await?;
    get_release(conn, org_id, release_id).await
}

async fn write_release_children(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
    snapshot: &TaxTableSnapshot,
) -> DbResult<()> {
    for rule in &snapshot.rules {
        // A copied or edited release owns fresh rule rows. Reusing the
        // snapshot's rule ids would collide with the source release (and with
        // another org copying the same starter release) on the global primary
        // key. The content hash is over rule content, not database ids.
        let rule_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO tax_rules
                (id, org_id, release_id, country, region, county, city, district,
                 customer_type, requested_treatment, treatment, priority,
                 effective_from, effective_to, requires_cross_border,
                 code_category, legal_mention, place_of_supply, source_notes)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)",
        )
        .bind(rule_id)
        .bind(org_id)
        .bind(release_id)
        .bind(rule.jurisdiction.country.to_ascii_uppercase())
        .bind(rule.jurisdiction.region.as_deref())
        .bind(rule.jurisdiction.county.as_deref())
        .bind(rule.jurisdiction.city.as_deref())
        .bind(rule.jurisdiction.district.as_deref())
        .bind(rule.customer_type.as_str())
        .bind(rule.requested_treatment.map(|t| t.as_str()))
        .bind(rule.treatment.as_str())
        .bind(rule.priority)
        .bind(rule.effective_from)
        .bind(rule.effective_to)
        .bind(rule.requires_cross_border)
        .bind(rule.code_category.as_deref())
        .bind(rule.legal_mention.as_deref())
        .bind(serde_json::json!({ "scope": "place_of_supply" }))
        .bind(snapshot.source_notes.as_deref())
        .execute(&mut *conn)
        .await?;
        for comp in &rule.rates {
            sqlx::query(
                "INSERT INTO tax_rates
                    (id, org_id, release_id, rule_id, authority, level,
                     component_order, base_kind, rate_e8, effective_from,
                     effective_to, rounding_policy, source)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
            )
            .bind(Uuid::now_v7())
            .bind(org_id)
            .bind(release_id)
            .bind(rule_id)
            .bind(&comp.authority)
            .bind(comp.level.as_str())
            .bind(comp.component_order)
            .bind(comp.base_kind.as_str())
            .bind(comp.rate_e8)
            .bind(comp.effective_from)
            .bind(comp.effective_to)
            .bind(comp.rounding_policy.as_str())
            .bind(snapshot.source_notes.as_deref())
            .execute(&mut *conn)
            .await?;
        }
    }
    Ok(())
}

/// Transaction-scoped org lock that serializes release selection changes
/// (activate and retire) so they cannot interleave under READ COMMITTED.
pub async fn lock_release_selection(conn: &mut PgConnection, org_id: Uuid) -> DbResult<()> {
    let key = format!("org.tax_release_selection:{org_id}");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 42))")
        .bind(key)
        .execute(conn)
        .await?;
    Ok(())
}

/// Locks a release row for update so publish validates and hashes the exact
/// rules it stores.
pub async fn lock_release(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<TaxReleaseRow> {
    sqlx::query_as(
        "SELECT id, org_id, label, status, published_at, content_hash,
                source_notes, starter_key, copied_from_release_id,
                operator_verify_required, created_by, created_at, updated_at
           FROM tax_table_releases WHERE org_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn publish_release(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
    content_hash: &str,
) -> DbResult<TaxReleaseRow> {
    sqlx::query_as(
        "UPDATE tax_table_releases
            SET status = 'published', published_at = now(), content_hash = $3,
                updated_at = now()
          WHERE org_id = $1 AND id = $2 AND status = 'draft'
          RETURNING id, org_id, label, status, published_at, content_hash,
                    source_notes, starter_key, copied_from_release_id,
                    operator_verify_required, created_by, created_at, updated_at",
    )
    .bind(org_id)
    .bind(release_id)
    .bind(content_hash)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn retire_release(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
) -> DbResult<TaxReleaseRow> {
    lock_release_selection(conn, org_id).await?;
    let selected: Option<(Option<Uuid>,)> =
        sqlx::query_as("SELECT selected_release_id FROM tax_org_settings WHERE org_id = $1")
            .bind(org_id)
            .fetch_optional(&mut *conn)
            .await?;
    if selected.and_then(|s| s.0) == Some(release_id) {
        return Err(DbError::Sql(sqlx::Error::Protocol(
            "selected tax release cannot be retired".into(),
        )));
    }
    sqlx::query_as(
        "UPDATE tax_table_releases SET status = 'retired', updated_at = now()
          WHERE org_id = $1 AND id = $2 AND status = 'published'
          RETURNING id, org_id, label, status, published_at, content_hash,
                    source_notes, starter_key, copied_from_release_id,
                    operator_verify_required, created_by, created_at, updated_at",
    )
    .bind(org_id)
    .bind(release_id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn get_org_settings(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> DbResult<Option<TaxOrgSettingsRow>> {
    Ok(sqlx::query_as(
        "SELECT org_id, selected_release_id, provider_key, updated_by, updated_at
           FROM tax_org_settings WHERE org_id = $1",
    )
    .bind(org_id)
    .fetch_optional(&mut *conn)
    .await?)
}

pub async fn activate_release(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
    actor: Uuid,
) -> DbResult<TaxOrgSettingsRow> {
    lock_release_selection(conn, org_id).await?;
    let release = get_release(conn, org_id, release_id).await?;
    if release.status != "published" {
        return Err(DbError::Sql(sqlx::Error::Protocol(
            "only a published tax release can be activated".into(),
        )));
    }
    sqlx::query_as(
        "INSERT INTO tax_org_settings (org_id, selected_release_id, provider_key, updated_by)
         VALUES ($1, $2, 'table', $3)
         ON CONFLICT (org_id) DO UPDATE SET
            selected_release_id = EXCLUDED.selected_release_id,
            updated_by = EXCLUDED.updated_by, updated_at = now()
         RETURNING org_id, selected_release_id, provider_key, updated_by, updated_at",
    )
    .bind(org_id)
    .bind(release_id)
    .bind(actor)
    .fetch_one(&mut *conn)
    .await
    .map_err(DbError::from)
}

/// Clears the selected release when it matches `release_id`. Idempotent when
/// another release (or none) is selected.
pub async fn deactivate_release(
    conn: &mut PgConnection,
    org_id: Uuid,
    release_id: Uuid,
) -> DbResult<Option<TaxOrgSettingsRow>> {
    lock_release_selection(conn, org_id).await?;
    let current = get_org_settings(conn, org_id).await?;
    if current.as_ref().and_then(|s| s.selected_release_id) != Some(release_id) {
        return Ok(current);
    }
    Ok(Some(
        sqlx::query_as(
            "UPDATE tax_org_settings
                SET selected_release_id = NULL, updated_at = now()
              WHERE org_id = $1 AND selected_release_id = $2
              RETURNING org_id, selected_release_id, provider_key, updated_by, updated_at",
        )
        .bind(org_id)
        .bind(release_id)
        .fetch_one(&mut *conn)
        .await?,
    ))
}

pub async fn ensure_default_tax_codes(
    conn: &mut PgConnection,
    org_id: Uuid,
    actor: Option<Uuid>,
) -> DbResult<(Uuid, Uuid)> {
    let mut standard: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM tax_codes WHERE org_id = $1 AND code = 'standard'")
            .bind(org_id)
            .fetch_optional(&mut *conn)
            .await?;
    let standard_id = match standard.take().map(|r| r.0) {
        Some(id) => id,
        None => {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO tax_codes (id, org_id, code, label, category, default_treatment,
                                         default_pricing_behavior, created_by)
                 VALUES ($1,$2,'standard','Standard-rated','services','standard','exclusive',$3)",
            )
            .bind(id)
            .bind(org_id)
            .bind(actor)
            .execute(&mut *conn)
            .await?;
            id
        }
    };
    let zero: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM tax_codes WHERE org_id = $1 AND code = 'zero'")
            .bind(org_id)
            .fetch_optional(&mut *conn)
            .await?;
    let zero_id = match zero.map(|r| r.0) {
        Some(id) => id,
        None => {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO tax_codes (id, org_id, code, label, category, default_treatment,
                                         default_pricing_behavior, created_by)
                 VALUES ($1,$2,'zero','Zero-rated / exempt','goods','zero','exclusive',$3)",
            )
            .bind(id)
            .bind(org_id)
            .bind(actor)
            .execute(&mut *conn)
            .await?;
            id
        }
    };
    Ok((standard_id, zero_id))
}

/// Load the selected org release for an assessment. Returns `None` when the
/// org has not activated a published release yet.
pub async fn selected_snapshot(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> DbResult<Option<TaxTableSnapshot>> {
    let settings = get_org_settings(conn, org_id).await?;
    let Some(release_id) = settings.and_then(|s| s.selected_release_id) else {
        return Ok(None);
    };
    let release = get_release(conn, org_id, release_id).await?;
    if release.status != "published" {
        return Ok(None);
    }
    Ok(Some(load_release_snapshot(conn, org_id, release_id).await?))
}

/// Build the domain assessment input from org-scoped rows. Called by the
/// calculate endpoint after loading client/exemptions and selected release.
pub async fn tax_assessment_facts(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Option<Uuid>,
) -> DbResult<(
    core_domain::tax::TaxSellerProfile,
    Option<core_domain::tax::TaxCustomerProfile>,
    Option<TaxTableSnapshot>,
)> {
    let org = get_org_tax_profile(conn, org_id).await?;
    let regs = list_registrations(conn, org_id).await?;
    let nexus = list_nexus(conn, org_id).await?;
    let seller = core_domain::tax::TaxSellerProfile {
        legal_name: org.legal_name,
        country: org.legal_country,
        region: org.legal_region,
        registrations: regs
            .into_iter()
            .map(|r| core_domain::tax::TaxRegistration {
                kind: r.kind,
                country: r.country,
                region: r.region,
                scheme: r.scheme,
                active: r.status == "active",
                effective_from: r.effective_from,
                effective_to: r.effective_to,
            })
            .collect(),
        nexus: nexus
            .into_iter()
            .map(|n| core_domain::tax::TaxNexus {
                kind: n.kind,
                country: n.country,
                region: n.region,
                active: true,
            })
            .collect(),
    };
    let customer = if let Some(client_id) = client_id {
        let profile = get_client_profile(conn, org_id, client_id).await?;
        let exemptions: Vec<core_domain::tax::TaxExemption> =
            list_exemptions(conn, org_id, Some(client_id))
                .await?
                .into_iter()
                .map(|e| core_domain::tax::TaxExemption {
                    id: e.id,
                    jurisdiction_country: e.jurisdiction_country,
                    jurisdiction_region: e.jurisdiction_region,
                    scope: e.scope,
                    exemption_type: e.exemption_type,
                    status: e.status,
                    issued_on: e.issued_on,
                    expires_on: e.expires_on,
                    voided: e.voided_at.is_some(),
                })
                .collect();
        match profile {
            Some(p) => Some(core_domain::tax::TaxCustomerProfile {
                legal_name: p.legal_name,
                country: p.country,
                region: p.region,
                postal_code: p.postal_code,
                is_business: p.tax_id_value.is_some(),
                tax_id: p.tax_id_normalized.or(p.tax_id_value),
                tax_id_type: p.tax_id_type,
                tax_id_valid: p.tax_id_validation_status.as_deref() == Some("valid"),
                exemptions,
            }),
            None if !exemptions.is_empty() => Some(core_domain::tax::TaxCustomerProfile {
                exemptions,
                ..Default::default()
            }),
            None => None,
        }
    } else {
        None
    };
    let snapshot = selected_snapshot(conn, org_id).await?;
    Ok((seller, customer, snapshot))
}

/// Used by the API calculate route to record a no-mutation preview response.
#[allow(dead_code)]
pub fn assessment_is_clean(assessment: &TaxAssessment) -> bool {
    assessment.status == core_domain::tax::TaxStatus::Final
}

/// Placeholder to keep the imported treatment type visible for downstream
/// modules that extend the table engine.
#[allow(dead_code)]
fn _treatment_is_supported(_t: TaxTreatment, _p: TaxPricingBehavior) {}

#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct TaxAttachmentRow {
    pub id: Uuid,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub storage_key: String,
}

pub async fn get_tax_attachment(
    conn: &mut PgConnection,
    org_id: Uuid,
    exemption_id: Uuid,
) -> DbResult<Option<TaxAttachmentRow>> {
    Ok(sqlx::query_as(
        "SELECT id, filename, content_type, size_bytes, sha256, storage_key
           FROM attachments
          WHERE org_id = $1 AND tax_exemption_id = $2",
    )
    .bind(org_id)
    .bind(exemption_id)
    .fetch_optional(&mut *conn)
    .await?)
}

#[allow(clippy::too_many_arguments)]
pub async fn insert_tax_attachment(
    conn: &mut PgConnection,
    org_id: Uuid,
    exemption_id: Uuid,
    actor: Uuid,
    filename: &str,
    content_type: &str,
    size_bytes: i64,
    sha256_hex: &str,
    storage_key: &str,
) -> DbResult<TaxAttachmentRow> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO attachments
            (id, org_id, kind, tax_exemption_id, filename, content_type,
             size_bytes, sha256, storage_key, uploaded_by_user_id)
         VALUES ($1,$2,'tax_exemption'::attachment_kind,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(id)
    .bind(org_id)
    .bind(exemption_id)
    .bind(filename)
    .bind(content_type)
    .bind(size_bytes)
    .bind(sha256_hex)
    .bind(storage_key)
    .bind(actor)
    .execute(&mut *conn)
    .await?;
    Ok(TaxAttachmentRow {
        id,
        filename: filename.to_string(),
        content_type: content_type.to_string(),
        size_bytes,
        sha256: sha256_hex.to_string(),
        storage_key: storage_key.to_string(),
    })
}
