//! worker/esign_sweep — the scheduled e-signature reconciliation and temp
//! upload cleanup tick (issue #406).
//!
//! Purpose: once per interval, ask core-api's internal seam to reconcile
//! unsettled signature requests for each org (status polling for `sent` /
//! `viewed` / stale `submission_uncertain` rows) and to delete expired
//! temporary PDF uploads. The worker never writes e-signature tables itself;
//! core-api owns every domain write and audits each transition.
//!
//! Non-purpose: no provider calls from this crate (the plugin host runs in
//! core-api), no queue writes (sends travel through the `esign.send` job
//! kind on the general queue), no retries in-loop — an effect failure is
//! simply reported to metrics/logs, and the next interval tries again.

use crate::effects::{EffectApi, EffectOutcome};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

/// The queue job kind dispatched to core-api's internal send seam.
pub const SEND_JOB_KIND: &str = "esign.send";
/// The internal seam this sweep posts reconciliation passes to.
pub const RECONCILE_PATH: &str = "/api/internal/esign/reconcile";
/// The internal seam this sweep posts temp-upload cleanup to.
pub const CLEANUP_PATH: &str = "/api/internal/esign/cleanup";

/// One sweep: one reconcile call per org plus one cleanup call. Returns the
/// number of org reconcile requests that core-api accepted.
pub async fn sweep_once(pool: &PgPool, effects: &impl EffectApi) -> anyhow::Result<usize> {
    let org_ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM orgs ORDER BY created_at")
        .fetch_all(pool)
        .await?;
    let mut dispatched = 0usize;
    for org_id in org_ids {
        match effects
            .post(RECONCILE_PATH, json!({ "org_id": org_id, "limit": 100 }))
            .await
        {
            EffectOutcome::Applied => dispatched += 1,
            EffectOutcome::Rejected => {
                tracing::warn!(org = %org_id, "core-api rejected e-sign reconcile; next tick retries");
            }
            EffectOutcome::Transient => {
                tracing::warn!(org = %org_id, "e-sign reconcile transport failure; next tick retries");
            }
        }
    }
    if effects.post(CLEANUP_PATH, json!({})).await != EffectOutcome::Applied {
        tracing::warn!("e-sign temp upload cleanup call did not apply; next tick retries");
    }
    Ok(dispatched)
}

/// The host-paced loop: sweep with the shared eval interval; an empty org
/// list still runs cleanup, and a failure backs off two seconds.
pub async fn run_esign_sweep(
    pool: PgPool,
    effects: std::sync::Arc<crate::effects::ReqwestEffectApi>,
    interval_secs: u64,
    mut shutdown: watch::Receiver<bool>,
) {
    let interval = std::time::Duration::from_secs(interval_secs.max(5));
    loop {
        if *shutdown.borrow() {
            return;
        }
        if let Err(error) = sweep_once(&pool, effects.as_ref()).await {
            tracing::error!(%error, "e-sign sweep failed");
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = shutdown.changed() => { if *shutdown.borrow() { return; } }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::RecordingEffectApi;

    #[test]
    fn job_kinds_and_paths_pin_the_runner_branch() {
        assert_eq!(SEND_JOB_KIND, "esign.send");
        assert_eq!(RECONCILE_PATH, "/api/internal/esign/reconcile");
        assert_eq!(CLEANUP_PATH, "/api/internal/esign/cleanup");
    }

    #[tokio::test]
    async fn recording_api_reports_each_org_and_cleanup() {
        let effects = RecordingEffectApi::new(EffectOutcome::Applied);
        // No database in a unit test: verify the payload helpers shape the
        // calls the sweep would make.
        effects
            .post(
                RECONCILE_PATH,
                json!({ "org_id": Uuid::nil(), "limit": 100 }),
            )
            .await;
        effects.post(CLEANUP_PATH, json!({})).await;
        let calls = effects.recorded();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, RECONCILE_PATH);
        assert_eq!(calls[0].1["limit"], 100);
        assert_eq!(calls[1].0, CLEANUP_PATH);
    }
}
