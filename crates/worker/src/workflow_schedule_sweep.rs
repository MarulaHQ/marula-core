//! Workflow schedule sweep (issue #525).
//!
//! Claims due `workflow_schedules` slots on the existing `jobs` queue and
//! records the per-slot ledger. The claim is `FOR UPDATE SKIP LOCKED` inside
//! one transaction: the schedule advances, the ledger row is inserted
//! idempotently on `(schedule_id, slot)` and (for a current slot) one
//! `workflow.resume` job is enqueued with a slot-keyed dedupe key.
//!
//! Missed slots are SKIPPED, never replayed: when an outage crossed a later
//! occurrence the sweep records a `missed` ledger row and an outbox event,
//! and advances to the first future slot. There is no backlog burst.

use chrono::Utc;
use core_domain::entities::{Actor, AuditEvent};
use core_domain::events::types;
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::watch;
use uuid::Uuid;

/// Default seconds between schedule sweeps; matches the eval tick.
pub const DEFAULT_INTERVAL_SECS: u64 = 60;
/// How many due schedules one pass claims.
pub const CLAIM_BATCH: i64 = 50;

/// One sweep: claim due slots, write the ledger + events. Returns the
/// number of slots claimed.
pub async fn sweep_once(pool: &PgPool, batch_limit: i64) -> anyhow::Result<usize> {
    let mut tx = pool.begin().await?;
    let slots = core_db::workflow_schedules::claim_due(&mut tx, Utc::now(), batch_limit).await?;
    for slot in &slots {
        let (event_type, action) = if slot.fires {
            (types::WORKFLOW_SCHEDULE_FIRED, "workflow.schedule_fired")
        } else {
            (types::WORKFLOW_SCHEDULE_MISSED, "workflow.schedule_missed")
        };
        let payload = json!({
            "schedule_id": slot.schedule.id,
            "workflow_id": slot.schedule.workflow_id,
            "slot": slot.slot.to_rfc3339(),
            "next_run_at": slot.next_run_at.to_rfc3339(),
            "job_id": slot.job_id,
            "missed": !slot.fires,
        });
        core_db::outbox::insert(
            &mut tx,
            Uuid::now_v7(),
            slot.schedule.org_id,
            event_type,
            "workflow_schedule",
            Some(&slot.schedule.id.to_string()),
            &payload,
        )
        .await?;
        core_db::audit::insert(
            &mut *tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id: slot.schedule.org_id,
                actor: Actor::System,
                action: action.to_string(),
                entity_type: Some("workflow_schedule".into()),
                entity_id: Some(slot.schedule.id.to_string()),
                detail: payload,
                ip: None,
                occurred_at: Utc::now(),
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(slots.len())
}

/// Runs the schedule sweep until shutdown. Errors back off briefly and the
/// loop continues, matching the PM sweep.
pub async fn run_workflow_schedule_sweep(
    pool: PgPool,
    interval_secs: u64,
    shutdown: watch::Receiver<bool>,
) {
    let mut shutdown = shutdown;
    let interval = std::time::Duration::from_secs(interval_secs.max(5));
    tracing::info!(
        interval_secs = interval.as_secs(),
        "workflow schedule sweep started"
    );
    loop {
        if *shutdown.borrow() {
            break;
        }
        match sweep_once(&pool, CLAIM_BATCH).await {
            Ok(claimed) if claimed > 0 => {
                tracing::info!(claimed, "workflow schedule sweep claimed slots");
            }
            Ok(_) => {}
            Err(error) => {
                tracing::error!(%error, "workflow schedule sweep failed");
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = shutdown.changed() => { if *shutdown.borrow() { break; } }
        }
    }
    tracing::info!("workflow schedule sweep stopped");
}
