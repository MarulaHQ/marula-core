//! Payroll export persistence (issue #526; migration 0281).
//!
//! Purpose: storage for payroll provider connections (sealed credentials
//! stay sealed here — this module never decrypts), worker and pay-code
//! mappings, the immutable export run ledger, and per-run file artifacts.
//! Every query is org-scoped and relies on the tables' RLS policies; callers
//! run inside an org-bound transaction (`set_org_and_user`).
//!
//! Query style: fixed statements use the `sqlx::query!` / `query_as!` /
//! `query_scalar!` macros backed by the committed `.sqlx/` cache. The few
//! runtime statements are limited to SQL assembled from a closed set of known
//! fragments: the shared `SELECT_CONNECTION` / `SELECT_RUN` projections with a
//! fixed predicate, the closed `list_runs` filter clauses, and dynamic tests.
//!
//! Non-purpose: no permission checks, no credential decryption, no provider
//! calls. Those belong to core-api.

use crate::{DbError, DbResult};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

// --- connections --------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PayrollConnectionRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub provider_key: String,
    /// Plugin surface entry key that owns this connection; `None` for built-ins.
    pub provider_entry_key: Option<String>,
    pub label: String,
    pub base_url: Option<String>,
    pub settings: Value,
    pub sealed_secrets: Option<Vec<u8>>,
    pub secret_version: i32,
    pub mapping_version: i32,
    pub status: String,
    pub status_detail: Option<String>,
    pub last_tested_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub worker_mapping_count: i64,
    pub pay_code_mapping_count: i64,
    pub run_count: i64,
}

const SELECT_CONNECTION: &str = "SELECT c.id, c.org_id, c.provider_key, c.provider_entry_key,
        c.label, c.base_url,
        c.settings, c.sealed_secrets, c.secret_version, c.mapping_version, c.status,
        c.status_detail, c.last_tested_at, c.created_by, c.created_at, c.updated_at,
        (SELECT count(*) FROM payroll_worker_mappings w
          WHERE w.org_id = c.org_id AND w.connection_id = c.id) AS worker_mapping_count,
        (SELECT count(*) FROM payroll_pay_code_mappings p
          WHERE p.org_id = c.org_id AND p.connection_id = c.id) AS pay_code_mapping_count,
        (SELECT count(*) FROM payroll_export_runs r
          WHERE r.org_id = c.org_id AND r.connection_id = c.id) AS run_count
   FROM payroll_provider_connections c";

fn row_to_connection(r: &sqlx::postgres::PgRow) -> DbResult<PayrollConnectionRow> {
    Ok(PayrollConnectionRow {
        id: r.try_get("id")?,
        org_id: r.try_get("org_id")?,
        provider_key: r.try_get("provider_key")?,
        provider_entry_key: r.try_get("provider_entry_key")?,
        label: r.try_get("label")?,
        base_url: r.try_get("base_url")?,
        settings: r.try_get("settings")?,
        sealed_secrets: r.try_get("sealed_secrets")?,
        secret_version: r.try_get("secret_version")?,
        mapping_version: r.try_get("mapping_version")?,
        status: r.try_get("status")?,
        status_detail: r.try_get("status_detail")?,
        last_tested_at: r.try_get("last_tested_at")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
        worker_mapping_count: r.try_get("worker_mapping_count")?,
        pay_code_mapping_count: r.try_get("pay_code_mapping_count")?,
        run_count: r.try_get("run_count")?,
    })
}

pub async fn list_connections(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
) -> DbResult<Vec<PayrollConnectionRow>> {
    // Runtime SQL: closed constant projection fragment with a fixed predicate.
    let rows = sqlx::query(&format!(
        "{SELECT_CONNECTION} WHERE c.org_id = $1 ORDER BY c.created_at, c.id"
    ))
    .bind(org_id)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(row_to_connection).collect()
}

