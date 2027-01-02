//! core-db — SQLx queries and versioned migrations for Marula.
//!
//! Purpose: the only place SQL lives. Every query is compile-time checked
//! against the schema (offline `.sqlx` data committed to the repo); RLS is
//! applied per transaction via `set_org`. Migrations are forward-only and
//! checksum-tracked in `_sqlx_migrations` (alembic-style history).
//!
//! Non-purpose: no business rules. Decisions belong in core-domain; this
//! crate persists and retrieves.

pub mod accounting_export;
pub mod acquisition_costs;
pub mod agent_platform;
pub mod ai_policy;
pub mod alerting;
pub mod approvals;
pub mod assets;
pub mod attachment_scans;
pub mod attachments;
pub mod audit;
pub mod automations;
pub mod backup_verification;
pub mod bi_connections;
pub mod boards;
pub mod byok;
pub mod calendar_sync;
pub mod capacity;
pub mod catalog;
pub mod checklists;
pub mod client_completeness;
pub mod client_lifecycle;
pub mod clients;
pub mod config_identity;
pub mod connector;
pub mod connector_connections;
pub mod connector_messaging;
pub mod consumer;
pub mod contact_activity;
pub mod contracts;
pub mod csat;
pub mod custom_fields;
pub mod day_pack;
pub mod decision;
// Dev-tool surface (the private build tracker DX1–DX2): only reachable behind
// MARULA_DEV_TOOLS=1 — the CLI refuses and the API router is not mounted
// without it.
pub mod cost_rates;
pub mod costs;
pub mod credit_notes;
pub mod dead_work;
pub mod demo;
pub mod directory_groups;
pub mod dispatch;
pub mod document_attachments;
pub mod document_layouts;
pub mod document_links;
pub mod documents;
pub mod emails;
pub mod embedding_space;
pub mod entitlements;
pub mod entity_dedupe;
pub mod erasure;
pub mod event_types;
pub mod ewaste;
pub mod export;
pub mod federation;
pub mod fx;
pub mod hardening;
pub mod identity_bundles;
pub mod imports;
pub mod instant;
pub mod integrations;
pub mod invoices;
pub mod kb;
pub mod kb_rich;
pub mod knowledge_home;
pub mod labels;
pub mod loans;
pub mod manifest;
pub mod mfa;
pub mod node_registry;
pub mod note_drafts;
pub mod notifications;
pub mod object_gc;
pub mod object_inventory;
pub mod oidc;
pub mod onboarding;
pub mod org_config;
pub mod org_custom_domain;
pub mod org_exports;
pub mod org_suspension;
pub mod org_usage;
pub mod org_users;
pub mod orgs;
pub mod outbox;
pub mod partitions;
pub mod passwords;
pub mod patch_window;
pub mod payroll;
pub mod pipeline;
pub mod plugin_credentials;
pub mod plugin_distribution;
pub mod plugin_health;
pub mod plugin_kv;
pub mod plugin_signing_keys;
pub mod plugin_surface;
pub mod plugins;
pub mod portal;
pub mod project_delivery;
pub mod projects;
pub mod provenance;
pub mod purchasing;
pub mod queue;
pub mod quotes;
pub mod rag;
pub mod reconcile;
pub mod recurring;
pub mod reply_snippets;
pub mod report_defs;
pub mod report_schedules;
pub mod retention;
pub mod retrieval;
pub mod revenue_history;
pub mod roles;
pub mod routing;
pub mod scheduling;
pub mod scheduling_links;
pub mod scorecards;
pub mod search;
pub mod search_pins;
pub mod secret_vault;
pub mod service_accounts;
pub mod settings;
pub mod share_links;
pub mod sign_offs;
pub mod sla;
pub mod stock;
pub mod tags;
pub mod tax;
pub mod taxonomy;
pub mod templates;
pub mod theme_packs;
pub mod ticket_links;
pub mod tickets;
pub mod time_audit;
pub mod time_categories;
pub mod timers;
pub mod tools;
pub mod transport_tls;
pub mod undo;
pub mod users;
pub mod vault_scale;
pub mod verification;
pub mod webhooks;
pub mod workflow_overrides;
pub mod workflow_runs;
pub mod workflow_schedules;
pub mod workflow_subjects;
pub mod workflow_tasks;
pub mod workflow_templates;
pub mod workspace;

