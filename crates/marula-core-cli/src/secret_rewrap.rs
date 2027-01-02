//! `marula data rewrap-secrets` — migrate at-rest ciphertexts to the active
//! `MARULA_SECRET_KEY` after a key rotation.
//!
//! The command reads with the active key and every key in
//! `MARULA_SECRET_KEY_PREVIOUS` (validated at boot by core-api with the same
//! parser). It walks the known encrypted columns and vault document objects:
//!
//! * `MRSE1` envelopes wrapped by a previous key get a fresh wrapped DEK
//!   under the active key; the body ciphertext is untouched.
//! * `MRDV3` vault files likewise rewrap only the DEK header; body chunks stay
//!   byte-identical.
//! * legacy scalar/AAD ciphertexts and legacy `MRDV2` frames are decrypted and
//!   re-sealed as the current envelope format under the active key.
//!
//! Plaintext never leaves the crypto functions; the command prints counts and
//! row coordinates (table, id), never ciphertext or plaintext. A row that
//! cannot be opened under the configured keyring is reported and left
//! untouched, and the command exits non-zero after finishing the walk.
//!
//! Safety follows `marula data purge-org` and `marula attachments
//! backfill-verdicts`: `--dry-run` reports the plan and writes nothing, and an
//! executing run requires `--confirm <changed-count>` from that plan.
//!
//! Limits, stated rather than hidden: backups already written are not
//! rewritten and still need the old key; HMAC-derived API key hashes are not
//! envelope ciphertexts and are not rewrapped (previous keys keep existing
//! keys valid until removed, then they must be reissued); the command needs
//! the deployment (migration) DB role because the RLS app role cannot read
//! across orgs.

use anyhow::{bail, Context as _};
use core_api::config::SecretKey;
use core_api::crypto::{self, RewrapOutcome};
use core_store::{ObjectStore, StoreError};
use futures_util::StreamExt as _;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

/// What the verb was asked to do.
#[derive(Debug, Clone)]
pub struct RewrapArgs {
    /// Report only; write nothing.
    pub dry_run: bool,
    /// Changed-row count from the dry run. Required to write.
    pub confirm: Option<i64>,
    /// Rows fetched per query batch.
    pub batch_size: i64,
}

/// What one walk saw and changed (or would change).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewrapReport {
    pub scanned: i64,
    pub unchanged: i64,
    pub rewrapped: i64,
    pub migrated: i64,
    pub files_scanned: i64,
    pub files_changed: i64,
    pub failures: Vec<String>,
}

impl RewrapReport {
    /// Rows and vault files that need (or got) new bytes.
    #[must_use]
    pub fn changed(&self) -> i64 {
        self.rewrapped + self.migrated + self.files_changed
    }
}

#[derive(Debug, Clone, Copy)]
enum AadKind {
    None,
    SecretField,
    KnowledgeTotp,
    /// E-signature provider connection secrets sealed against
    /// `esign_connection:{org_id}:{connection_id}:{provider_key}`.
    EsignConnection,
}

#[derive(Debug, Clone, Copy)]
struct ColumnSpec {
    table: &'static str,
    column: &'static str,
    aad: AadKind,
}

/// Every known at-rest encrypted column. The list mirrors the write call sites
/// in `crates/core-api`:
///
/// * no-AAD `crypto::seal` columns: TOTP, OIDC client secret, webhooks,
///   connector installations, alert sources, BYOK/AI credentials, passwords
///   (including history) and connector connection secrets;
/// * coordinate-bound `crypto::seal_with_aad` columns: vault fields and the
///   knowledge-base TOTP seed.
///
/// Vault document files live in the object store and are walked separately.
const ENCRYPTED_COLUMNS: &[ColumnSpec] = &[
    ColumnSpec {
        table: "totp_secrets",
        column: "secret_enc",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "oidc_providers",
        column: "client_secret_enc",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "webhooks",
        column: "secret_encrypted",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "connector_installations",
        column: "config_encrypted",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "alert_sources",
        column: "secret_encrypted",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "byok_secrets",
        column: "secret_encrypted",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "ai_model_credentials",
        column: "secret_encrypted",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "passwords",
        column: "secret_ciphertext",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "passwords",
        column: "notes_ciphertext",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "password_history",
        column: "secret_ciphertext",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "connector_connections",
        column: "secrets_encrypted",
        aad: AadKind::None,
    },
    ColumnSpec {
        table: "secret_fields",
        column: "value_ciphertext",
        aad: AadKind::SecretField,
    },
    ColumnSpec {
        table: "knowledge_secret_totp",
        column: "seed_enc",
        aad: AadKind::KnowledgeTotp,
    },
    ColumnSpec {
        table: "esign_provider_connections",
        column: "sealed_secrets",
        aad: AadKind::EsignConnection,
    },
];