pub async fn get_connection(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<PayrollConnectionRow> {
    // Runtime SQL: closed constant projection fragment with a fixed predicate.
    let row = sqlx::query(&format!(
        "{SELECT_CONNECTION} WHERE c.org_id = $1 AND c.id = $2"
    ))
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    row_to_connection(&row)
}

/// Lock the connection row in share mode so a concurrent mapping edit
/// (`bump_mapping_version`, which updates this row) cannot commit between
/// reading `mapping_version` and the mapping rows for one snapshot.
pub async fn lock_connection_for_mapping_snapshot(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<PayrollConnectionRow> {
    let locked = sqlx::query_scalar!(
        "SELECT id FROM payroll_provider_connections
          WHERE org_id = $1 AND id = $2
          FOR SHARE",
        org_id,
        id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    if locked.is_none() {
        return Err(DbError::NotFound);
    }
    get_connection(conn, org_id, id).await
}

pub async fn get_connection_by_provider(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    provider_key: &str,
) -> DbResult<Option<PayrollConnectionRow>> {
    // Runtime SQL: closed constant projection fragment with a fixed predicate.
    let row = sqlx::query(&format!(
        "{SELECT_CONNECTION} WHERE c.org_id = $1 AND c.provider_key = $2"
    ))
    .bind(org_id)
    .bind(provider_key)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(row_to_connection).transpose()
}

#[derive(Debug, Clone)]
pub struct NewPayrollConnection<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub provider_key: &'a str,
    pub provider_entry_key: Option<&'a str>,
    pub label: &'a str,
    pub base_url: Option<&'a str>,
    pub settings: &'a Value,
    pub sealed_secrets: Option<&'a [u8]>,
    pub created_by: Option<Uuid>,
}

pub async fn create_connection(
    conn: &mut sqlx::PgConnection,
    spec: &NewPayrollConnection<'_>,
) -> DbResult<PayrollConnectionRow> {
    // ON CONFLICT (org_id, provider_key) DO NOTHING so a racing create is a
    // typed conflict rather than a unique-violation leak.
    let inserted = sqlx::query_scalar!(
        "INSERT INTO payroll_provider_connections
             (id, org_id, provider_key, provider_entry_key, label, base_url, settings,
              sealed_secrets, secret_version, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8,
                 CASE WHEN $8::bytea IS NULL THEN 0 ELSE 1 END, $9)
         ON CONFLICT (org_id, provider_key) DO NOTHING
         RETURNING id",
        spec.id,
        spec.org_id,
        spec.provider_key,
        spec.provider_entry_key,
        spec.label,
        spec.base_url,
        spec.settings,
        spec.sealed_secrets,
        spec.created_by,
    )
    .fetch_optional(&mut *conn)
    .await?;
    let id = inserted.ok_or_else(|| {
        DbError::Conflict("this org already has a connection for that payroll provider".into())
    })?;
    get_connection(conn, spec.org_id, id).await
}

#[derive(Debug, Clone)]
pub struct PayrollConnectionUpdate<'a> {
    pub label: Option<&'a str>,
    pub base_url: Option<Option<&'a str>>,
    pub settings: Option<&'a Value>,
    /// `Some(bytes)` replaces the sealed credential document; `clear` removes it.
    pub sealed_secrets: Option<&'a [u8]>,
    pub clear_secrets: bool,
}

pub async fn update_connection(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
    spec: &PayrollConnectionUpdate<'_>,
) -> DbResult<PayrollConnectionRow> {
    let affected = sqlx::query!(
        "UPDATE payroll_provider_connections
            SET label = COALESCE($3, label),
                base_url = CASE WHEN $4 THEN $5 ELSE base_url END,
                settings = COALESCE($6, settings),
                sealed_secrets = CASE WHEN $7 THEN $8
                                      WHEN $9::boolean THEN NULL
                                      ELSE sealed_secrets END,
                secret_version = CASE WHEN $7 OR $9::boolean
                                      THEN secret_version + 1
                                      ELSE secret_version END,
                updated_at = now()
          WHERE org_id = $1 AND id = $2",
        org_id,
        id,
        spec.label,
        spec.base_url.is_some(),
        spec.base_url.flatten(),
        spec.settings,
        spec.sealed_secrets.is_some(),
        spec.sealed_secrets,
        spec.clear_secrets,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::NotFound);
    }
    get_connection(conn, org_id, id).await
}

pub async fn update_connection_status(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
    status: &str,
    status_detail: Option<&str>,
    tested_at: DateTime<Utc>,
) -> DbResult<PayrollConnectionRow> {
    let affected = sqlx::query!(
        "UPDATE payroll_provider_connections
            SET status = $3, status_detail = $4, last_tested_at = $5, updated_at = now()
          WHERE org_id = $1 AND id = $2",
        org_id,
        id,
        status,
        status_detail,
        tested_at,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::NotFound);
    }
    get_connection(conn, org_id, id).await
}

