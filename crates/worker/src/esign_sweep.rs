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
/// Requests reconciled per org per sweep. Each request can spend up to one
/// 15 s status poll plus a 15 s PDF download and an optional 15 s certificate
/// download (45 s worst case); three requests stay inside the 180 s effect
/// timeout so the handler finishes rather than being cancelled mid-batch.
pub const RECONCILE_BATCH_LIMIT: u32 = 3;

/// Dispatches one reconcile call per org and then the cleanup call, checking
/// the shutdown flag before every new call so a shutdown during the first
/// organization stops the remaining calls. Returns the number of org reconcile
/// requests accepted by core-api.
pub(crate) async fn dispatch_sweep(
    org_ids: &[Uuid],
    effects: &impl EffectApi,
    shutdown: Option<&watch::Receiver<bool>>,
) -> usize {
    let stopping = || shutdown.is_some_and(|rx| *rx.borrow());
    let mut dispatched = 0usize;
    for org_id in org_ids {
        if stopping() {
            return dispatched;
        }
        match effects
            .post(
                RECONCILE_PATH,
                json!({ "org_id": org_id, "limit": RECONCILE_BATCH_LIMIT }),
            )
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
    if stopping() {
        return dispatched;
    }
    if effects.post(CLEANUP_PATH, json!({})).await != EffectOutcome::Applied {
        tracing::warn!("e-sign temp upload cleanup call did not apply; next tick retries");
    }
    dispatched
}

/// One sweep: one reconcile call per org plus one cleanup call. Returns the
/// number of org reconcile requests that core-api accepted.
pub async fn sweep_once(
    pool: &PgPool,
    effects: &impl EffectApi,
    shutdown: Option<&watch::Receiver<bool>>,
) -> anyhow::Result<usize> {
    // Catalog-style deployment sweep over orgs; each reconcile call is
    // scoped to the org inside core-api.
    let org_ids: Vec<Uuid> = sqlx::query_scalar!(r#"SELECT id FROM orgs ORDER BY created_at"#)
        .fetch_all(pool)
        .await?;
    Ok(dispatch_sweep(&org_ids, effects, shutdown).await)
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
        if let Err(error) = sweep_once(&pool, effects.as_ref(), Some(&shutdown)).await {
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
    use serde_json::Value;

    #[test]
    fn job_kinds_and_paths_pin_the_runner_branch() {
        assert_eq!(SEND_JOB_KIND, "esign.send");
        assert_eq!(RECONCILE_PATH, "/api/internal/esign/reconcile");
        assert_eq!(CLEANUP_PATH, "/api/internal/esign/cleanup");
    }

    struct ScriptedEffects {
        calls: std::sync::Mutex<Vec<(&'static str, Value)>>,
        outcome: EffectOutcome,
    }

    impl EffectApi for ScriptedEffects {
        async fn post(&self, path: &'static str, body: Value) -> EffectOutcome {
            let mut calls = self.calls.lock().expect("calls");
            calls.push((path, body));
            if path == CLEANUP_PATH {
                EffectOutcome::Applied
            } else if calls.len() == 2 {
                self.outcome
            } else {
                EffectOutcome::Applied
            }
        }
    }

    #[tokio::test]
    async fn sweep_dispatches_every_org_and_cleanup_even_after_errors() {
        let org_a = Uuid::from_u128(1);
        let org_b = Uuid::from_u128(2);
        let effects = ScriptedEffects {
            calls: std::sync::Mutex::new(Vec::new()),
            outcome: EffectOutcome::Transient,
        };
        let dispatched = dispatch_sweep(&[org_a, org_b], &effects, None).await;
        assert_eq!(dispatched, 1, "only the accepted org counts as dispatched");
        let calls = effects.calls.lock().expect("calls").clone();
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert_eq!(calls[0].0, RECONCILE_PATH);
        assert_eq!(calls[0].1["org_id"], json!(org_a));
        assert_eq!(calls[1].1["org_id"], json!(org_b));
        assert_eq!(calls[2].0, CLEANUP_PATH);

        // Empty org list still runs cleanup.
        let empty = ScriptedEffects {
            calls: std::sync::Mutex::new(Vec::new()),
            outcome: EffectOutcome::Rejected,
        };
        assert_eq!(dispatch_sweep(&[], &empty, None).await, 0);
        let calls = empty.calls.lock().expect("calls").clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, CLEANUP_PATH);

        // Shutdown before the sweep starts dispatches nothing.
        let (tx, rx) = watch::channel(false);
        tx.send(true).expect("shutdown");
        let stopped = ScriptedEffects {
            calls: std::sync::Mutex::new(Vec::new()),
            outcome: EffectOutcome::Applied,
        };
        assert_eq!(
            dispatch_sweep(&[org_a, org_b], &stopped, Some(&rx)).await,
            0
        );
        assert!(stopped.calls.lock().expect("calls").is_empty());
    }
}