/// Runs the rewrap plan and, when confirmed, the write pass.
pub async fn run(
    database_url: &str,
    store: &dyn ObjectStore,
    key: &SecretKey,
    args: &RewrapArgs,
) -> anyhow::Result<()> {
    let batch_size = args.batch_size.max(1);
    core_db::transport_tls::require_postgres_tls([("DATABASE_URL", Some(database_url))])
        .map_err(anyhow::Error::msg)?;
    let pool = core_db::connect(database_url)
        .await
        .context("connecting to the database")?;
    core_api::scan_backfill::require_deployment_scope(&pool)
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;

    let plan = scan(&pool, store, key, batch_size, false).await?;
    print_report("plan", &plan, args.dry_run);

    if args.dry_run {
        println!(
            "\nDRY RUN — nothing was written. Re-run with --confirm {} to rewrap these objects.",
            plan.changed()
        );
        if !plan.failures.is_empty() {
            bail!(
                "{} object(s) could not be opened under the configured keyring; fix the key \
                 configuration before rotating",
                plan.failures.len()
            );
        }
        return Ok(());
    }

    match args.confirm {
        Some(confirmed) if confirmed == plan.changed() => {}
        Some(confirmed) => bail!(
            "--confirm {confirmed} does not match the {} object(s) the plan found; nothing was \
             written. Re-run --dry-run to read the current plan",
            plan.changed()
        ),
        None => bail!(
            "--confirm <count> is required to write; the plan found {} object(s) to rewrap (use \
             --dry-run to see the plan)",
            plan.changed()
        ),
    }

    let report = scan(&pool, store, key, batch_size, true).await?;
    print_report("applied", &report, false);
    if !report.failures.is_empty() {
        bail!(
            "{} object(s) failed and were left untouched; keep MARULA_SECRET_KEY_PREVIOUS \
             configured and rerun after fixing the cause",
            report.failures.len()
        );
    }
    Ok(())
}

fn print_report(label: &str, report: &RewrapReport, dry_run: bool) {
    println!("rewrap-secrets {label}:");
    println!("  scanned          {}", report.scanned);
    println!("  unchanged        {}", report.unchanged);
    println!("  rewrapped        {}", report.rewrapped);
    println!("  migrated         {}", report.migrated);
    println!("  files scanned    {}", report.files_scanned);
    println!(
        "  files changed    {}{}",
        report.files_changed,
        if dry_run { " (would change)" } else { "" }
    );
    for failure in &report.failures {
        eprintln!("  failure: {failure}");
    }
}

async fn scan(
    pool: &PgPool,
    store: &dyn ObjectStore,
    key: &SecretKey,
    batch_size: i64,
    apply: bool,
) -> anyhow::Result<RewrapReport> {
    let mut report = RewrapReport::default();
    for spec in ENCRYPTED_COLUMNS {
        scan_column(pool, key, *spec, batch_size, apply, &mut report)
            .await
            .with_context(|| format!("scanning {}.{}", spec.table, spec.column))?;
    }
    scan_files(pool, store, key, batch_size, apply, &mut report).await?;
    Ok(report)
}

type SecretFieldRow = (Uuid, Vec<u8>, Option<String>, String, String);