use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool, Postgres, Transaction,
};
use std::str::FromStr;
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database: {0}")]
    Sql(#[from] sqlx::Error),
    /// A pool that could not open its first connection, with the refusal the
    /// single attempt underneath it gave. Distinct from [`DbError::Sql`]
    /// because `PoolTimedOut` carries no source: this variant exists so an
    /// operator reads "password authentication failed", not "pool timed out".
    #[error("database: {0}")]
    Connect(String),
    #[error("migration: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("row not found")]
    NotFound,
    /// Typed refusal from a guard inside a query module (e.g. mutating an
    /// already-billed cost line). The API layer maps this to 409.
    #[error("conflict: {0}")]
    Conflict(String),
    /// A stored value outside the closed vocabulary its column's CHECK allows.
    /// Reachable only when a migration and the code have drifted, so it is
    /// corruption rather than a caller error, and a 500 is the honest answer.
    #[error("corrupt row: {0}")]
    Corrupt(String),
}

impl DbError {
    /// Normalizes a raw driver error for typed matching: a `fetch_one`
    /// miss arrives as `Sql(RowNotFound)`, but every caller that branches
    /// on absence matches `DbError::NotFound` (e.g. the staged-plugin
    /// adopt's mint arm — Wave 34 lane 4 cross-lane fix). Idempotent on
    /// already-normalized values.
    pub fn normalized(self) -> Self {
        match self {
            DbError::Sql(sqlx::Error::RowNotFound) => DbError::NotFound,
            other => other,
        }
    }
}

pub type DbResult<T> = Result<T, DbError>;

/// Historical app-pool ceiling (Wave 49 lane R1). `docs/perf.md` §5 sized
/// the first instance against this number; it stays the default so no
/// existing deployment changes behaviour until an operator moves it.
pub const DEFAULT_POOL_MAX: u32 = 20;

/// Acquire timeout the app pool shipped with (`docs/perf.md` §5).
pub const DEFAULT_ACQUIRE_TIMEOUT_SECS: u64 = 10;

/// Prepared-statement cache capacity per connection default.
///
/// `64` is the bounded cache for an unpooled single-node deployment (the
/// common self-host and desktop shape): sqlx parses a statement once and
/// reuses its server-side name on that connection. A deployment behind a
/// transaction pooler MUST set `MARULA_DB_STATEMENT_CACHE=0` (the pooled
/// profiles and Helm chart do): the pooler's `DISCARD ALL` after every
/// transaction deallocates the name, and a cached name then fails at query
/// time. `docs/reference/connection-pooling.md` carries the measurement and
/// the trade.
pub const DEFAULT_STATEMENT_CACHE_CAPACITY: u32 = 64;

/// App-pool sizing knobs (Wave 49 lane R1).
///
/// Purpose: carry the pool ceiling and acquire timeout as data instead of
/// the literal `20` this module shipped. A second instance, a bigger box
/// or a tiny demo install each needs the ceiling to move without a code
/// edit; a session pooler (PgBouncer/pgcat) in front is the sanctioned way
/// to raise the fleet total past Postgres's `max_connections`.
///
/// Non-purpose: this type reads no environment. The app config owns the
/// env parse and its fail-closed posture, then hands the resolved value
/// here — which is also what the future deploy descriptor will emit.
#[derive(Debug, Clone, Copy)]
pub struct PoolConfig {
    /// Ceiling on simultaneous connections this pool will hold.
    pub max_connections: u32,
    /// How long a caller waits for a free connection before erroring.
    pub acquire_timeout: std::time::Duration,
    /// sqlx's per-connection prepared-statement cache capacity (Wave 52 lane
    /// P9). `0` disables it; see [`DEFAULT_STATEMENT_CACHE_CAPACITY`].
    pub statement_cache_capacity: u32,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_POOL_MAX,
            acquire_timeout: std::time::Duration::from_secs(DEFAULT_ACQUIRE_TIMEOUT_SECS),
            statement_cache_capacity: DEFAULT_STATEMENT_CACHE_CAPACITY,
        }
    }
}

