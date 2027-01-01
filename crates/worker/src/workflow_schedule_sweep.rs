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

        // A missed slot belongs to a backup-verification schedule: record the
        // missed period and open its follow-up instead of silently losing the
        // compliance period. Replay-safe through the period/follow-up keys.
        if !slot.fires
            && slot.schedule.subject_kind.as_deref() == Some("client")
            && slot.schedule.subject_id.is_some()
            && core_db::backup_verification::workflow_uses_verification(
                &mut tx,
                slot.schedule.org_id,
                slot.schedule.workflow_id,
            )
            .await?
        {
            sqlx::query!("SAVEPOINT workflow_schedule_backup_followup")
                .execute(&mut *tx)
                .await?;
            let backup_result = async {
                let client_id = slot.schedule.subject_id.unwrap_or_default();
                let period_key = slot.slot.format("%Y-%m-%d").to_string();
                let due_at = slot.slot + chrono::Duration::hours(24);
                let inputs = core_db::workflow_schedules::get_inputs(
                    &mut tx,
                    slot.schedule.org_id,
                    slot.schedule.id,
                )
                .await
                .unwrap_or_else(|_| json!({}));
                let restore_every_n = inputs
                    .get("restore_check_every_n")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(4)
                    .clamp(1, 365);
                let candidate = [
                    "escalation_assignee_id",
                    "escalation_assignee",
                    "responsible_user_id",
                ]
                .iter()
                .find_map(|key| {
                    inputs
                        .get(*key)
                        .and_then(serde_json::Value::as_str)
                        .and_then(|raw| raw.parse::<Uuid>().ok())
                });
                let assignee = match candidate {
                    Some(id) => core_db::users::get_user(&mut *tx, slot.schedule.org_id, id)
                        .await
                        .ok()
                        .filter(|user| user.is_active)
                        .map(|user| user.id),
                    None => None,
                };
                let (period, _) = core_db::backup_verification::open_period(
                    &mut tx,
                    slot.schedule.org_id,
                    slot.schedule.workflow_id,
                    None,
                    client_id,
                    &period_key,
                    Some(slot.slot),
                    due_at,
                    restore_every_n,
                )
                .await?;
                if Utc::now() < due_at {
                    return Ok::<(), anyhow::Error>(());
                }
                if period.verification_result.is_none() {
                    let _ = core_db::backup_verification::ensure_followup(
                        &mut tx,
                        slot.schedule.org_id,
                        client_id,
                        Some(slot.schedule.workflow_id),
                        Some(period.id),
                        &period_key,
                        "missed",
                        &format!("Backup verification slot {period_key} was missed"),
                        assignee,
                        None,
                    )
                    .await?;
                }
                if period.restore_due && period.restore_result.is_none() {
                    let _ = core_db::backup_verification::ensure_followup(
                        &mut tx,
                        slot.schedule.org_id,
                        client_id,
                        Some(slot.schedule.workflow_id),
                        Some(period.id),
                        &period_key,
                        "restore_missed",
                        &format!("Restore check for period {period_key} was missed"),
                        assignee,
                        None,
                    )
                    .await?;
                }
                Ok(())
            }
            .await;
            match backup_result {
                Ok(()) => {
                    sqlx::query!("RELEASE SAVEPOINT workflow_schedule_backup_followup")
                        .execute(&mut *tx)
                        .await?;
                }
                Err(error) => {
                    tracing::warn!(
                        schedule_id = %slot.schedule.id,
                        %error,
                        "backup follow-up failed for one missed schedule slot"
                    );
                    sqlx::query!("ROLLBACK TO SAVEPOINT workflow_schedule_backup_followup")
                        .execute(&mut *tx)
                        .await?;
                    sqlx::query!("RELEASE SAVEPOINT workflow_schedule_backup_followup")
                        .execute(&mut *tx)
                        .await?;
                }
            }
        }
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