pub async fn delete_connection(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<()> {
    let run_count = sqlx::query_scalar!(
        "SELECT count(*) FROM payroll_export_runs WHERE org_id = $1 AND connection_id = $2",
        org_id,
        id,
    )
    .fetch_one(&mut *conn)
    .await?
    .unwrap_or(0);
    if run_count > 0 {
        return Err(DbError::Conflict(
            "this connection has payroll export history and cannot be deleted".into(),
        ));
    }
    let affected = sqlx::query!(
        "DELETE FROM payroll_provider_connections WHERE org_id = $1 AND id = $2",
        org_id,
        id,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

// --- mappings -----------------------------------------------------------------

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct WorkerMappingRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub user_id: Uuid,
    pub user_display_name: String,
    pub user_email: String,
    pub provider_worker_id: String,
    pub provider_display_name: Option<String>,
    pub provider_status: Option<String>,
    pub mapping_version: i32,
    pub updated_at: DateTime<Utc>,
}

pub async fn list_worker_mappings(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
    search: Option<&str>,
) -> DbResult<Vec<WorkerMappingRow>> {
    let search = search.map(str::trim).filter(|s| !s.is_empty());
    let rows = sqlx::query_as!(
        WorkerMappingRow,
        r#"SELECT m.id, m.org_id, m.connection_id, m.user_id,
                  u.display_name AS user_display_name, u.email AS user_email,
                  m.provider_worker_id, m.provider_display_name, m.provider_status,
                  m.mapping_version, m.updated_at
             FROM payroll_worker_mappings m
             JOIN users u ON u.id = m.user_id AND u.org_id = m.org_id
            WHERE m.org_id = $1 AND m.connection_id = $2
              AND ($3::text IS NULL
                   OR u.display_name ILIKE '%' || $3 || '%'
                   OR u.email ILIKE '%' || $3 || '%'
                   OR m.provider_worker_id ILIKE '%' || $3 || '%')
            ORDER BY u.display_name, u.email, m.user_id"#,
        org_id,
        connection_id,
        search,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows)
}

pub async fn get_worker_mapping(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
    user_id: Uuid,
) -> DbResult<WorkerMappingRow> {
    let row = sqlx::query_as!(
        WorkerMappingRow,
        r#"SELECT m.id, m.org_id, m.connection_id, m.user_id,
                  u.display_name AS user_display_name, u.email AS user_email,
                  m.provider_worker_id, m.provider_display_name, m.provider_status,
                  m.mapping_version, m.updated_at
             FROM payroll_worker_mappings m
             JOIN users u ON u.id = m.user_id AND u.org_id = m.org_id
            WHERE m.org_id = $1 AND m.connection_id = $2 AND m.user_id = $3"#,
        org_id,
        connection_id,
        user_id,
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    Ok(row)
}

#[derive(Debug, Clone)]
pub struct WorkerMappingUpsert<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub user_id: Uuid,
    pub provider_worker_id: &'a str,
    pub provider_display_name: Option<&'a str>,
    pub provider_status: Option<&'a str>,
    pub mapping_version: i32,
    pub created_by: Option<Uuid>,
}

pub async fn upsert_worker_mapping(
    conn: &mut sqlx::PgConnection,
    spec: &WorkerMappingUpsert<'_>,
) -> DbResult<WorkerMappingRow> {
    sqlx::query!(
        "INSERT INTO payroll_worker_mappings
             (id, org_id, connection_id, user_id, provider_worker_id,
              provider_display_name, provider_status, mapping_version, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (org_id, connection_id, user_id) DO UPDATE
            SET provider_worker_id = EXCLUDED.provider_worker_id,
                provider_display_name = EXCLUDED.provider_display_name,
                provider_status = EXCLUDED.provider_status,
                mapping_version = EXCLUDED.mapping_version,
                updated_at = now()",
        spec.id,
        spec.org_id,
        spec.connection_id,
        spec.user_id,
        spec.provider_worker_id,
        spec.provider_display_name,
        spec.provider_status,
        spec.mapping_version,
        spec.created_by,
    )
    .execute(&mut *conn)
    .await?;
    get_worker_mapping(conn, spec.org_id, spec.connection_id, spec.user_id).await
}

pub async fn delete_worker_mapping(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
    user_id: Uuid,
) -> DbResult<()> {
    let affected = sqlx::query!(
        "DELETE FROM payroll_worker_mappings
          WHERE org_id = $1 AND connection_id = $2 AND user_id = $3",
        org_id,
        connection_id,
        user_id,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PayCodeMappingRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub source_key: String,
    pub provider_pay_code: String,
    pub provider_label: Option<String>,
    pub mapping_version: i32,
    pub updated_at: DateTime<Utc>,
}

pub async fn list_pay_code_mappings(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
) -> DbResult<Vec<PayCodeMappingRow>> {
    let rows = sqlx::query_as!(
        PayCodeMappingRow,
        "SELECT id, org_id, connection_id, source_key, provider_pay_code,
                provider_label, mapping_version, updated_at
           FROM payroll_pay_code_mappings
          WHERE org_id = $1 AND connection_id = $2
          ORDER BY source_key",
        org_id,
        connection_id,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows)
}

#[derive(Debug, Clone)]
pub struct PayCodeMappingUpsert<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub source_key: &'a str,
    pub provider_pay_code: &'a str,
    pub provider_label: Option<&'a str>,
    pub mapping_version: i32,
    pub created_by: Option<Uuid>,
}

pub async fn upsert_pay_code_mapping(
    conn: &mut sqlx::PgConnection,
    spec: &PayCodeMappingUpsert<'_>,
) -> DbResult<PayCodeMappingRow> {
    let row = sqlx::query_as!(
        PayCodeMappingRow,
        "INSERT INTO payroll_pay_code_mappings
             (id, org_id, connection_id, source_key, provider_pay_code,
              provider_label, mapping_version, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (org_id, connection_id, source_key) DO UPDATE
            SET provider_pay_code = EXCLUDED.provider_pay_code,
                provider_label = EXCLUDED.provider_label,
                mapping_version = EXCLUDED.mapping_version,
                updated_at = now()
         RETURNING id, org_id, connection_id, source_key, provider_pay_code,
                   provider_label, mapping_version, updated_at",
        spec.id,
        spec.org_id,
        spec.connection_id,
        spec.source_key,
        spec.provider_pay_code,
        spec.provider_label,
        spec.mapping_version,
        spec.created_by,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(row)
}

pub async fn delete_pay_code_mapping(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
    source_key: &str,
) -> DbResult<()> {
    let affected = sqlx::query!(
        "DELETE FROM payroll_pay_code_mappings
          WHERE org_id = $1 AND connection_id = $2 AND source_key = $3",
        org_id,
        connection_id,
        source_key,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

pub async fn bump_mapping_version(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
) -> DbResult<i32> {
    let version = sqlx::query_scalar!(
        "UPDATE payroll_provider_connections
            SET mapping_version = mapping_version + 1, updated_at = now()
          WHERE org_id = $1 AND id = $2
          RETURNING mapping_version",
        org_id,
        connection_id,
    )
    .fetch_optional(&mut *conn)
    .await?;
    version.ok_or(DbError::NotFound)
}

/// Whether the user is a member of the org, active or deactivated.
pub async fn user_in_org(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    user_id: Uuid,
) -> DbResult<bool> {
    let exists = sqlx::query_scalar!(
        "SELECT EXISTS (
             SELECT 1 FROM users WHERE org_id = $1 AND id = $2
         )",
        org_id,
        user_id,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(exists.unwrap_or(false))
}

/// Staff users eligible for the mapping surface: active members plus
/// deactivated members who still have approved time to export, so a final
/// period can be mapped without reactivating the account.
pub async fn list_mappable_staff(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
) -> DbResult<Vec<(Uuid, String, String)>> {
    let rows = sqlx::query!(
        "SELECT u.id, u.display_name, u.email FROM users u
          WHERE u.org_id = $1
            AND (u.is_active OR EXISTS (
                  SELECT 1 FROM time_entries e
                   WHERE e.org_id = u.org_id AND e.user_id = u.id
                     AND e.approval_status = 'approved'
                ))
          ORDER BY u.display_name, u.email, u.id",
        org_id,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.id, r.display_name, r.email))
        .collect())
}

/// Org time categories (slug, label, retired), for the mapping surface.
pub async fn list_time_category_keys(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
) -> DbResult<Vec<(String, String, bool)>> {
    let rows = sqlx::query!(
        "SELECT slug, label, retired FROM time_categories
          WHERE org_id = $1
          ORDER BY position, slug",
        org_id,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.slug, r.label, r.retired))
        .collect())
}

/// Distinct work-type keys still present on approved entries, including
/// retired category slugs and uncatalogued historical free text.
pub async fn list_approved_work_types(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
) -> DbResult<Vec<String>> {
    let rows = sqlx::query_scalar!(
        r#"SELECT DISTINCT btrim(work_type) AS "work_type!"
             FROM time_entries
            WHERE org_id = $1 AND approval_status = 'approved'
              AND work_type IS NOT NULL AND btrim(work_type) <> ''
            ORDER BY 1"#,
        org_id,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows)
}

/// Load every time entry whose `started_at` falls in the half-open UTC
/// window, with the worker and category facts the dataset needs. Draft,
/// submitted and rejected entries are included here — the pure domain layer
/// filters and counts them — so the excluded counts are honest.
pub async fn load_entry_inputs(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    start_utc: DateTime<Utc>,
    end_utc: DateTime<Utc>,
) -> DbResult<Vec<core_payroll::SourceTimeEntry>> {
    let rows = sqlx::query!(
        r#"SELECT e.id, e.user_id, u.display_name, u.email, e.started_at, e.ended_at,
                  e.minutes, e.billable, e.approval_status, e.work_type, e.notes,
                  t.number AS "ticket_reference?",
                  tc.slug AS "category_slug?", tc.label AS "category_label?"
             FROM time_entries e
             JOIN users u ON u.id = e.user_id AND u.org_id = e.org_id
             LEFT JOIN tickets t ON t.id = e.ticket_id AND t.org_id = e.org_id
             LEFT JOIN time_categories tc
               ON tc.org_id = e.org_id AND tc.slug = e.work_type
            WHERE e.org_id = $1 AND e.started_at >= $2 AND e.started_at < $3
            ORDER BY e.started_at, e.id"#,
        org_id,
        start_utc,
        end_utc,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| core_payroll::SourceTimeEntry {
            entry_id: r.id,
            worker_id: r.user_id,
            display_name: r.display_name,
            email: r.email,
            employee_status: None,
            started_at: r.started_at,
            ended_at: r.ended_at,
            minutes: i64::from(r.minutes),
            billable: r.billable,
            approval_status: r.approval_status,
            work_type: r.work_type,
            time_category_slug: r.category_slug,
            time_category_label: r.category_label,
            notes: r.notes,
            reference: r.ticket_reference,
        })
        .collect())
}

// --- runs ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PayrollRunRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub connection_label: String,
    pub provider_key: String,
    pub period_from: NaiveDate,
    pub period_to: NaiveDate,
    pub timezone: String,
    pub status: String,
    pub run_version: i32,
    pub retry_of_run_id: Option<Uuid>,
    pub previous_run_id: Option<Uuid>,
    pub dataset_snapshot: Value,
    pub mapping_snapshot: Value,
    pub mapping_version: i32,
    pub total_minutes: i64,
    pub total_entries: i32,
    pub total_workers: i32,
    pub content_hash: Option<String>,
    pub artifact_filename: Option<String>,
    pub provider_reference: Option<String>,
    pub refusal: Option<Value>,
    pub diff: Option<Value>,
    pub error_code: Option<String>,
    pub error_detail: Option<String>,
    pub submission_uncertain: bool,
    pub submitted_by: Option<Uuid>,
    pub submitted_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const SELECT_RUN: &str = "SELECT r.id, r.org_id, r.connection_id, c.label AS connection_label,
        r.provider_key, r.period_from, r.period_to, r.timezone, r.status, r.run_version,
        r.retry_of_run_id, r.previous_run_id, r.dataset_snapshot, r.mapping_snapshot,
        r.mapping_version, r.total_minutes, r.total_entries, r.total_workers,
        r.content_hash, r.artifact_filename, r.provider_reference, r.refusal, r.diff,
        r.error_code, r.error_detail, r.submission_uncertain, r.submitted_by,
        r.submitted_at, r.created_by, r.created_at, r.updated_at
   FROM payroll_export_runs r
   JOIN payroll_provider_connections c
     ON c.id = r.connection_id AND c.org_id = r.org_id";

fn row_to_run(r: &sqlx::postgres::PgRow) -> DbResult<PayrollRunRow> {
    Ok(PayrollRunRow {
        id: r.try_get("id")?,
        org_id: r.try_get("org_id")?,
        connection_id: r.try_get("connection_id")?,
        connection_label: r.try_get("connection_label")?,
        provider_key: r.try_get("provider_key")?,
        period_from: r.try_get("period_from")?,
        period_to: r.try_get("period_to")?,
        timezone: r.try_get("timezone")?,
        status: r.try_get("status")?,
        run_version: r.try_get("run_version")?,
        retry_of_run_id: r.try_get("retry_of_run_id")?,
        previous_run_id: r.try_get("previous_run_id")?,
        dataset_snapshot: r.try_get("dataset_snapshot")?,
        mapping_snapshot: r.try_get("mapping_snapshot")?,
        mapping_version: r.try_get("mapping_version")?,
        total_minutes: r.try_get("total_minutes")?,
        total_entries: r.try_get("total_entries")?,
        total_workers: r.try_get("total_workers")?,
        content_hash: r.try_get("content_hash")?,
        artifact_filename: r.try_get("artifact_filename")?,
        provider_reference: r.try_get("provider_reference")?,
        refusal: r.try_get("refusal")?,
        diff: r.try_get("diff")?,
        error_code: r.try_get("error_code")?,
        error_detail: r.try_get("error_detail")?,
        submission_uncertain: r.try_get("submission_uncertain")?,
        submitted_by: r.try_get("submitted_by")?,
        submitted_at: r.try_get("submitted_at")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

pub async fn get_run(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<PayrollRunRow> {
    // Runtime SQL: closed constant projection fragment with a fixed predicate.
    let row = sqlx::query(&format!("{SELECT_RUN} WHERE r.org_id = $1 AND r.id = $2"))
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)?;
    row_to_run(&row)
}

/// Lock one export run for the rest of the transaction. Submission phase one
/// and phase two both take this lock before touching attempts, so a new
/// reservation cannot slip between the unresolved-attempt check and a
/// terminal update.
pub async fn lock_run(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<PayrollRunRow> {
    // Runtime SQL: closed constant projection fragment with a fixed predicate.
    let row = sqlx::query(&format!(
        "{SELECT_RUN} WHERE r.org_id = $1 AND r.id = $2 FOR UPDATE OF r"
    ))
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    row_to_run(&row)
}

/// The latest run for the same connection + period, used to compute the
/// re-export diff and to order `run_version`.
pub async fn latest_run_for_period(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
    period_from: NaiveDate,
    period_to: NaiveDate,
    timezone: &str,
) -> DbResult<Option<PayrollRunRow>> {
    // Runtime SQL: closed constant projection fragment with a fixed predicate.
    let row = sqlx::query(&format!(
        "{SELECT_RUN}
         WHERE r.org_id = $1 AND r.connection_id = $2
           AND r.period_from = $3 AND r.period_to = $4 AND r.timezone = $5
         ORDER BY r.run_version DESC, r.created_at DESC
         LIMIT 1"
    ))
    .bind(org_id)
    .bind(connection_id)
    .bind(period_from)
    .bind(period_to)
    .bind(timezone)
    .fetch_optional(&mut *conn)
    .await?;
    row.as_ref().map(row_to_run).transpose()
}

#[derive(Debug, Clone)]
pub struct NewPayrollRun<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub provider_key: &'a str,
    pub period_from: NaiveDate,
    pub period_to: NaiveDate,
    pub timezone: &'a str,
    pub status: &'a str,
    pub run_version: i32,
    pub retry_of_run_id: Option<Uuid>,
    pub previous_run_id: Option<Uuid>,
    pub dataset_snapshot: &'a Value,
    pub mapping_snapshot: &'a Value,
    pub mapping_version: i32,
    pub total_minutes: i64,
    pub total_entries: i32,
    pub total_workers: i32,
    pub content_hash: Option<&'a str>,
    pub artifact_filename: Option<&'a str>,
    pub refusal: Option<&'a Value>,
    pub diff: Option<&'a Value>,
    pub error_code: Option<&'a str>,
    pub error_detail: Option<&'a str>,
    pub created_by: Option<Uuid>,
}

pub async fn insert_run(
    conn: &mut sqlx::PgConnection,
    spec: &NewPayrollRun<'_>,
) -> DbResult<PayrollRunRow> {
    sqlx::query!(
        "INSERT INTO payroll_export_runs
             (id, org_id, connection_id, provider_key, period_from, period_to, timezone,
              status, run_version, retry_of_run_id, previous_run_id, dataset_snapshot,
              mapping_snapshot, mapping_version, total_minutes, total_entries, total_workers,
              content_hash, artifact_filename, refusal, diff, error_code, error_detail, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17,
                 $18, $19, $20, $21, $22, $23, $24)",
        spec.id,
        spec.org_id,
        spec.connection_id,
        spec.provider_key,
        spec.period_from,
        spec.period_to,
        spec.timezone,
        spec.status,
        spec.run_version,
        spec.retry_of_run_id,
        spec.previous_run_id,
        spec.dataset_snapshot,
        spec.mapping_snapshot,
        spec.mapping_version,
        spec.total_minutes,
        spec.total_entries,
        spec.total_workers,
        spec.content_hash,
        spec.artifact_filename,
        spec.refusal,
        spec.diff,
        spec.error_code,
        spec.error_detail,
        spec.created_by,
    )
    .execute(&mut *conn)
    .await?;
    get_run(conn, spec.org_id, spec.id).await
}

#[derive(Debug, Clone)]
pub struct RunFilters {
    pub connection_id: Option<Uuid>,
    pub status: Option<String>,
    pub period_from: Option<NaiveDate>,
    pub period_to: Option<NaiveDate>,
    pub limit: i64,
    pub offset: i64,
}

/// Paged, filterable run history. The WHERE clause is assembled from a
/// closed set of predicates (each with a static SQL fragment and one bind),
/// which is why this is a runtime query.
pub async fn list_runs(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    filters: &RunFilters,
) -> DbResult<(Vec<PayrollRunRow>, i64)> {
    let mut clauses: Vec<String> = vec!["r.org_id = $1".to_string()];
    let mut next = 2;
    if filters.connection_id.is_some() {
        clauses.push(format!("r.connection_id = ${next}"));
        next += 1;
    }
    if filters.status.is_some() {
        clauses.push(format!("r.status = ${next}"));
        next += 1;
    }
    if filters.period_from.is_some() {
        clauses.push(format!("r.period_from = ${next}"));
        next += 1;
    }
    if filters.period_to.is_some() {
        clauses.push(format!("r.period_to = ${next}"));
        next += 1;
    }
    let where_sql = clauses.join(" AND ");

    // Runtime SQL: WHERE clauses are assembled from a closed set of known
    // predicate fragments (each with one bind), documented on `list_runs`.
    let count_sql =
        format!("SELECT count(*) AS total FROM payroll_export_runs r WHERE {where_sql}");
    let mut count_query = sqlx::query(&count_sql).bind(org_id);
    if let Some(connection_id) = filters.connection_id {
        count_query = count_query.bind(connection_id);
    }
    if let Some(status) = filters.status.as_deref() {
        count_query = count_query.bind(status);
    }
    if let Some(period_from) = filters.period_from {
        count_query = count_query.bind(period_from);
    }
    if let Some(period_to) = filters.period_to {
        count_query = count_query.bind(period_to);
    }
    let count_row = count_query.fetch_one(&mut *conn).await?;
    let total: i64 = count_row.try_get("total")?;

    let limit_idx = next;
    let offset_idx = next + 1;
    let select_sql = format!(
        "{SELECT_RUN} WHERE {where_sql}
         ORDER BY r.created_at DESC, r.id DESC
         LIMIT ${limit_idx} OFFSET ${offset_idx}"
    );
    let mut select_query = sqlx::query(&select_sql).bind(org_id);
    if let Some(connection_id) = filters.connection_id {
        select_query = select_query.bind(connection_id);
    }
    if let Some(status) = filters.status.as_deref() {
        select_query = select_query.bind(status);
    }
    if let Some(period_from) = filters.period_from {
        select_query = select_query.bind(period_from);
    }
    if let Some(period_to) = filters.period_to {
        select_query = select_query.bind(period_to);
    }
    let rows = select_query
        .bind(filters.limit)
        .bind(filters.offset)
        .fetch_all(&mut *conn)
        .await?;
    let runs = rows.iter().map(row_to_run).collect::<DbResult<Vec<_>>>()?;
    Ok((runs, total))
}

pub async fn mark_run_submitted(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    submitted_by: Option<Uuid>,
) -> DbResult<PayrollRunRow> {
    let affected = sqlx::query!(
        "UPDATE payroll_export_runs r
            SET status = 'submitted', submitted_by = $3, submitted_at = now(),
                error_code = CASE WHEN r.submission_uncertain OR EXISTS (
                    SELECT 1 FROM payroll_export_submission_attempts a
                     WHERE a.org_id = r.org_id AND a.run_id = r.id
                       AND a.state = 'uncertain'
                ) THEN r.error_code ELSE NULL END,
                error_detail = CASE WHEN r.submission_uncertain OR EXISTS (
                    SELECT 1 FROM payroll_export_submission_attempts a
                     WHERE a.org_id = r.org_id AND a.run_id = r.id
                       AND a.state = 'uncertain'
                ) THEN r.error_detail ELSE NULL END,
                updated_at = now()
          WHERE r.org_id = $1 AND r.id = $2 AND r.status IN ('ready', 'submitted')",
        org_id,
        run_id,
        submitted_by,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::Conflict(
            "only a ready payroll export can be submitted".into(),
        ));
    }
    get_run(conn, org_id, run_id).await
}

pub async fn mark_run_succeeded(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    provider_reference: &str,
) -> DbResult<PayrollRunRow> {
    let affected = sqlx::query!(
        "UPDATE payroll_export_runs
            SET status = 'succeeded', provider_reference = $3, error_code = NULL,
                error_detail = NULL, submission_uncertain = false, updated_at = now()
          WHERE org_id = $1 AND id = $2 AND status IN ('submitted', 'failed', 'ready')",
        org_id,
        run_id,
        provider_reference,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::Conflict(
            "this payroll export is already in a state that cannot succeed".into(),
        ));
    }
    get_run(conn, org_id, run_id).await
}

/// Record a submission whose acceptance is unknown (timeout, network drop or
/// provider-unavailable response). The run stays `submitted` with the error
/// recorded so an explicit resend reuses the same run id idempotency key.
pub async fn mark_run_submission_uncertain(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    error_code: &str,
    error_detail: Option<&str>,
) -> DbResult<PayrollRunRow> {
    let affected = sqlx::query!(
        "UPDATE payroll_export_runs
            SET status = 'submitted', error_code = $3, error_detail = $4,
                submission_uncertain = true, updated_at = now()
          WHERE org_id = $1 AND id = $2 AND status IN ('submitted', 'ready')",
        org_id,
        run_id,
        error_code,
        error_detail,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::Conflict(
            "this payroll export is already in a state that cannot be marked uncertain".into(),
        ));
    }
    get_run(conn, org_id, run_id).await
}

/// Preserve an unknown acceptance outcome recorded before a crash or an
/// expired lease. Unlike [`mark_run_submission_uncertain`], an error already
/// stored on the run is kept so recovery does not erase the first failure.
pub async fn mark_run_submission_outcome_unknown(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    error_code: &str,
    error_detail: Option<&str>,
) -> DbResult<PayrollRunRow> {
    let affected = sqlx::query!(
        "UPDATE payroll_export_runs
            SET status = 'submitted',
                error_code = COALESCE(error_code, $3),
                error_detail = COALESCE(error_detail, $4),
                submission_uncertain = true,
                updated_at = now()
          WHERE org_id = $1 AND id = $2 AND status IN ('submitted', 'ready')",
        org_id,
        run_id,
        error_code,
        error_detail,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::Conflict(
            "this payroll export is already in a state that cannot be marked uncertain".into(),
        ));
    }
    get_run(conn, org_id, run_id).await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SubmissionAttemptRow {
    pub id: Uuid,
    pub run_id: Uuid,
    pub request_key: Option<String>,
    pub request_hash: String,
    pub reserved_seq: Option<i64>,
    pub state: String,
    pub lease_active: bool,
}

/// Claim the request key for a submit attempt, or load the existing attempt so
/// the same key and body can resume after an uncertain outcome.
pub async fn reserve_or_resume_submission_attempt(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    attempt_id: Uuid,
    request_key: Option<&str>,
    request_hash: &str,
) -> DbResult<(SubmissionAttemptRow, bool)> {
    let inserted = sqlx::query_as!(
        SubmissionAttemptRow,
        r#"INSERT INTO payroll_export_submission_attempts
               (id, org_id, run_id, request_key, request_hash, state, lease_expires_at)
           VALUES ($1, $2, $3, $4, $5, 'pending', now() + interval '5 minutes')
           ON CONFLICT (org_id, request_key) DO NOTHING
           RETURNING id, run_id, request_key, request_hash, reserved_seq, state,
                     (lease_expires_at IS NOT NULL AND lease_expires_at > now())
                       AS "lease_active!""#,
        attempt_id,
        org_id,
        run_id,
        request_key,
        request_hash,
    )
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = inserted {
        return Ok((row, true));
    }
    let existing = sqlx::query_as!(
        SubmissionAttemptRow,
        r#"SELECT id, run_id, request_key, request_hash, reserved_seq, state,
                  (lease_expires_at IS NOT NULL AND lease_expires_at > now())
                    AS "lease_active!"
           FROM payroll_export_submission_attempts
          WHERE org_id = $1 AND request_key = $2
          FOR UPDATE"#,
        org_id,
        request_key,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok((existing, false))
}

pub async fn set_submission_attempt_reserved_seq(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    attempt_id: Uuid,
    reserved_seq: i64,
) -> DbResult<()> {
    let affected = sqlx::query!(
        r#"UPDATE payroll_export_submission_attempts
              SET reserved_seq = $3, updated_at = now()
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        attempt_id,
        reserved_seq,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

pub async fn set_submission_attempt_state(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    attempt_id: Uuid,
    state: &str,
    error_code: Option<&str>,
    error_detail: Option<&str>,
) -> DbResult<()> {
    let affected = sqlx::query!(
        r#"UPDATE payroll_export_submission_attempts
              SET state = $3, error_code = $4, error_detail = $5,
                  lease_expires_at = CASE WHEN $3 = 'pending'
                    THEN now() + interval '5 minutes' ELSE NULL END,
                  updated_at = now()
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        attempt_id,
        state,
        error_code,
        error_detail,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

/// Whether another attempt on the run is still pending or acceptance-unknown.
pub async fn run_has_other_unresolved_submission_attempt(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    exclude_attempt_id: Uuid,
) -> DbResult<bool> {
    let exists = sqlx::query_scalar!(
        r#"SELECT EXISTS (
             SELECT 1 FROM payroll_export_submission_attempts
              WHERE org_id = $1 AND run_id = $2 AND id <> $3
                AND state IN ('pending', 'uncertain')
           )"#,
        org_id,
        run_id,
        exclude_attempt_id,
    )
    .fetch_one(&mut *conn)
    .await?
    .unwrap_or(false);
    Ok(exists)
}

/// Whether the run has any attempt still pending or acceptance-unknown.
pub async fn run_has_unresolved_submission_attempt(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
) -> DbResult<bool> {
    let exists = sqlx::query_scalar!(
        r#"SELECT EXISTS (
             SELECT 1 FROM payroll_export_submission_attempts
              WHERE org_id = $1 AND run_id = $2
                AND state IN ('pending', 'uncertain')
           )"#,
        org_id,
        run_id,
    )
    .fetch_one(&mut *conn)
    .await?
    .unwrap_or(false);
    Ok(exists)
}

pub async fn mark_run_failed(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    error_code: &str,
    error_detail: Option<&str>,
) -> DbResult<PayrollRunRow> {
    let affected = sqlx::query!(
        "UPDATE payroll_export_runs
            SET status = 'failed', error_code = $3, error_detail = $4,
                submission_uncertain = false, updated_at = now()
          WHERE org_id = $1 AND id = $2 AND status IN ('submitted', 'ready', 'failed')
            AND NOT submission_uncertain",
        org_id,
        run_id,
        error_code,
        error_detail,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if affected == 0 {
        return Err(DbError::Conflict(
            "this payroll export is already in a state that cannot fail".into(),
        ));
    }
    get_run(conn, org_id, run_id).await
}

// --- artifacts ----------------------------------------------------------------

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PayrollArtifactRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub run_id: Uuid,
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub created_at: DateTime<Utc>,
}

pub async fn insert_artifact(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    filename: &str,
    content_type: &str,
    bytes: &[u8],
    sha256: &str,
) -> DbResult<()> {
    sqlx::query!(
        "INSERT INTO payroll_export_artifacts
             (id, org_id, run_id, filename, content_type, bytes, sha256)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (run_id) DO NOTHING",
        Uuid::now_v7(),
        org_id,
        run_id,
        filename,
        content_type,
        bytes,
        sha256,
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn get_artifact(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    run_id: Uuid,
) -> DbResult<PayrollArtifactRow> {
    let row = sqlx::query_as!(
        PayrollArtifactRow,
        "SELECT id, org_id, run_id, filename, content_type, bytes, sha256, created_at
           FROM payroll_export_artifacts
          WHERE org_id = $1 AND run_id = $2",
        org_id,
        run_id,
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    Ok(row)
}
