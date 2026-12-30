//! BI export connections (#424).
//!
//! Purpose: persistence for org-configured BI pull connections. Each row
//! points at a scoped API key (`credential_key_id`); raw key material is
//! never stored here. Non-secret target settings live in `config`, and the
//! last test result is recorded for the admin surface without leaking any
//! credential material.

use crate::{DbError, DbResult};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct BiConnectionRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub label: String,
    pub target_kind: String,
    pub config: Value,
    pub enabled: bool,
    pub credential_scopes: Vec<String>,
    pub credential_key_id: Option<Uuid>,
    pub credential_prefix: Option<String>,
    pub credential_revoked_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_tested_at: Option<DateTime<Utc>>,
    pub last_test_ok: Option<bool>,
    pub last_test_detail: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct NewBiConnection {
    pub id: Uuid,
    pub org_id: Uuid,
    pub label: String,
    pub target_kind: String,
    pub config: Value,
    pub enabled: bool,
    pub credential_scopes: Vec<String>,
    pub credential_key_id: Uuid,
    pub created_by: Uuid,
}

const SELECT_COLS: &str = r#"SELECT c.id, c.org_id, c.label, c.target_kind, c.config, c.enabled,
       c.credential_scopes, c.credential_key_id, k.prefix AS credential_prefix,
       k.revoked_at AS credential_revoked_at, c.created_by, c.created_at,
       c.updated_at, c.last_tested_at, c.last_test_ok, c.last_test_detail"#;

const SELECT_FROM: &str = r#"FROM bi_connections c
LEFT JOIN api_keys k ON k.id = c.credential_key_id AND k.org_id = c.org_id"#;

fn scopes_from_value(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn row_from(row: sqlx::postgres::PgRow) -> BiConnectionRow {
    let scopes: Value = row.get("credential_scopes");
    BiConnectionRow {
        id: row.get("id"),
        org_id: row.get("org_id"),
        label: row.get("label"),
        target_kind: row.get("target_kind"),
        config: row.get("config"),
        enabled: row.get("enabled"),
        credential_scopes: scopes_from_value(&scopes),
        credential_key_id: row.get("credential_key_id"),
        credential_prefix: row.get("credential_prefix"),
        credential_revoked_at: row.get("credential_revoked_at"),
        created_by: row.get("created_by"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
        last_tested_at: row.get("last_tested_at"),
        last_test_ok: row.get("last_test_ok"),
        last_test_detail: row.get("last_test_detail"),
    }
}

pub async fn insert(conn: &mut PgConnection, new: &NewBiConnection) -> DbResult<BiConnectionRow> {
    let scopes =
        serde_json::to_value(&new.credential_scopes).unwrap_or_else(|_| Value::Array(Vec::new()));
    let sql = format!(
        r#"WITH inserted AS (
             INSERT INTO bi_connections
               (id, org_id, label, target_kind, config, enabled,
                credential_scopes, credential_key_id, created_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             RETURNING *
           )
           {SELECT_COLS} FROM inserted c
           LEFT JOIN api_keys k ON k.id = c.credential_key_id AND k.org_id = c.org_id"#
    );
    let row = sqlx::query(&sql)
        .bind(new.id)
        .bind(new.org_id)
        .bind(&new.label)
        .bind(&new.target_kind)
        .bind(&new.config)
        .bind(new.enabled)
        .bind(&scopes)
        .bind(new.credential_key_id)
        .bind(new.created_by)
        .fetch_one(conn)
        .await?;
    Ok(row_from(row))
}

pub async fn list(conn: &mut PgConnection, org_id: Uuid) -> DbResult<Vec<BiConnectionRow>> {
    let sql = format!(
        "{SELECT_COLS} {SELECT_FROM} WHERE c.org_id = $1 ORDER BY c.created_at DESC, c.id DESC"
    );
    let rows = sqlx::query(&sql).bind(org_id).fetch_all(conn).await?;
    Ok(rows.into_iter().map(row_from).collect())
}

pub async fn get(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<BiConnectionRow> {
    let sql = format!("{SELECT_COLS} {SELECT_FROM} WHERE c.org_id = $1 AND c.id = $2");
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(conn)
        .await?
        .ok_or(DbError::NotFound)?;
    Ok(row_from(row))
}

/// Locks the connection row for the rest of the transaction, then returns the
/// latest committed view of it. Credential rotation and deletion use this so
/// concurrent mutations read the key id the previous writer installed instead
/// of revoking a stale one and leaving the newer key live.
pub async fn get_for_update(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<BiConnectionRow> {
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM bi_connections WHERE org_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(org_id)
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    if locked.is_none() {
        return Err(DbError::NotFound);
    }
    get(conn, org_id, id).await
}

/// True when this API key belongs to a BI connection that is disabled.
pub async fn credential_disabled(
    conn: &mut PgConnection,
    org_id: Uuid,
    key_id: Uuid,
) -> DbResult<bool> {
    let disabled: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM bi_connections WHERE org_id = $1 AND credential_key_id = $2 AND NOT enabled)",
    )
    .bind(org_id)
    .bind(key_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(disabled)
}

pub async fn update(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    label: Option<&str>,
    config: Option<&Value>,
    enabled: Option<bool>,
) -> DbResult<BiConnectionRow> {
    let sql = format!(
        r#"WITH updated AS (
             UPDATE bi_connections
                SET label = COALESCE($3, label),
                    config = COALESCE($4, config),
                    enabled = COALESCE($5, enabled),
                    updated_at = now()
              WHERE org_id = $1 AND id = $2
              RETURNING *
           )
           {SELECT_COLS} FROM updated c
           LEFT JOIN api_keys k ON k.id = c.credential_key_id AND k.org_id = c.org_id"#
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .bind(label)
        .bind(config)
        .bind(enabled)
        .fetch_optional(conn)
        .await?
        .ok_or(DbError::NotFound)?;
    Ok(row_from(row))
}

pub async fn set_test_result(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    ok: bool,
    detail: &Value,
) -> DbResult<BiConnectionRow> {
    let sql = format!(
        r#"WITH updated AS (
             UPDATE bi_connections
                SET last_tested_at = now(),
                    last_test_ok = $3,
                    last_test_detail = $4,
                    updated_at = now()
              WHERE org_id = $1 AND id = $2
              RETURNING *
           )
           {SELECT_COLS} FROM updated c
           LEFT JOIN api_keys k ON k.id = c.credential_key_id AND k.org_id = c.org_id"#
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .bind(ok)
        .bind(detail)
        .fetch_optional(conn)
        .await?
        .ok_or(DbError::NotFound)?;
    Ok(row_from(row))
}

pub async fn set_credential(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    credential_key_id: Uuid,
    credential_scopes: &[String],
) -> DbResult<BiConnectionRow> {
    let scopes =
        serde_json::to_value(credential_scopes).unwrap_or_else(|_| Value::Array(Vec::new()));
    let sql = format!(
        r#"WITH updated AS (
             UPDATE bi_connections
                SET credential_key_id = $3,
                    credential_scopes = $4,
                    updated_at = now()
              WHERE org_id = $1 AND id = $2
              RETURNING *
           )
           {SELECT_COLS} FROM updated c
           LEFT JOIN api_keys k ON k.id = c.credential_key_id AND k.org_id = c.org_id"#
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .bind(credential_key_id)
        .bind(&scopes)
        .fetch_optional(conn)
        .await?
        .ok_or(DbError::NotFound)?;
    Ok(row_from(row))
}

pub async fn delete(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<()> {
    let result = sqlx::query("DELETE FROM bi_connections WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id)
        .execute(conn)
        .await?;
    if result.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}