async fn scan_column(
    pool: &PgPool,
    key: &SecretKey,
    spec: ColumnSpec,
    batch_size: i64,
    apply: bool,
    report: &mut RewrapReport,
) -> anyhow::Result<()> {
    let mut cursor: Option<Uuid> = None;
    loop {
        // Runtime SQL because identifiers come from this module's closed
        // static ENCRYPTED_COLUMNS registry; sqlx macros cannot bind
        // identifiers.
        let rows: Vec<(Uuid, Vec<u8>, Vec<u8>)> = match spec.aad {
            AadKind::None => {
                let sql = format!(
                    "SELECT id, {column} FROM {table} \
                     WHERE {column} IS NOT NULL AND ($1::uuid IS NULL OR id > $1) \
                     ORDER BY id LIMIT $2",
                    column = spec.column,
                    table = spec.table
                );
                sqlx::query_as::<_, (Uuid, Vec<u8>)>(&sql)
                    .bind(cursor)
                    .bind(batch_size)
                    .fetch_all(pool)
                    .await?
                    .into_iter()
                    .map(|(id, ciphertext)| (id, ciphertext, Vec::new()))
                    .collect()
            }
            AadKind::SecretField => {
                let sql = "SELECT f.id, f.value_ciphertext, \
                           COALESCE(r.org_id, c.org_id)::text, f.record_id::text, f.field_key \
                           FROM secret_fields f \
                           JOIN secret_records r ON r.id = f.record_id \
                           LEFT JOIN clients c ON c.id = r.client_id \
                           WHERE f.value_ciphertext IS NOT NULL \
                             AND ($1::uuid IS NULL OR f.id > $1) \
                           ORDER BY f.id LIMIT $2";
                let rows: Vec<SecretFieldRow> = sqlx::query_as(sql)
                    .bind(cursor)
                    .bind(batch_size)
                    .fetch_all(pool)
                    .await?;
                let mut out = Vec::with_capacity(rows.len());
                for (id, ciphertext, owner_org, record_id, field_key) in rows {
                    let owner_org = owner_org
                        .as_deref()
                        .and_then(|value| Uuid::parse_str(value).ok())
                        .with_context(|| {
                            format!("secret_fields id={id} has no owning org for its AAD")
                        })?;
                    let record_id = Uuid::parse_str(&record_id).with_context(|| {
                        format!("secret_fields id={id} has an invalid record id")
                    })?;
                    out.push((
                        id,
                        ciphertext,
                        core_api::routes::secrets::field_aad(owner_org, record_id, &field_key),
                    ));
                }
                out
            }
            AadKind::KnowledgeTotp => {
                let sql = "SELECT id, seed_enc, org_id, record_id \
                           FROM knowledge_secret_totp \
                           WHERE seed_enc IS NOT NULL \
                             AND ($1::uuid IS NULL OR id > $1) \
                           ORDER BY id LIMIT $2";
                let rows: Vec<(Uuid, Vec<u8>, Uuid, Uuid)> = sqlx::query_as(sql)
                    .bind(cursor)
                    .bind(batch_size)
                    .fetch_all(pool)
                    .await?;
                rows.into_iter()
                    .map(|(id, ciphertext, org_id, record_id)| {
                        (
                            id,
                            ciphertext,
                            core_api::routes::knowledge_home::totp_aad(org_id, record_id),
                        )
                    })
                    .collect()
            }
            AadKind::EsignConnection => {
                let rows = sqlx::query!(
                    r#"SELECT id, sealed_secrets AS "sealed_secrets!", org_id, provider_key
                       FROM esign_provider_connections
                       WHERE sealed_secrets IS NOT NULL
                         AND ($1::uuid IS NULL OR id > $1)
                       ORDER BY id LIMIT $2"#,
                    cursor,
                    batch_size,
                )
                .fetch_all(pool)
                .await?;
                rows.into_iter()
                    .map(|row| {
                        (
                            row.id,
                            row.sealed_secrets,
                            core_api::routes::esign::connection_aad(
                                row.org_id,
                                row.id,
                                &row.provider_key,
                            ),
                        )
                    })
                    .collect()
            }
        };

        let fetched = rows.len();
        for (id, ciphertext, aad) in rows {
            cursor = Some(id);
            report.scanned += 1;
            let outcome = match spec.aad {
                AadKind::None => crypto::rewrap(key, &ciphertext, &aad),
                AadKind::SecretField | AadKind::KnowledgeTotp | AadKind::EsignConnection => {
                    crypto::rewrap_to_aad(key, &ciphertext, &aad)
                }
            };
            match outcome {
                Ok(RewrapOutcome::Unchanged) => report.unchanged += 1,
                Ok(RewrapOutcome::Rewrapped(bytes)) => {
                    if apply {
                        if update_column(pool, spec, id, &ciphertext, &bytes).await? {
                            report.rewrapped += 1;
                        } else {
                            report.failures.push(format!(
                                "{}.{} id={id}: row changed during rewrap; left untouched",
                                spec.table, spec.column
                            ));
                        }
                    } else {
                        report.rewrapped += 1;
                    }
                }
                Ok(RewrapOutcome::Migrated(bytes)) => {
                    if apply {
                        if update_column(pool, spec, id, &ciphertext, &bytes).await? {
                            report.migrated += 1;
                        } else {
                            report.failures.push(format!(
                                "{}.{} id={id}: row changed during rewrap; left untouched",
                                spec.table, spec.column
                            ));
                        }
                    } else {
                        report.migrated += 1;
                    }
                }
                Err(error) => report
                    .failures
                    .push(format!("{}.{} id={id}: {error}", spec.table, spec.column)),
            }
        }
        if fetched < usize::try_from(batch_size).unwrap_or(usize::MAX) {
            break;
        }
    }
    Ok(())
}

