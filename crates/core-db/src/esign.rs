//! E-signature persistence (issue #406, migration 0343).
//!
//! Seven org-scoped tables: provider connections, requests, recipients, files,
//! append-only request events, the public webhook replay fence and TTL temp
//! uploads. Every query carries the caller's org predicate explicitly as well
//! as RLS, and every function takes a connection already bound to
//! `app.org_id`.
//!
//! # Query style
//!
//! Plain `sqlx::query` / `query_as` with explicit `FromRow` structs, like
//! [`crate::plugin_credentials`], rather than the compile-time `query!` macro:
//! this module ships with no offline-cache entry, and all identifiers are
//! static SQL text. The one runtime-SQL spot is the pre-auth webhook lookup,
//! which calls the narrow SECURITY DEFINER function created in migration 0343.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgConnection, PgPool};
use uuid::Uuid;

/// Org setting controlling whether the org export bundle includes signature
/// request metadata and sha256 file references. Default off: an omitted or
/// non-true value keeps signed-copy metadata out of exports.
pub const EXPORT_SIGNED_COPIES_SETTING: &str = "esign.export_signed_copies";

/// Whether the org opted in to signed-copy metadata in the export bundle.
pub async fn signed_copy_export_enabled(conn: &mut PgConnection, org_id: Uuid) -> DbResult<bool> {
    let stored =
        crate::settings::get_org_value(&mut *conn, org_id, EXPORT_SIGNED_COPIES_SETTING).await?;
    Ok(matches!(stored, Some(Value::Bool(true))))
}

use crate::{DbError, DbResult};

#[derive(Debug, Clone, FromRow)]
pub struct EsignConnectionRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub provider_key: String,
    pub provider_entry_key: String,
    pub display_label: String,
    pub base_url: Option<String>,
    pub settings: Value,
    pub sealed_secrets: Option<Vec<u8>>,
    pub secret_version: i32,
    pub config_version: i32,
    pub tested_config_version: Option<i32>,
    pub status: String,
    pub status_detail: Option<String>,
    pub last_tested_at: Option<DateTime<Utc>>,
    pub enabled: bool,
    pub webhook_token_hash: Option<String>,
    pub webhook_token_rotated_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const CONNECTION_COLS: &str = "id, org_id, provider_key, provider_entry_key, display_label, \
     base_url, settings, sealed_secrets, secret_version, config_version, tested_config_version, \
     status, status_detail, last_tested_at, enabled, webhook_token_hash, \
     webhook_token_rotated_at, created_by, created_at, updated_at";

/// The narrow row the public webhook URL resolves before authentication.
#[derive(Debug, Clone, FromRow)]
pub struct EsignWebhookConnectionRow {
    pub r_id: Uuid,
    pub r_org_id: Uuid,
    pub r_provider_key: String,
    pub r_provider_entry_key: String,
    pub r_enabled: bool,
    pub r_sealed_secrets: Option<Vec<u8>>,
    pub r_config_version: i32,
}