/// Connects a pool with an explicit ceiling and timeout.
///
/// The URL is parsed into connect options rather than handed to
/// `PgPoolOptions::connect(&str)` so the statement-cache capacity travels
/// with the pool: a transaction pooler in front (`docs/reference/connection-pooling.md`)
/// makes a cross-transaction statement name unsafe.
pub async fn connect_with(url: &str, config: PoolConfig) -> DbResult<PgPool> {
    let options = connect_options(url, config.statement_cache_capacity)?;
    let target = target_of(&options);
    let attempt = PgPoolOptions::new()
        .max_connections(config.max_connections)
        .acquire_timeout(config.acquire_timeout)
        .connect_with(options.clone())
        .await;
    match attempt {
        Ok(pool) => Ok(pool),
        Err(sqlx::Error::PoolTimedOut) => {
            // A pool that cannot open its *first* connection reports only that
            // it ran out of time, and `PoolTimedOut` carries no source. The
            // refusal underneath — a wrong password, a closed port, a database
            // that is not there — is the part an operator can act on, so ask
            // once more without the pool and keep that answer. Wave 60 lane W60-6
            // spent a run guessing because this line read "pool timed out" with
            // Postgres healthy beside it.
            match tokio::time::timeout(
                config.acquire_timeout,
                <sqlx::PgConnection as sqlx::Connection>::connect_with(&options),
            )
            .await
            {
                Ok(Err(refusal)) => Err(DbError::Connect(format!(
                    "cannot open a connection to {target}: {refusal} \
                     (the pool waited {}s for its first connection)",
                    config.acquire_timeout.as_secs()
                ))),
                // The single attempt hung or succeeded, so the pool's verdict
                // is all that is known: report it with the host named, since a
                // bare timeout in a log is what this arm exists to prevent.
                _ => Err(DbError::Connect(format!(
                    "cannot open a connection to {target}: the attempt did not \
                     answer within {}s",
                    config.acquire_timeout.as_secs()
                ))),
            }
        }
        Err(other) => Err(DbError::Sql(other)),
    }
}

/// The host and database a connection is being made to, without credentials.
///
/// A diagnostic must be safe to paste into a log or an issue: the password and
/// the user name stay out of it, and the address stays in.
fn target_of(options: &PgConnectOptions) -> String {
    let database = options.get_database().unwrap_or("(default)");
    format!("{}:{}/{}", options.get_host(), options.get_port(), database)
}

/// Parses a Postgres URL and applies the statement-cache capacity.
///
/// Shared with the reporting pool so every pool this crate can build reads
/// the same knob from the same place.
pub fn connect_options(url: &str, statement_cache_capacity: u32) -> DbResult<PgConnectOptions> {
    let options = PgConnectOptions::from_str(url)?;
    Ok(options.statement_cache_capacity(statement_cache_capacity as usize))
}

/// Connects the app pool with the historical defaults ([`PoolConfig::default`]).
pub async fn connect(url: &str) -> DbResult<PgPool> {
    connect_with(url, PoolConfig::default()).await
}

/// Shipped migrations whose SQL is not the SQL a released installation
/// recorded. The list lives in `migrations/APPLIED_REWRITES` because
/// `scripts/check-migrations.sh` reads the same file — one authority, not two.
///
/// sqlx digests a migration file whole, comments included, and refuses to run
/// when an already-applied version differs from the file on disk. A prose sweep
/// on 2026-10-21 rewrote 53 files' comments, which made every installation
/// created before it fail with "migration N was previously applied but has been
/// modified" — the upgrade matrix caught it at version 11, the first rewritten
/// file. Version 70 is the other entry: its backfill referenced the loop record
/// it was filling, so the statement could only ever fail, and it did so on the
/// first installation that had an org at migrate time.
///
/// For these versions only, a recorded digest is normalised to the file on
/// disk before validation. An edit to any other migration still fails the
/// check, and the two guards — `rewritten_versions_*` below and the fixture
/// comparison in `scripts/check-migrations.sh` — keep this list honest.
const APPLIED_REWRITES: &str = include_str!("../migrations/APPLIED_REWRITES");

