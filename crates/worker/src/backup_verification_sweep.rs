//! Backup verification overdue sweep (issue #414).
//!
//! Runs from the worker's housekeeping loop. For each org, every verification
//! period whose due date passed without a result opens at most one `missed`
//! follow-up; a period whose restore check is due and missing opens one
//! `restore_missed` follow-up. The unique key on
//! (org, client, period, failure kind) makes replays and concurrent sweeps
//! idempotent. Overdue detection is entirely worker-side.

use chrono::Utc;
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

pub const DEFAULT_INTERVAL_SECS: u64 = 60;
pub const SWEEP_BATCH: i64 = 100;

pub async fn sweep_once(pool: &PgPool) -> anyhow::Result<usize> {
    // Runtime query on the worker's cross-org posture: the sweep enumerates
    // orgs before entering each org-bound transaction, so no RLS-scoped query
    // can express it.
    let org_ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM orgs ORDER BY created_at")
        .fetch_all(pool)
        .await?;
    let now = Utc::now();
    let mut created = 0usize;
    for org_id in org_ids {
        let mut tx = pool.begin().await?;
        if let Err(error) = core_db::set_org(&mut tx, org_id).await {
            tracing::warn!(%org_id, %error, "backup verification sweep scope failed");
            continue;
        }
        match core_db::backup_verification::sweep_overdue_for_org(&mut tx, org_id, now, SWEEP_BATCH)
            .await
        {
            Ok(n) => {
                tx.commit().await?;
                created += n;
            }
            Err(error) => {
                tracing::warn!(%org_id, %error, "backup verification sweep failed for org");
            }
        }
    }
    Ok(created)
}

pub async fn run_backup_verification_sweep(
    pool: PgPool,
    interval_secs: u64,
    shutdown: watch::Receiver<bool>,
) {
    let mut shutdown = shutdown;
    let interval = std::time::Duration::from_secs(interval_secs.max(5));
    tracing::info!(
        interval_secs = interval.as_secs(),
        "backup verification sweep started"
    );
    loop {
        if *shutdown.borrow() {
            break;
        }
        match sweep_once(&pool).await {
            Ok(n) if n > 0 => {
                tracing::info!(followups = n, "backup verification sweep opened follow-ups");
            }
            Ok(_) => {}
            Err(error) => {
                tracing::error!(%error, "backup verification sweep failed");
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = shutdown.changed() => { if *shutdown.borrow() { break; } }
        }
    }
    tracing::info!("backup verification sweep stopped");
}