/// Looks up the connection for a hashed public webhook token via the narrow
/// SECURITY DEFINER function. The token is a high-entropy capability; the
/// provider signature check runs before any event is applied.
pub async fn lookup_webhook_connection(
    pool: &PgPool,
    token_hash: &str,
) -> DbResult<Option<EsignWebhookConnectionRow>> {
    let row = sqlx::query_as::<_, EsignWebhookConnectionRow>(
        "SELECT r_id, r_org_id, r_provider_key, r_provider_entry_key, r_enabled, \
                r_sealed_secrets, r_config_version \
         FROM esign_connection_by_webhook_token_hash($1)",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub struct NewEsignConnection<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub provider_key: &'a str,
    pub provider_entry_key: &'a str,
    pub display_label: &'a str,
    pub base_url: Option<&'a str>,
    pub settings: &'a Value,
    pub sealed_secrets: Option<&'a [u8]>,
    pub created_by: Option<Uuid>,
}

pub async fn list_connections(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> DbResult<Vec<EsignConnectionRow>> {
    let sql = format!(
        "SELECT {CONNECTION_COLS} FROM esign_provider_connections \
         WHERE org_id = $1 ORDER BY provider_key"
    );
    let rows = sqlx::query_as::<_, EsignConnectionRow>(&sql)
        .bind(org_id)
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows)
}

pub async fn get_connection(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<EsignConnectionRow> {
    let sql = format!(
        "SELECT {CONNECTION_COLS} FROM esign_provider_connections WHERE org_id = $1 AND id = $2"
    );
    sqlx::query_as::<_, EsignConnectionRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn create_connection(
    conn: &mut PgConnection,
    new: NewEsignConnection<'_>,
) -> DbResult<EsignConnectionRow> {
    let sql = format!(
        "INSERT INTO esign_provider_connections \
           (id, org_id, provider_key, provider_entry_key, display_label, base_url, \
            settings, sealed_secrets, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         RETURNING {CONNECTION_COLS}"
    );
    let row = sqlx::query_as::<_, EsignConnectionRow>(&sql)
        .bind(new.id)
        .bind(new.org_id)
        .bind(new.provider_key)
        .bind(new.provider_entry_key)
        .bind(new.display_label)
        .bind(new.base_url)
        .bind(new.settings)
        .bind(new.sealed_secrets)
        .bind(new.created_by)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_conflict)?;
    Ok(row)
}

/// Settings/base-url update. `sealed_secrets` is `None` to keep the stored
/// document, `Some(None)` to clear it, `Some(Some(bytes))` to replace it.
/// Any change bumps `config_version`, clears `tested_config_version` and resets
/// status to `unconfigured` so a send requires a fresh successful test.
pub async fn update_connection_config(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    display_label: &str,
    base_url: Option<&str>,
    settings: Option<&Value>,
    sealed_secrets: Option<Option<&[u8]>>,
) -> DbResult<EsignConnectionRow> {
    let sql = format!(
        "UPDATE esign_provider_connections \
            SET display_label = $3, \
                base_url = $4, \
                settings = COALESCE($5, settings), \
                sealed_secrets = CASE WHEN $6::boolean THEN $7 ELSE sealed_secrets END, \
                secret_version = CASE WHEN $6::boolean AND $7 IS NOT NULL \
                                      THEN secret_version + 1 ELSE secret_version END, \
                config_version = config_version + 1, \
                tested_config_version = NULL, \
                status = 'unconfigured', \
                status_detail = NULL, \
                enabled = false, \
                updated_at = now() \
          WHERE org_id = $1 AND id = $2 \
          RETURNING {CONNECTION_COLS}"
    );
    let replace_secrets = sealed_secrets.is_some();
    let secrets_bytes = sealed_secrets.flatten();
    sqlx::query_as::<_, EsignConnectionRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(display_label)
        .bind(base_url)
        .bind(settings)
        .bind(replace_secrets)
        .bind(secrets_bytes)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

/// Records a connection test result and stamps the tested config version.
pub async fn record_connection_test(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    tested_config_version: i32,
    ok: bool,
    detail: Option<&str>,
) -> DbResult<EsignConnectionRow> {
    let sql = format!(
        "UPDATE esign_provider_connections \
            SET status = CASE WHEN $4 THEN 'connected' ELSE 'error' END, \
                status_detail = $5, \
                last_tested_at = now(), \
                tested_config_version = CASE WHEN $4 THEN $3 ELSE NULL END, \
                enabled = CASE WHEN $4 THEN enabled ELSE false END, \
                updated_at = now() \
          WHERE org_id = $1 AND id = $2 \
          RETURNING {CONNECTION_COLS}"
    );
    sqlx::query_as::<_, EsignConnectionRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(tested_config_version)
        .bind(ok)
        .bind(detail)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn set_connection_enabled(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    enabled: bool,
) -> DbResult<EsignConnectionRow> {
    let sql = format!(
        "UPDATE esign_provider_connections SET enabled = $3, updated_at = now() \
          WHERE org_id = $1 AND id = $2 RETURNING {CONNECTION_COLS}"
    );
    sqlx::query_as::<_, EsignConnectionRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(enabled)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn set_webhook_token_hash(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    token_hash: &str,
) -> DbResult<EsignConnectionRow> {
    let sql = format!(
        "UPDATE esign_provider_connections \
            SET webhook_token_hash = $3, webhook_token_rotated_at = now(), updated_at = now() \
          WHERE org_id = $1 AND id = $2 RETURNING {CONNECTION_COLS}"
    );
    sqlx::query_as::<_, EsignConnectionRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(token_hash)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

/// Whether a connection has any signature request history. Deleting a
/// connection with history is refused so the legal request rows are never
/// orphaned or erased; an org delete still cascades both tables.
pub async fn connection_has_requests(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<bool> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM esign_requests WHERE org_id = $1 AND connection_id = $2)",
    )
    .bind(org_id)
    .bind(id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(exists)
}

pub async fn delete_connection(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<()> {
    let result =
        sqlx::query("DELETE FROM esign_provider_connections WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(id)
            .execute(&mut *conn)
            .await?;
    if result.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

// --- requests ----------------------------------------------------------------

#[derive(Debug, Clone, FromRow)]
pub struct EsignRequestRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub provider_key: String,
    pub provider_entry_key: String,
    pub status: String,
    pub idempotency_key: String,
    pub provider_envelope_id: Option<String>,
    pub snapshot_filename: String,
    pub snapshot_content_type: String,
    pub snapshot_sha256: String,
    pub snapshot_size_bytes: i64,
    pub snapshot_storage_key: String,
    pub source_kind: String,
    pub source_document_id: Option<Uuid>,
    pub source_document_attachment_id: Option<Uuid>,
    pub source_temp_upload_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    pub quote_id: Option<Uuid>,
    pub contract_id: Option<Uuid>,
    pub subject: String,
    pub message: String,
    pub sent_at: Option<DateTime<Utc>>,
    pub viewed_at: Option<DateTime<Utc>>,
    pub signed_at: Option<DateTime<Utc>>,
    pub declined_at: Option<DateTime<Utc>>,
    pub voided_at: Option<DateTime<Utc>>,
    pub expired_at: Option<DateTime<Utc>>,
    pub error_at: Option<DateTime<Utc>>,
    pub submission_uncertain_at: Option<DateTime<Utc>>,
    pub voided_by: Option<Uuid>,
    pub void_reason: Option<String>,
    pub error_code: Option<String>,
    pub error_detail: Option<String>,
    pub send_claimed_at: Option<DateTime<Utc>>,
    pub send_claim_id: Option<Uuid>,
    pub send_attempts: i32,
    pub last_resent_at: Option<DateTime<Utc>>,
    pub resend_count: i32,
    pub last_reconciled_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const REQUEST_COLS: &str = "id, org_id, connection_id, provider_key, provider_entry_key, \
     status, idempotency_key, provider_envelope_id, snapshot_filename, snapshot_content_type, \
     snapshot_sha256, snapshot_size_bytes, snapshot_storage_key, source_kind, source_document_id, \
     source_document_attachment_id, source_temp_upload_id, client_id, quote_id, contract_id, \
     subject, message, sent_at, viewed_at, signed_at, declined_at, voided_at, expired_at, \
     error_at, submission_uncertain_at, voided_by, void_reason, error_code, error_detail, \
     send_claimed_at, send_claim_id, send_attempts, last_resent_at, resend_count,      last_reconciled_at, created_by, created_at, updated_at";

pub struct NewEsignRequest<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub provider_key: &'a str,
    pub provider_entry_key: &'a str,
    pub idempotency_key: &'a str,
    pub snapshot_filename: &'a str,
    pub snapshot_sha256: &'a str,
    pub snapshot_size_bytes: i64,
    pub snapshot_storage_key: &'a str,
    pub source_kind: &'a str,
    pub source_document_id: Option<Uuid>,
    pub source_document_attachment_id: Option<Uuid>,
    pub source_temp_upload_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    pub quote_id: Option<Uuid>,
    pub contract_id: Option<Uuid>,
    pub subject: &'a str,
    pub message: &'a str,
    pub created_by: Option<Uuid>,
}

pub async fn create_request(
    conn: &mut PgConnection,
    new: NewEsignRequest<'_>,
) -> DbResult<EsignRequestRow> {
    let sql = format!(
        "INSERT INTO esign_requests \
           (id, org_id, connection_id, provider_key, provider_entry_key, idempotency_key, \
            snapshot_filename, snapshot_sha256, snapshot_size_bytes, snapshot_storage_key, \
            source_kind, source_document_id, source_document_attachment_id, source_temp_upload_id, \
            client_id, quote_id, contract_id, subject, message, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, \
                 $18, $19, $20) \
         RETURNING {REQUEST_COLS}"
    );
    let row = sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(new.id)
        .bind(new.org_id)
        .bind(new.connection_id)
        .bind(new.provider_key)
        .bind(new.provider_entry_key)
        .bind(new.idempotency_key)
        .bind(new.snapshot_filename)
        .bind(new.snapshot_sha256)
        .bind(new.snapshot_size_bytes)
        .bind(new.snapshot_storage_key)
        .bind(new.source_kind)
        .bind(new.source_document_id)
        .bind(new.source_document_attachment_id)
        .bind(new.source_temp_upload_id)
        .bind(new.client_id)
        .bind(new.quote_id)
        .bind(new.contract_id)
        .bind(new.subject)
        .bind(new.message)
        .bind(new.created_by)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_conflict)?;
    Ok(row)
}

pub async fn get_request(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<EsignRequestRow> {
    let sql = format!("SELECT {REQUEST_COLS} FROM esign_requests WHERE org_id = $1 AND id = $2");
    sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

/// Row lock used only by short status-application transactions (webhook
/// application and reconciliation); the worker send path never holds this lock
/// across a provider call.
pub async fn lock_request(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<EsignRequestRow> {
    let sql = format!(
        "SELECT {REQUEST_COLS} FROM esign_requests WHERE org_id = $1 AND id = $2 FOR UPDATE"
    );
    sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn find_request_by_envelope(
    conn: &mut PgConnection,
    org_id: Uuid,
    provider_key: &str,
    envelope_id: &str,
) -> DbResult<Option<EsignRequestRow>> {
    let sql = format!(
        "SELECT {REQUEST_COLS} FROM esign_requests \
         WHERE org_id = $1 AND provider_key = $2 AND provider_envelope_id = $3"
    );
    sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(provider_key)
        .bind(envelope_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(Into::into)
}

/// Claims one `created` request for a send attempt with a single conditional
/// UPDATE (no row lock held across the provider call). A previous claim older
/// than five minutes is stale and may be reclaimed — but only for a request
/// still in `created` with no envelope, never for `submission_uncertain`.
pub async fn claim_request_for_send(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<Option<EsignRequestRow>> {
    let claim_id = Uuid::now_v7();
    let sql = format!(
        "UPDATE esign_requests \
            SET send_claimed_at = now(), send_claim_id = $3, \
                send_attempts = send_attempts + 1, updated_at = now() \
          WHERE org_id = $1 AND id = $2 \
            AND status = 'created' \
            AND provider_envelope_id IS NULL \
            AND (send_claimed_at IS NULL OR send_claimed_at < now() - interval '5 minutes') \
          RETURNING {REQUEST_COLS}"
    );
    sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(claim_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(Into::into)
}

/// Records a successful provider create/send. Conditional on the request still
/// being `created`, having no envelope and still carrying THIS attempt's claim
/// id, so a stale attempt can never overwrite a newer attempt's result.
pub async fn mark_request_sent(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    claim_id: Uuid,
    envelope_id: &str,
) -> DbResult<Option<EsignRequestRow>> {
    let sql = format!(
        "UPDATE esign_requests \
            SET status = 'sent', provider_envelope_id = $4, sent_at = COALESCE(sent_at, now()), \
                send_claimed_at = NULL, send_claim_id = NULL, error_code = NULL, \
                error_detail = NULL, updated_at = now() \
          WHERE org_id = $1 AND id = $2 \
            AND status = 'created' AND provider_envelope_id IS NULL \
            AND send_claim_id = $3 \
          RETURNING {REQUEST_COLS}"
    );
    let row = sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(claim_id)
        .bind(envelope_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

/// Clears a transient send claim so a later queue attempt may retry the same
/// idempotency key. Returns false when another attempt has already taken over
/// the claim, so the caller must not treat the request as released.
pub async fn release_send_claim(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    claim_id: Uuid,
) -> DbResult<bool> {
    let result = sqlx::query(
        "UPDATE esign_requests SET send_claimed_at = NULL, send_claim_id = NULL, updated_at = now() \
          WHERE org_id = $1 AND id = $2 AND status = 'created' AND send_claim_id = $3",
    )
    .bind(org_id)
    .bind(id)
    .bind(claim_id)
    .execute(&mut *conn)
    .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn find_request_by_idempotency(
    conn: &mut PgConnection,
    org_id: Uuid,
    idempotency_key: &str,
) -> DbResult<Option<EsignRequestRow>> {
    let sql = format!(
        "SELECT {REQUEST_COLS} FROM esign_requests \
         WHERE org_id = $1 AND idempotency_key = $2"
    );
    sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(idempotency_key)
        .fetch_optional(&mut *conn)
        .await
        .map_err(Into::into)
}

pub async fn mark_request_uncertain(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    claim_id: Uuid,
    error_code: Option<&str>,
    error_detail: Option<&str>,
) -> DbResult<Option<EsignRequestRow>> {
    let sql = format!(
        "UPDATE esign_requests \
            SET status = 'submission_uncertain', submission_uncertain_at = COALESCE(submission_uncertain_at, now()), \
                send_claimed_at = NULL, send_claim_id = NULL, error_code = $4, error_detail = $5, \
                updated_at = now() \
          WHERE org_id = $1 AND id = $2 AND status = 'created' \
            AND provider_envelope_id IS NULL AND send_claim_id = $3 \
          RETURNING {REQUEST_COLS}"
    );
    let row = sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(claim_id)
        .bind(error_code)
        .bind(error_detail)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

pub async fn mark_request_error(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    claim_id: Uuid,
    error_code: &str,
    error_detail: Option<&str>,
) -> DbResult<Option<EsignRequestRow>> {
    let sql = format!(
        "UPDATE esign_requests \
            SET status = 'error', error_at = COALESCE(error_at, now()), error_code = $4, \
                error_detail = $5, send_claimed_at = NULL, send_claim_id = NULL, updated_at = now() \
          WHERE org_id = $1 AND id = $2 AND status = 'created' \
            AND provider_envelope_id IS NULL AND send_claim_id = $3 \
          RETURNING {REQUEST_COLS}"
    );
    let row = sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(claim_id)
        .bind(error_code)
        .bind(error_detail)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

/// Attaches the envelope returned by an explicitly requested manual recovery
/// of a `submission_uncertain` request (staff Sync retries create with the
/// same idempotency key). Only fills an uncertain request that still has no
/// envelope; `None` means another path resolved it first.
pub async fn attach_uncertain_envelope(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    envelope_id: &str,
    status: &str,
) -> DbResult<Option<EsignRequestRow>> {
    let sql = format!(
        "UPDATE esign_requests \
            SET status = $4, provider_envelope_id = $3, \
                sent_at = CASE WHEN $4 IN ('sent','viewed','signed','declined','voided','expired') \
                               THEN COALESCE(sent_at, now()) ELSE sent_at END, \
                send_claimed_at = NULL, send_claim_id = NULL, error_code = NULL, \
                error_detail = NULL, updated_at = now() \
          WHERE org_id = $1 AND id = $2 \
            AND status = 'submission_uncertain' AND provider_envelope_id IS NULL \
          RETURNING {REQUEST_COLS}"
    );
    let row = sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(envelope_id)
        .bind(status)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

/// Stamps the last reconciliation poll so the batch cycles fairly.
pub async fn mark_request_reconciled(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<()> {
    sqlx::query(
        "UPDATE esign_requests SET last_reconciled_at = now() WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Applies a monotonic status decided by `core_esign::apply_status`.
pub async fn apply_request_status(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    status: &str,
) -> DbResult<EsignRequestRow> {
    let sql = format!(
        "UPDATE esign_requests \
            SET status = $3, \
                sent_at = CASE WHEN $3 IN ('sent','viewed','signed','declined','voided','expired') \
                               THEN COALESCE(sent_at, now()) ELSE sent_at END, \
                viewed_at = CASE WHEN $3 IN ('viewed','signed') THEN COALESCE(viewed_at, now()) ELSE viewed_at END, \
                signed_at = CASE WHEN $3 = 'signed' THEN COALESCE(signed_at, now()) ELSE signed_at END, \
                declined_at = CASE WHEN $3 = 'declined' THEN COALESCE(declined_at, now()) ELSE declined_at END, \
                voided_at = CASE WHEN $3 = 'voided' THEN COALESCE(voided_at, now()) ELSE voided_at END, \
                expired_at = CASE WHEN $3 = 'expired' THEN COALESCE(expired_at, now()) ELSE expired_at END, \
                error_at = CASE WHEN $3 = 'error' THEN COALESCE(error_at, now()) ELSE error_at END, \
                submission_uncertain_at = CASE WHEN $3 = 'submission_uncertain' \
                                               THEN COALESCE(submission_uncertain_at, now()) \
                                               ELSE submission_uncertain_at END, \
                updated_at = now() \
          WHERE org_id = $1 AND id = $2 \
          RETURNING {REQUEST_COLS}"
    );
    sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(status)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn mark_request_voided(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    voided_by: Option<Uuid>,
    reason: Option<&str>,
) -> DbResult<EsignRequestRow> {
    let sql = format!(
        "UPDATE esign_requests \
            SET status = 'voided', voided_at = COALESCE(voided_at, now()), voided_by = $3, \
                void_reason = $4, send_claimed_at = NULL, send_claim_id = NULL, updated_at = now() \
          WHERE org_id = $1 AND id = $2 \
          RETURNING {REQUEST_COLS}"
    );
    sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(voided_by)
        .bind(reason)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn record_request_resend(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<EsignRequestRow> {
    let sql = format!(
        "UPDATE esign_requests \
            SET last_resent_at = now(), resend_count = resend_count + 1, updated_at = now() \
          WHERE org_id = $1 AND id = $2 RETURNING {REQUEST_COLS}"
    );
    sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RequestFilter {
    pub document_id: Option<Uuid>,
    pub quote_id: Option<Uuid>,
    pub contract_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
}

pub async fn list_requests(
    conn: &mut PgConnection,
    org_id: Uuid,
    filter: RequestFilter,
    limit: i64,
) -> DbResult<Vec<EsignRequestRow>> {
    let sql = format!(
        "SELECT {REQUEST_COLS} FROM esign_requests \
          WHERE org_id = $1 \
            AND ($2::uuid IS NULL OR source_document_id = $2) \
            AND ($3::uuid IS NULL OR quote_id = $3) \
            AND ($4::uuid IS NULL OR contract_id = $4) \
            AND ($5::uuid IS NULL OR client_id = $5) \
          ORDER BY created_at DESC, id DESC LIMIT $6"
    );
    let rows = sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(filter.document_id)
        .bind(filter.quote_id)
        .bind(filter.contract_id)
        .bind(filter.client_id)
        .bind(limit.clamp(1, 200))
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows)
}

/// Requests a scheduled reconciliation sweep should poll: unsettled requests
/// with an envelope id, plus stale `submission_uncertain` ones.
pub async fn requests_for_reconcile(
    conn: &mut PgConnection,
    limit: i64,
) -> DbResult<Vec<EsignRequestRow>> {
    let sql = format!(
        "SELECT {REQUEST_COLS} FROM esign_requests r \
          WHERE r.provider_envelope_id IS NOT NULL \
            AND (\
              (r.status IN ('sent', 'viewed') AND r.updated_at < now() - interval '10 minutes') \
              OR (r.status = 'submission_uncertain' AND r.updated_at < now() - interval '2 minutes') \
              OR (r.status = 'signed' AND NOT EXISTS (\
                    SELECT 1 FROM esign_request_files f \
                     WHERE f.request_id = r.id AND f.kind = 'signed_pdf')) \
            ) \
          ORDER BY COALESCE(r.last_reconciled_at, r.updated_at) ASC, r.id ASC LIMIT $1"
    );
    let rows = sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(limit.clamp(1, 200))
        .fetch_all(&mut *conn)
        .await?;
    Ok(rows)
}

/// The most recent signature request attached to one client's quote. The
/// portal reads only this projection: no provider envelope ids or internal
/// notes leave core-db through it.
pub async fn latest_request_for_quote_client(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    quote_id: Uuid,
) -> DbResult<Option<EsignRequestRow>> {
    let sql = format!(
        "SELECT {REQUEST_COLS} FROM esign_requests          WHERE org_id = $1 AND client_id = $2 AND quote_id = $3          ORDER BY created_at DESC, id DESC LIMIT 1"
    );
    let row = sqlx::query_as::<_, EsignRequestRow>(&sql)
        .bind(org_id)
        .bind(client_id)
        .bind(quote_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

// --- recipients --------------------------------------------------------------

#[derive(Debug, Clone, FromRow)]
pub struct EsignRecipientRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub request_id: Uuid,
    pub name: String,
    pub email: String,
    pub role: String,
    pub routing_order: i32,
    pub status: String,
    pub sent_at: Option<DateTime<Utc>>,
    pub viewed_at: Option<DateTime<Utc>>,
    pub signed_at: Option<DateTime<Utc>>,
    pub declined_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const RECIPIENT_COLS: &str = "id, org_id, request_id, name, email, role, routing_order, status, \
     sent_at, viewed_at, signed_at, declined_at, created_at, updated_at";

pub async fn insert_recipient(
    conn: &mut PgConnection,
    org_id: Uuid,
    request_id: Uuid,
    name: &str,
    email: &str,
    role: &str,
    routing_order: i32,
) -> DbResult<EsignRecipientRow> {
    let sql = format!(
        "INSERT INTO esign_request_recipients \
           (id, org_id, request_id, name, email, role, routing_order) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING {RECIPIENT_COLS}"
    );
    let row = sqlx::query_as::<_, EsignRecipientRow>(&sql)
        .bind(Uuid::now_v7())
        .bind(org_id)
        .bind(request_id)
        .bind(name)
        .bind(email)
        .bind(role)
        .bind(routing_order)
        .fetch_one(&mut *conn)
        .await
        .map_err(map_conflict)?;
    Ok(row)
}

pub async fn list_recipients(
    conn: &mut PgConnection,
    org_id: Uuid,
    request_id: Uuid,
) -> DbResult<Vec<EsignRecipientRow>> {
    let sql = format!(
        "SELECT {RECIPIENT_COLS} FROM esign_request_recipients \
         WHERE org_id = $1 AND request_id = $2 ORDER BY routing_order, id"
    );
    sqlx::query_as::<_, EsignRecipientRow>(&sql)
        .bind(org_id)
        .bind(request_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(Into::into)
}

/// Sets a recipient status only when it advances the monotonic scale; returns
/// the updated row, or None when the status was unchanged/stale.
pub async fn advance_recipient_status(
    conn: &mut PgConnection,
    org_id: Uuid,
    request_id: Uuid,
    email: &str,
    status: &str,
) -> DbResult<Option<EsignRecipientRow>> {
    let sql = format!(
        "UPDATE esign_request_recipients \
            SET status = $4, \
                sent_at = CASE WHEN $4 = 'sent' THEN COALESCE(sent_at, now()) ELSE sent_at END, \
                viewed_at = CASE WHEN $4 = 'viewed' THEN COALESCE(viewed_at, now()) ELSE viewed_at END, \
                signed_at = CASE WHEN $4 = 'signed' THEN COALESCE(signed_at, now()) ELSE signed_at END, \
                declined_at = CASE WHEN $4 = 'declined' THEN COALESCE(declined_at, now()) ELSE declined_at END, \
                updated_at = now() \
          WHERE org_id = $1 AND request_id = $2 AND email = $3 \
            AND (CASE $4 \
                   WHEN 'sent' THEN 1 WHEN 'viewed' THEN 2 \
                   WHEN 'signed' THEN 3 WHEN 'declined' THEN 3 ELSE 0 END) \
                > (CASE status \
                   WHEN 'sent' THEN 1 WHEN 'viewed' THEN 2 \
                   WHEN 'signed' THEN 3 WHEN 'declined' THEN 3 ELSE 0 END) \
          RETURNING {RECIPIENT_COLS}"
    );
    let row = sqlx::query_as::<_, EsignRecipientRow>(&sql)
        .bind(org_id)
        .bind(request_id)
        .bind(crate::esign::normalize_email(email))
        .bind(status)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

/// Normalizes an email for comparisons in SQL predicates and bind params.
pub fn normalize_email(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

// --- files -------------------------------------------------------------------

#[derive(Debug, Clone, FromRow)]
pub struct EsignFileRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub request_id: Uuid,
    pub kind: String,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub storage_key: String,
    pub uploaded_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

const FILE_COLS: &str = "id, org_id, request_id, kind, filename, content_type, size_bytes, \
     sha256, storage_key, uploaded_by, created_at";

pub struct NewEsignFile<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub request_id: Uuid,
    pub kind: &'a str,
    pub filename: &'a str,
    pub content_type: &'a str,
    pub size_bytes: i64,
    pub sha256: &'a str,
    pub storage_key: &'a str,
    pub uploaded_by: Option<Uuid>,
}

pub async fn insert_file(
    conn: &mut PgConnection,
    new: NewEsignFile<'_>,
) -> DbResult<Option<EsignFileRow>> {
    let sql = format!(
        "INSERT INTO esign_request_files \
           (id, org_id, request_id, kind, filename, content_type, size_bytes, sha256, \
            storage_key, uploaded_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT (request_id, kind) DO NOTHING \
         RETURNING {FILE_COLS}"
    );
    let row = sqlx::query_as::<_, EsignFileRow>(&sql)
        .bind(new.id)
        .bind(new.org_id)
        .bind(new.request_id)
        .bind(new.kind)
        .bind(new.filename)
        .bind(new.content_type)
        .bind(new.size_bytes)
        .bind(new.sha256)
        .bind(new.storage_key)
        .bind(new.uploaded_by)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(row)
}

pub async fn list_files(
    conn: &mut PgConnection,
    org_id: Uuid,
    request_id: Uuid,
) -> DbResult<Vec<EsignFileRow>> {
    let sql = format!(
        "SELECT {FILE_COLS} FROM esign_request_files \
         WHERE org_id = $1 AND request_id = $2 ORDER BY created_at, kind"
    );
    sqlx::query_as::<_, EsignFileRow>(&sql)
        .bind(org_id)
        .bind(request_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(Into::into)
}

/// Files for a page of requests in one statement (avoids an N+1 on the list
/// view). Ordered by request then kind.
pub async fn list_files_for_requests(
    conn: &mut PgConnection,
    org_id: Uuid,
    request_ids: &[Uuid],
) -> DbResult<Vec<EsignFileRow>> {
    if request_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {FILE_COLS} FROM esign_request_files \
         WHERE org_id = $1 AND request_id = ANY($2) ORDER BY request_id, kind"
    );
    sqlx::query_as::<_, EsignFileRow>(&sql)
        .bind(org_id)
        .bind(request_ids)
        .fetch_all(&mut *conn)
        .await
        .map_err(Into::into)
}

pub async fn get_file(
    conn: &mut PgConnection,
    org_id: Uuid,
    request_id: Uuid,
    kind: &str,
) -> DbResult<Option<EsignFileRow>> {
    let sql = format!(
        "SELECT {FILE_COLS} FROM esign_request_files \
         WHERE org_id = $1 AND request_id = $2 AND kind = $3"
    );
    sqlx::query_as::<_, EsignFileRow>(&sql)
        .bind(org_id)
        .bind(request_id)
        .bind(kind)
        .fetch_optional(&mut *conn)
        .await
        .map_err(Into::into)
}

// --- events ------------------------------------------------------------------

#[derive(Debug, Clone, FromRow)]
pub struct EsignEventRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub request_id: Uuid,
    pub event_type: String,
    pub source: String,
    pub provider_event_id: Option<String>,
    pub status: Option<String>,
    pub conflict: bool,
    pub detail: Value,
    pub actor_user_id: Option<Uuid>,
    pub occurred_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

const EVENT_COLS: &str = "id, org_id, request_id, event_type, source, provider_event_id, \
     status, conflict, detail, actor_user_id, occurred_at, created_at";

pub struct NewEsignEvent<'a> {
    pub org_id: Uuid,
    pub request_id: Uuid,
    pub event_type: &'a str,
    pub source: &'a str,
    pub provider_event_id: Option<&'a str>,
    pub status: Option<&'a str>,
    pub conflict: bool,
    pub detail: &'a Value,
    pub actor_user_id: Option<Uuid>,
}

pub async fn insert_event(
    conn: &mut PgConnection,
    new: NewEsignEvent<'_>,
) -> DbResult<EsignEventRow> {
    let sql = format!(
        "INSERT INTO esign_request_events \
           (id, org_id, request_id, event_type, source, provider_event_id, status, conflict, \
            detail, actor_user_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING {EVENT_COLS}"
    );
    let row = sqlx::query_as::<_, EsignEventRow>(&sql)
        .bind(Uuid::now_v7())
        .bind(new.org_id)
        .bind(new.request_id)
        .bind(new.event_type)
        .bind(new.source)
        .bind(new.provider_event_id)
        .bind(new.status)
        .bind(new.conflict)
        .bind(new.detail)
        .bind(new.actor_user_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok(row)
}

pub async fn list_events(
    conn: &mut PgConnection,
    org_id: Uuid,
    request_id: Uuid,
) -> DbResult<Vec<EsignEventRow>> {
    let sql = format!(
        "SELECT {EVENT_COLS} FROM esign_request_events \
         WHERE org_id = $1 AND request_id = $2 ORDER BY occurred_at, id"
    );
    sqlx::query_as::<_, EsignEventRow>(&sql)
        .bind(org_id)
        .bind(request_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(Into::into)
}

// --- public webhook ledger / replay fence ------------------------------------

pub struct NewWebhookEvent<'a> {
    pub org_id: Uuid,
    pub connection_id: Uuid,
    pub provider_event_id: &'a str,
    pub envelope_id: Option<&'a str>,
    pub payload_sha256: &'a str,
}

/// Inserts the replay-fence row. Returns `Some(id)` when this delivery is the
/// first for the provider event id, `None` when it is a duplicate replay.
pub async fn claim_webhook_event(
    conn: &mut PgConnection,
    new: NewWebhookEvent<'_>,
) -> DbResult<Option<Uuid>> {
    let id = Uuid::now_v7();
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO esign_webhook_events \
           (id, org_id, connection_id, provider_event_id, envelope_id, payload_sha256, outcome) \
         VALUES ($1, $2, $3, $4, $5, $6, 'ignored') \
         ON CONFLICT (org_id, connection_id, provider_event_id) DO NOTHING \
         RETURNING id",
    )
    .bind(id)
    .bind(new.org_id)
    .bind(new.connection_id)
    .bind(new.provider_event_id)
    .bind(new.envelope_id)
    .bind(new.payload_sha256)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(inserted)
}

/// Rate ceiling: deliveries counted against this connection in the last
/// minute. 120/minute absorbs provider retries while a flood is refused.
pub async fn recent_webhook_count(
    conn: &mut PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
) -> DbResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM esign_webhook_events \
          WHERE org_id = $1 AND connection_id = $2 AND received_at > now() - interval '1 minute'",
    )
    .bind(org_id)
    .bind(connection_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(count)
}

pub async fn finalize_webhook_event(
    conn: &mut PgConnection,
    org_id: Uuid,
    connection_id: Uuid,
    provider_event_id: &str,
    request_id: Option<Uuid>,
    envelope_id: Option<&str>,
    outcome: &str,
    detail: &Value,
) -> DbResult<()> {
    sqlx::query(
        "UPDATE esign_webhook_events \
            SET request_id = $4, envelope_id = COALESCE($5, envelope_id), outcome = $6, detail = $7 \
          WHERE org_id = $1 AND connection_id = $2 AND provider_event_id = $3",
    )
    .bind(org_id)
    .bind(connection_id)
    .bind(provider_event_id)
    .bind(request_id)
    .bind(envelope_id)
    .bind(outcome)
    .bind(detail)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// --- temp uploads ------------------------------------------------------------

#[derive(Debug, Clone, FromRow)]
pub struct EsignTempUploadRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub uploaded_by: Option<Uuid>,
    pub filename: String,
    pub content_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub storage_key: String,
    pub scan_status: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

const TEMP_COLS: &str = "id, org_id, uploaded_by, filename, content_type, size_bytes, sha256, \
     storage_key, scan_status, expires_at, created_at";

pub struct NewEsignTempUpload<'a> {
    pub id: Uuid,
    pub org_id: Uuid,
    pub uploaded_by: Option<Uuid>,
    pub filename: &'a str,
    pub size_bytes: i64,
    pub sha256: &'a str,
    pub storage_key: &'a str,
    pub scan_status: &'a str,
    pub expires_at: DateTime<Utc>,
}

pub async fn insert_temp_upload(
    conn: &mut PgConnection,
    new: NewEsignTempUpload<'_>,
) -> DbResult<EsignTempUploadRow> {
    let sql = format!(
        "INSERT INTO esign_temp_uploads \
           (id, org_id, uploaded_by, filename, content_type, size_bytes, sha256, \
            storage_key, scan_status, expires_at) \
         VALUES ($1, $2, $3, $4, 'application/pdf', $5, $6, $7, $8, $9) \
         RETURNING {TEMP_COLS}"
    );
    let row = sqlx::query_as::<_, EsignTempUploadRow>(&sql)
        .bind(new.id)
        .bind(new.org_id)
        .bind(new.uploaded_by)
        .bind(new.filename)
        .bind(new.size_bytes)
        .bind(new.sha256)
        .bind(new.storage_key)
        .bind(new.scan_status)
        .bind(new.expires_at)
        .fetch_one(&mut *conn)
        .await?;
    Ok(row)
}

pub async fn get_temp_upload(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<Option<EsignTempUploadRow>> {
    let sql = format!("SELECT {TEMP_COLS} FROM esign_temp_uploads WHERE org_id = $1 AND id = $2");
    sqlx::query_as::<_, EsignTempUploadRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(Into::into)
}

pub async fn delete_temp_upload(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<()> {
    sqlx::query("DELETE FROM esign_temp_uploads WHERE org_id = $1 AND id = $2")
        .bind(org_id)
        .bind(id)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Deletes up to `limit` expired temp upload rows for one org (called inside
/// an org-scoped transaction so RLS applies). Returns the rows so the caller
/// can audit/reclaim.
pub async fn delete_expired_temp_uploads(
    conn: &mut PgConnection,
    org_id: Uuid,
    limit: i64,
) -> DbResult<Vec<EsignTempUploadRow>> {
    let sql = format!(
        "DELETE FROM esign_temp_uploads WHERE id IN (\
             SELECT id FROM esign_temp_uploads \
              WHERE org_id = $1 AND expires_at < now() \
              ORDER BY expires_at LIMIT $2) RETURNING {TEMP_COLS}"
    );
    sqlx::query_as::<_, EsignTempUploadRow>(&sql)
        .bind(org_id)
        .bind(limit.clamp(1, 500))
        .fetch_all(&mut *conn)
        .await
        .map_err(Into::into)
}

/// Export metadata for e-signature requests (only called when the org
/// enabled `esign.export_signed_copies`). Returns request metadata and
/// file sha256 references; never credential material, webhook tokens,
/// recipient emails or file bytes.
pub async fn export_esign_requests(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> DbResult<Vec<core_domain::entities::export::ExportEsignRequest>> {
    use core_domain::entities::export::{ExportEsignFile, ExportEsignRequest};
    let requests = sqlx::query_as::<_, EsignRequestRow>(&format!(
        "SELECT {REQUEST_COLS} FROM esign_requests WHERE org_id = $1 \
         ORDER BY created_at, id"
    ))
    .bind(org_id)
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<Uuid> = requests.iter().map(|request| request.id).collect();
    let files = list_files_for_requests(&mut *conn, org_id, &ids).await?;
    let mut by_request: std::collections::BTreeMap<Uuid, Vec<EsignFileRow>> =
        std::collections::BTreeMap::new();
    for file in files {
        by_request.entry(file.request_id).or_default().push(file);
    }
    let mut out = Vec::with_capacity(requests.len());
    for request in requests {
        let files = by_request.remove(&request.id).unwrap_or_default();
        out.push(ExportEsignRequest {
            request_id: request.id,
            connection_id: request.connection_id,
            provider_key: request.provider_key,
            status: request.status,
            subject: request.subject,
            source_kind: request.source_kind,
            document_id: request.source_document_id,
            quote_id: request.quote_id,
            contract_id: request.contract_id,
            client_id: request.client_id,
            signed_at: request.signed_at,
            files: files
                .into_iter()
                .map(|file| ExportEsignFile {
                    kind: file.kind,
                    filename: file.filename,
                    content_type: file.content_type,
                    size_bytes: file.size_bytes,
                    sha256: file.sha256,
                    created_at: file.created_at,
                })
                .collect(),
        });
    }
    Ok(out)
}

fn map_conflict(error: sqlx::Error) -> DbError {
    if let sqlx::Error::Database(db) = &error {
        if db.is_unique_violation() {
            return DbError::Conflict(db.constraint().unwrap_or("unique constraint").to_string());
        }
    }
    error.into()
}