/// The manifest as `(version, reason)` pairs. Parsing is total: a malformed
/// line is a bug in a file this crate ships, and the test below refuses it.
fn rewritten_versions() -> Vec<(i64, String)> {
    APPLIED_REWRITES
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let (version, reason) = line.split_once(char::is_whitespace)?;
            Some((version.parse::<i64>().ok()?, reason.trim().to_string()))
        })
        .collect()
}

/// Rewrites the recorded digest of a [`COMMENT_ONLY_REWRITES`] version to the
/// digest of the file in this binary. A fresh installation has no
/// `_sqlx_migrations` table yet — the migrator creates it — so this is a no-op
/// there, and an installation already carrying the current digest is untouched.
async fn normalise_comment_only_checksums(conn: &mut sqlx::PgConnection) -> DbResult<()> {
    let table: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations')::text")
            .fetch_one(&mut *conn)
            .await?;
    if table.is_none() {
        return Ok(());
    }
    let migrator = sqlx::migrate!("./migrations");
    let rewritten: Vec<i64> = rewritten_versions()
        .into_iter()
        .map(|(version, _reason)| version)
        .collect();
    let mut repaired: Vec<i64> = Vec::new();
    for migration in migrator.migrations.iter() {
        if !rewritten.contains(&migration.version) {
            continue;
        }
        let changed = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = $1
              WHERE version = $2 AND checksum <> $1",
        )
        .bind(migration.checksum.to_vec())
        .bind(migration.version)
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if changed > 0 {
            repaired.push(migration.version);
        }
    }
    if !repaired.is_empty() {
        // One line, not 53: an operator should see that an upgrade normalised
        // the digests of comment-only rewrites, and which versions they were.
        tracing::info!(
            versions = ?repaired,
            "normalised the recorded checksums of comment-only rewritten migrations"
        );
    }
    Ok(())
}

/// Concurrent indexes built by `-- no-transaction` migrations. If a failed
/// concurrent build left one invalid, the migration that would create it is
/// still pending (or was already recorded applied), and `IF NOT EXISTS` alone
/// would skip the invalid leftover on retry. Repair those leftovers before
/// sqlx runs its migration list, using concurrent drop and rebuild so valid
/// existing indexes are untouched and neither step blocks table traffic.
struct ConcurrentIndex {
    version: i64,
    name: &'static str,
    table: &'static str,
    definition: &'static str,
}

const CONCURRENT_INDEXES: &[ConcurrentIndex] = &[
    ConcurrentIndex {
        version: 272,
        name: "idx_ticket_cost_lines_project",
        table: "ticket_cost_lines",
        definition: "ON ticket_cost_lines (org_id, project_id) WHERE project_id IS NOT NULL",
    },
    ConcurrentIndex {
        version: 273,
        name: "idx_stock_movements_project",
        table: "stock_movements",
        definition: "ON stock_movements (org_id, project_id) WHERE project_id IS NOT NULL",
    },
];