async fn update_column(
    pool: &PgPool,
    spec: ColumnSpec,
    id: Uuid,
    original_ciphertext: &[u8],
    bytes: &[u8],
) -> anyhow::Result<bool> {
    let sql = format!(
        "UPDATE {table} SET {column} = $1 WHERE id = $2 AND {column} = $3",
        table = spec.table,
        column = spec.column
    );
    let updated = sqlx::query(&sql)
        .bind(bytes)
        .bind(id)
        .bind(original_ciphertext)
        .execute(pool)
        .await
        .with_context(|| format!("updating {}.{} id={id}", spec.table, spec.column))?;
    Ok(updated.rows_affected() == 1)
}

async fn scan_files(
    pool: &PgPool,
    store: &dyn ObjectStore,
    key: &SecretKey,
    batch_size: i64,
    apply: bool,
    report: &mut RewrapReport,
) -> anyhow::Result<()> {
    let mut cursor: Option<Uuid> = None;
    loop {
        // Runtime SQL is confined to this fixed table-key map; the per-kind
        // statements above (including esign_provider_connections) use checked
        // sqlx macros covered by the committed offline cache.
        let sql = "SELECT sr.id, COALESCE(sr.org_id, c.org_id), sr.object_key \
                   FROM secret_records sr \
                   LEFT JOIN clients c ON c.id = sr.client_id \
                   WHERE sr.object_key IS NOT NULL AND sr.object_key <> '' \
                     AND ($1::uuid IS NULL OR sr.id > $1) \
                   ORDER BY sr.id LIMIT $2";
        let rows: Vec<(Uuid, Option<Uuid>, String)> = sqlx::query_as(sql)
            .bind(cursor)
            .bind(batch_size)
            .fetch_all(pool)
            .await?;
        let fetched = rows.len();
        for (id, owner_org, old_key) in rows {
            cursor = Some(id);
            report.files_scanned += 1;
            let Some(owner_org) = owner_org else {
                report.failures.push(format!(
                    "secret_records.file id={id}: no owning org for AAD"
                ));
                continue;
            };
            let bytes = match read_object(store, &old_key).await {
                Ok(bytes) => bytes,
                Err(error) => {
                    report.failures.push(format!(
                        "secret_records.file id={id}: read {old_key}: {error}"
                    ));
                    continue;
                }
            };
            let base_aad = core_api::routes::secrets::file_aad(owner_org, id);
            let outcome = match crypto::rewrap_file(key, &bytes, &base_aad) {
                Ok(outcome) => outcome,
                Err(error) => {
                    report
                        .failures
                        .push(format!("secret_records.file id={id}: {error}"));
                    continue;
                }
            };
            let Some(new_bytes) = outcome.into_changed() else {
                continue;
            };
            report.files_changed += 1;
            if !apply {
                continue;
            }
            let ct_sha = hex::encode(Sha256::digest(&new_bytes));
            let new_key = core_api::routes::secrets::sealed_file_key(owner_org, &ct_sha);
            let ct_len = i64::try_from(new_bytes.len()).unwrap_or(i64::MAX);
            if let Err(error) = store
                .put(&new_key, "application/octet-stream", new_bytes.into())
                .await
            {
                report.failures.push(format!(
                    "secret_records.file id={id}: putting rewritten object at {new_key}: {error}"
                ));
                continue;
            }
            // Runtime SQL for the same reason as the column walk above.
            let updated = sqlx::query(
                "UPDATE secret_records SET object_key = $1, file_sha256 = $2, file_bytes = $3 \
                 WHERE id = $4 AND object_key = $5",
            )
            .bind(&new_key)
            .bind(&ct_sha)
            .bind(ct_len)
            .bind(id)
            .bind(&old_key)
            .execute(pool)
            .await
            .with_context(|| format!("updating secret_records id={id}"))?;
            if updated.rows_affected() != 1 {
                report.failures.push(format!(
                    "secret_records.file id={id}: row changed during rewrap; new object {new_key} \
                     left unreferenced"
                ));
                continue;
            }
            // Keep the scan verdict's admission pointer on the live object.
            sqlx::query(
                "UPDATE attachment_scans SET storage_key = $1 \
                 WHERE org_id = $2 AND storage_key = $3",
            )
            .bind(&new_key)
            .bind(owner_org)
            .bind(&old_key)
            .execute(pool)
            .await
            .with_context(|| format!("updating attachment_scans pointer for record id={id}"))?;
            let still_referenced: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM secret_records WHERE object_key = $1")
                    .bind(&old_key)
                    .fetch_one(pool)
                    .await
                    .context("checking old vault object references")?;
            if still_referenced == 0 {
                if let Err(error) = store.delete(&old_key).await {
                    report.failures.push(format!(
                        "secret_records.file id={id}: old object {old_key} could not be deleted: \
                         {error}"
                    ));
                }
            }
        }
        if fetched < usize::try_from(batch_size).unwrap_or(usize::MAX) {
            break;
        }
    }
    Ok(())
}

async fn read_object(store: &dyn ObjectStore, key: &str) -> anyhow::Result<Vec<u8>> {
    let stored = match store.get(key).await {
        Ok(stored) => stored,
        Err(error) => return Err(anyhow::anyhow!("{error}")),
    };
    let cap = usize::try_from(stored.size_bytes).unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    let mut stream = stored.stream;
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(StoreError::NotFound(message)) => {
                return Err(anyhow::anyhow!("not found: {message}"))
            }
            Err(error) => return Err(anyhow::anyhow!("{error}")),
        };
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_column_registry_has_no_duplicates() {
        let mut seen = std::collections::HashSet::new();
        for spec in ENCRYPTED_COLUMNS {
            assert!(
                seen.insert((spec.table, spec.column)),
                "duplicate encrypted column {} {}",
                spec.table,
                spec.column
            );
        }
    }

    #[test]
    fn report_changed_counts_rows_and_files() {
        let report = RewrapReport {
            rewrapped: 2,
            migrated: 1,
            files_changed: 3,
            ..RewrapReport::default()
        };
        assert_eq!(report.changed(), 6);
    }
}