async fn repair_invalid_concurrent_indexes(conn: &mut sqlx::PgConnection) -> DbResult<()> {
    for index in CONCURRENT_INDEXES {
        let found: Option<(bool, String)> = sqlx::query_as(
            "SELECT i.indisvalid, t.relname \
               FROM pg_index i \
               JOIN pg_class c ON c.oid = i.indexrelid \
               JOIN pg_class t ON t.oid = i.indrelid \
               JOIN pg_namespace n ON n.oid = c.relnamespace \
              WHERE n.nspname = current_schema() AND c.relname = $1",
        )
        .bind(index.name)
        .fetch_optional(&mut *conn)
        .await?;
        match found {
            Some((false, ref table)) if table == index.table => {
                sqlx::query(&format!("DROP INDEX CONCURRENTLY IF EXISTS {}", index.name))
                    .execute(&mut *conn)
                    .await?;
            }
            Some(_) => continue,
            None => {
                // An interruption between the concurrent drop and create can
                // leave no index while the migration is already recorded. Only
                // recreate in that case; on a fresh database the pending
                // migration creates its own index.
                let migrations_table: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                       SELECT 1
                         FROM information_schema.tables t
                        WHERE t.table_schema = current_schema()
                          AND t.table_name = '_sqlx_migrations'
                     )",
                )
                .fetch_one(&mut *conn)
                .await?;
                if !migrations_table {
                    continue;
                }
                let migration_recorded: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                       SELECT 1 FROM _sqlx_migrations
                        WHERE version = $1 AND success
                     )",
                )
                .bind(index.version)
                .fetch_one(&mut *conn)
                .await?;
                if !migration_recorded {
                    continue;
                }
                let table_exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
                    .bind(index.table)
                    .fetch_one(&mut *conn)
                    .await?;
                if !table_exists {
                    continue;
                }
            }
        }
        sqlx::query(&format!(
            "CREATE INDEX CONCURRENTLY IF NOT EXISTS {} {}",
            index.name, index.definition
        ))
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Applies all pending migrations in filename order. Idempotent: applied
/// migrations are checksum-verified and skipped.
///
/// Serializes runners with a polling session advisory lock instead of sqlx's
/// built-in blocking `pg_advisory_lock`. A waiting runner's blocking
/// `SELECT pg_advisory_lock` holds an open snapshot, which deadlocks against
/// the holder's `CREATE INDEX CONCURRENTLY` migration (the concurrent build
/// waits for every older snapshot while the waiter waits for the lock).
/// `pg_try_advisory_lock` returns immediately and sleeps outside PostgreSQL, so
/// no waiter holds a snapshot while the index is built.
pub async fn run_migrations(pool: &PgPool) -> DbResult<()> {
    let mut conn = pool.acquire().await?;
    loop {
        let locked: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_lock(hashtextextended('core-db::run_migrations', 42))",
        )
        .fetch_one(&mut *conn)
        .await?;
        if locked {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let migrated = async {
        repair_invalid_concurrent_indexes(&mut conn).await?;
        normalise_comment_only_checksums(&mut conn).await?;
        let mut migrator = sqlx::migrate!("./migrations");
        migrator.locking = false;
        migrator.run_direct(&mut *conn).await?;
        Ok::<(), DbError>(())
    }
    .await;
    let _ =
        sqlx::query("SELECT pg_advisory_unlock(hashtextextended('core-db::run_migrations', 42))")
            .execute(&mut *conn)
            .await;
    drop(conn);
    migrated?;
    // Record the node catalogue release this build runs: a workflow
    // document can then say which release it was validated against, and
    // two builds claiming the same version with different declarations
    // stay detectable. It is BOOKKEEPING, not a schema invariant — the
    // migrations above are what make the database correct, so a failed pin
    // is logged and the boot continues rather than blaming the schema.
    // `record_pin` refuses to rewrite a recorded release anyway.
    if let Err(e) = record_catalogue_pin(pool).await {
        tracing::debug!(error = %e, "node catalogue pin not recorded");
    }
    Ok(())
}

async fn record_catalogue_pin(pool: &PgPool) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    node_registry::record_pin(
        &mut tx,
        core_domain::node_registry::CATALOGUE_VERSION,
        &core_domain::node_registry::catalogue_digest(),
        core_domain::node_registry::all().len() as i32,
        Some("core-db::run_migrations"),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The highest migration version embedded in THIS binary (compile-time);
/// the dev status surface reports it as the migration head.
pub fn migration_head() -> Option<i64> {
    sqlx::migrate!("./migrations")
        .migrations
        .iter()
        .map(|migration| migration.version)
        .max()
}

/// Binds the transaction to one org for RLS (`SET LOCAL` semantics: scoped
/// to the current transaction, auto-reset on commit/rollback).
pub async fn set_org(tx: &mut Transaction<'_, Postgres>, org_id: Uuid) -> DbResult<()> {
    sqlx::query("SELECT set_config('app.org_id', $1, true)")
        .bind(org_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Allows the append-only ledger guards to be dropped FOR THIS TRANSACTION.
///
/// The demo/reset tooling (and its tests) wipe an org by cascade, which walks
/// `stock_movements` and trips the append-only trigger. Tenant code never
/// calls this, so the ledger guarantee is unchanged; a forgotten call fails
/// closed. Migration 0119 defines the guard's side of this flag.
pub async fn set_dev_reset_bypass(tx: &mut Transaction<'_, Postgres>) -> DbResult<()> {
    sqlx::query("SELECT set_config('app.dev_reset_bypass', 'on', true)")
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Binds the transaction to one org AND one user. The extra `app.user_id`
/// GUC lets per-user RLS policies (settings) hide sibling users' rows even
/// inside a correctly-org-scoped transaction.
pub async fn set_org_and_user(
    tx: &mut Transaction<'_, Postgres>,
    org_id: Uuid,
    user_id: Uuid,
) -> DbResult<()> {
    sqlx::query("SELECT set_config('app.org_id', $1, true), set_config('app.user_id', $2, true)")
        .bind(org_id.to_string())
        .bind(user_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// CI gate helper: every user-data table (has org_id, not an RLS-internal
/// table) must carry at least one RLS policy. A migration adding a
/// policy-less table fails this query.
///
/// `relkind` is `('r', 'p')` and not `'r'` alone: a PARTITIONED TABLE reports
/// `'p'`, so converting a table to a partition (migration 0146 does this to
/// `auth_attempt_log`) would otherwise walk it out of the one gate that checks
/// it — the table would keep RLS only because someone remembered to re-enable
/// it on the new parent. The child partitions are `'r'` and are checked too,
/// which matters because a policy on the parent does not answer for a query
/// that targets a child directly.
pub async fn assert_rls_coverage(pool: &PgPool) -> DbResult<()> {
    let offenders: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT c.relname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'public'
          AND c.relkind IN ('r', 'p')
          AND EXISTS (
            SELECT 1 FROM information_schema.columns col
            WHERE col.table_schema = 'public'
              AND col.table_name = c.relname
              AND col.column_name = 'org_id'
          )
          AND c.relrowsecurity = false
        "#,
    )
    .fetch_all(pool)
    .await?;
    if offenders.is_empty() {
        Ok(())
    } else {
        Err(DbError::Sql(sqlx::Error::Configuration(
            format!("tables missing RLS: {offenders:?}").into(),
        )))
    }
}

#[cfg(test)]
mod pool_config_tests {
    use super::*;

    /// The default must stay the number `docs/perf.md` §5 sized the first
    /// instance against — moving it silently would invalidate that budget.
    #[test]
    fn default_pool_config_is_the_historical_ceiling() {
        let cfg = PoolConfig::default();
        assert_eq!(cfg.max_connections, DEFAULT_POOL_MAX);
        assert_eq!(DEFAULT_POOL_MAX, 20);
        assert_eq!(cfg.acquire_timeout.as_secs(), DEFAULT_ACQUIRE_TIMEOUT_SECS);
    }

    #[test]
    fn pool_config_is_overridable() {
        let cfg = PoolConfig {
            max_connections: 5,
            acquire_timeout: std::time::Duration::from_secs(2),
            statement_cache_capacity: 64,
        };
        assert_eq!(cfg.max_connections, 5);
        assert_eq!(cfg.acquire_timeout.as_secs(), 2);
        assert_eq!(cfg.statement_cache_capacity, 64);
        assert_ne!(cfg.max_connections, DEFAULT_POOL_MAX);
    }

    /// The unpooled default is the bounded cache; a deployment behind a
    /// transaction pooler overrides it to `0` (see
    /// [`DEFAULT_STATEMENT_CACHE_CAPACITY`]).
    #[test]
    fn default_pool_config_uses_the_bounded_statement_cache() {
        assert_eq!(PoolConfig::default().statement_cache_capacity, 64);
        assert_eq!(DEFAULT_STATEMENT_CACHE_CAPACITY, 64);
    }

    /// The knob has to reach sqlx's connect options, not just sit in the
    /// struct: this is the value a transaction pooler's
    /// `max_prepared_statements` is compared against.
    #[test]
    fn statement_cache_capacity_reaches_the_connect_options() {
        use sqlx::ConnectOptions;

        let capacity_of = |url: &str, capacity: u32| -> String {
            let options = connect_options(url, capacity).expect("parse");
            options
                .to_url_lossy()
                .query_pairs()
                .find(|(k, _)| k == "statement-cache-capacity")
                .map(|(_, v)| v.into_owned())
                .expect("connect options carry the capacity")
        };

        assert_eq!(capacity_of("postgres://u:p@127.0.0.1:1/db", 0), "0");
        assert_eq!(capacity_of("postgres://u:p@127.0.0.1:1/db", 64), "64");
    }

    /// The shipped compose URL ends in `sslmode=verify-full` and the CA path,
    /// and the parse has to keep both. A mode that degrades to `prefer` uses
    /// TLS when the server offers it and falls back silently when it does not,
    /// which is the shape a lost parameter takes with no error at all.
    #[test]
    fn the_tls_query_reaches_the_connect_options() {
        use sqlx::ConnectOptions;

        let options = connect_options(
            "postgres://u:p@postgres:5432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt",
            0,
        )
        .expect("parse");
        let url = options.to_url_lossy();
        let pairs: std::collections::BTreeMap<String, String> = url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(
            pairs.get("sslmode").map(String::as_str),
            Some("verify-full")
        );
        // sqlx serializes a certificate path with its `file:` scheme; the
        // parse accepts the plain path the compose URL carries.
        let root = pairs
            .get("sslrootcert")
            .expect("the root certificate survives");
        assert_eq!(
            root.trim_start_matches("file:").trim(),
            "/etc/marula/tls/ca.crt"
        );
    }

    /// Port 1 on loopback refuses instantly, so this is a refusal the pool will
    /// spend its whole acquire timeout retrying. The point of the assertion is
    /// that the operator is told *why*: `PoolTimedOut` alone is what made Wave
    /// 60 lane W60-6 guess for a day while Postgres was healthy beside it.
    #[tokio::test]
    async fn a_pool_that_cannot_connect_reports_the_refusal_and_the_target() {
        let config = PoolConfig {
            max_connections: 1,
            acquire_timeout: std::time::Duration::from_secs(2),
            ..PoolConfig::default()
        };
        let error = connect_with("postgres://marula:secret@127.0.0.1:1/marula", config)
            .await
            .expect_err("nothing listens on port 1");
        let message = error.to_string();
        assert!(
            matches!(error, DbError::Connect(_)),
            "a connect failure is its own variant, got {message}"
        );
        assert!(
            message.contains("127.0.0.1:1/marula"),
            "the message names the target: {message}"
        );
        assert!(
            !message.contains("secret") && !message.contains('@'),
            "the message carries no credential: {message}"
        );
    }

    /// The exemption manifest names real migrations, in order and once each,
    /// with a reason. A typo would silently leave an installation unfixed, and
    /// the normaliser only ever touches what it can match to an embedded
    /// migration.
    #[test]
    fn rewritten_versions_exist_sorted_and_carry_a_reason() {
        let migrator = sqlx::migrate!("./migrations");
        let embedded: Vec<i64> = migrator
            .migrations
            .iter()
            .map(|migration| migration.version)
            .collect();
        let entries = super::rewritten_versions();
        assert!(
            !entries.is_empty(),
            "the manifest must name at least the comment-only rewrites"
        );
        let mut previous = 0;
        for (version, reason) in entries {
            assert!(
                embedded.contains(&version),
                "version {version} in the manifest has no migration file"
            );
            assert!(
                version > previous,
                "the manifest must stay sorted and deduplicated"
            );
            assert!(
                !reason.is_empty(),
                "version {version} must say why it is exempt"
            );
            previous = version;
        }
    }
}
