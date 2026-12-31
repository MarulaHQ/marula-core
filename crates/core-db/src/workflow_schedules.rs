//! Workflow schedule persistence and the claim sweep (migration 0280).
//!
//! All statements are checked `sqlx::query!`/`query_as!` macros backed by the
//! offline `.sqlx` cache; no runtime SQL.
//!
//! Claiming is the report-schedule pattern adapted for workflow slots:
//! `FOR UPDATE SKIP LOCKED` picks due enabled schedules, the same
//! transaction inserts the per-slot ledger row (idempotent on
//! `(schedule_id, slot)`), enqueues one `workflow.resume` job through the
//! existing queue with a slot-keyed dedupe key, and advances
//! `next_run_at` to the first future slot. A missed slot (an outage that
//! crossed a later occurrence) is recorded as `missed` and skipped — never
//! replayed as a burst.

use crate::{DbError, DbResult};
use chrono::{DateTime, NaiveTime, Utc};
use core_domain::automations::AutomationSubjectKind;
use core_domain::retry::{attempt_limit_i32, Subsystem};
use core_domain::workflow_runs::WORKFLOW_RESUME_JOB;
use core_domain::workflow_schedules::{
    next_run_after, slot_is_current_or_missed, slot_key, ScheduleScopeKind, WorkflowScheduleSpec,
};
use serde_json::{json, Value};
use sqlx::{PgConnection, Postgres};
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ScheduleRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workflow_id: Uuid,
    pub name: String,
    pub cadence: String,
    pub time_of_day: NaiveTime,
    pub day_of_week: Option<i16>,
    pub day_of_month: Option<i16>,
    pub timezone: String,
    pub scope_kind: String,
    pub scope_key: String,
    pub subject_kind: Option<String>,
    pub subject_id: Option<Uuid>,
    pub enabled: bool,
    pub next_run_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl ScheduleRow {
    /// The domain spec this row carries; a bad stored shape is a corruption
    /// the sweep records rather than guesses.
    pub fn spec(&self) -> Result<WorkflowScheduleSpec, String> {
        WorkflowScheduleSpec::new(
            &self.cadence,
            &self.time_of_day.format("%H:%M:%S").to_string(),
            self.day_of_week,
            self.day_of_month,
            &self.timezone,
            &self.scope_kind,
            self.subject_kind.as_deref(),
            self.subject_id,
        )
        .map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone)]
pub struct ScheduleFields {
    pub workflow_id: Uuid,
    pub name: String,
    pub cadence: String,
    pub time_of_day: NaiveTime,
    pub day_of_week: Option<i16>,
    pub day_of_month: Option<i16>,
    pub timezone: String,
    pub scope_kind: String,
    pub scope_key: String,
    pub subject_kind: Option<String>,
    pub subject_id: Option<Uuid>,
    pub enabled: bool,
    pub next_run_at: DateTime<Utc>,
}

pub async fn insert(
    conn: &mut PgConnection,
    id: Uuid,
    org_id: Uuid,
    created_by: Uuid,
    fields: &ScheduleFields,
) -> DbResult<ScheduleRow> {
    let row = sqlx::query_as!(
        ScheduleRow,
        r#"INSERT INTO workflow_schedules
           (id, org_id, workflow_id, name, cadence, time_of_day, day_of_week, day_of_month,
            timezone, scope_kind, scope_key, subject_kind, subject_id, enabled, next_run_at, created_by)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)
         RETURNING id, org_id, workflow_id, name, cadence, time_of_day, day_of_week, day_of_month, timezone, scope_kind, scope_key, subject_kind, subject_id, enabled, next_run_at, last_run_at, last_error, created_by, created_at, updated_at"#,
        id,
        org_id,
        fields.workflow_id,
        fields.name.as_str(),
        fields.cadence.as_str(),
        fields.time_of_day,
        fields.day_of_week,
        fields.day_of_month,
        fields.timezone.as_str(),
        fields.scope_kind.as_str(),
        fields.scope_key.as_str(),
        fields.subject_kind.as_deref(),
        fields.subject_id,
        fields.enabled,
        fields.next_run_at,
        created_by
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(row)
}

pub async fn get(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<ScheduleRow> {
    let row = sqlx::query_as!(
        ScheduleRow,
        r#"SELECT id, org_id, workflow_id, name, cadence, time_of_day, day_of_week, day_of_month, timezone, scope_kind, scope_key, subject_kind, subject_id, enabled, next_run_at, last_run_at, last_error, created_by, created_at, updated_at
           FROM workflow_schedules WHERE org_id = $1 AND id = $2"#,
        org_id,
        id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    Ok(row)
}

/// Reads one schedule under a row lock so concurrent PATCH/DELETE handlers
/// serialize before computing next_run_at and the replacement field set.
pub async fn get_for_update(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<ScheduleRow> {
    let row = sqlx::query_as!(
        ScheduleRow,
        r#"SELECT id, org_id, workflow_id, name, cadence, time_of_day, day_of_week, day_of_month, timezone, scope_kind, scope_key, subject_kind, subject_id, enabled, next_run_at, last_run_at, last_error, created_by, created_at, updated_at
           FROM workflow_schedules WHERE org_id = $1 AND id = $2 FOR UPDATE"#,
        org_id,
        id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    Ok(row)
}

pub async fn list_for_org(conn: &mut PgConnection, org_id: Uuid) -> DbResult<Vec<ScheduleRow>> {
    let rows = sqlx::query_as!(
        ScheduleRow,
        r#"SELECT id, org_id, workflow_id, name, cadence, time_of_day, day_of_week, day_of_month, timezone, scope_kind, scope_key, subject_kind, subject_id, enabled, next_run_at, last_run_at, last_error, created_by, created_at, updated_at
           FROM workflow_schedules
           WHERE org_id = $1 ORDER BY workflow_id, scope_key, id"#,
        org_id
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows)
}

pub async fn list_for_workflow(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
) -> DbResult<Vec<ScheduleRow>> {
    let rows = sqlx::query_as!(
        ScheduleRow,
        r#"SELECT id, org_id, workflow_id, name, cadence, time_of_day, day_of_week, day_of_month, timezone, scope_kind, scope_key, subject_kind, subject_id, enabled, next_run_at, last_run_at, last_error, created_by, created_at, updated_at
           FROM workflow_schedules
           WHERE org_id = $1 AND workflow_id = $2 ORDER BY scope_key, id"#,
        org_id,
        workflow_id
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows)
}

pub async fn update(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    fields: &ScheduleFields,
) -> DbResult<ScheduleRow> {
    let row = sqlx::query_as!(
        ScheduleRow,
        r#"UPDATE workflow_schedules
           SET name = $3, cadence = $4, time_of_day = $5, day_of_week = $6, day_of_month = $7,
               timezone = $8, scope_kind = $9, scope_key = $10, subject_kind = $11,
               subject_id = $12, enabled = $13, next_run_at = $14, updated_at = now()
           WHERE org_id = $1 AND id = $2
           RETURNING id, org_id, workflow_id, name, cadence, time_of_day, day_of_week, day_of_month, timezone, scope_kind, scope_key, subject_kind, subject_id, enabled, next_run_at, last_run_at, last_error, created_by, created_at, updated_at"#,
        org_id,
        id,
        fields.name.as_str(),
        fields.cadence.as_str(),
        fields.time_of_day,
        fields.day_of_week,
        fields.day_of_month,
        fields.timezone.as_str(),
        fields.scope_kind.as_str(),
        fields.scope_key.as_str(),
        fields.subject_kind.as_deref(),
        fields.subject_id,
        fields.enabled,
        fields.next_run_at
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)?;
    Ok(row)
}

/// Typed per-schedule inputs added by migration 0289. Runtime SQL: the new
/// column postdates the pinned `.sqlx` cache, which regenerates in the
/// approved gate step, and keeping these reads runtime preserves the checked
/// queries already generated for this module.
pub async fn get_inputs(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<Value> {
    let raw: Option<Value> =
        sqlx::query_scalar("SELECT inputs FROM workflow_schedules WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
    raw.ok_or(DbError::NotFound)
}

pub async fn set_inputs(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    inputs: &Value,
) -> DbResult<()> {
    let res = sqlx::query(
        "UPDATE workflow_schedules SET inputs = $3, updated_at = now()
          WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(id)
    .bind(inputs)
    .execute(&mut *conn)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

pub async fn delete(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<()> {
    let res = sqlx::query!(
        "DELETE FROM workflow_schedules WHERE org_id = $1 AND id = $2",
        org_id,
        id
    )
    .execute(&mut *conn)
    .await?;
    if res.rows_affected() == 0 {
        return Err(DbError::NotFound);
    }
    Ok(())
}

/// One schedule slot claimed by the sweep, for the worker to narrate and
/// emit the corresponding outbox event.
#[derive(Debug, Clone)]
pub struct ClaimedSlot {
    pub schedule: ScheduleRow,
    pub slot: DateTime<Utc>,
    pub fires: bool,
    pub next_run_at: DateTime<Utc>,
    pub job_id: Option<Uuid>,
    pub ledger_id: Uuid,
}

/// Claims due schedule slots inside the caller's transaction. The caller
/// commits, then emits outbox events for the returned slots (the job and
/// the ledger row are already durable through the queue table).
pub async fn claim_due(
    conn: &mut PgConnection,
    now: DateTime<Utc>,
    batch_limit: i64,
) -> DbResult<Vec<ClaimedSlot>> {
    let limit = batch_limit.clamp(1, 200);
    let rows = sqlx::query_as!(
        ScheduleRow,
        r#"SELECT s.id, s.org_id, s.workflow_id, s.name, s.cadence, s.time_of_day,
                  s.day_of_week, s.day_of_month, s.timezone, s.scope_kind, s.scope_key,
                  s.subject_kind, s.subject_id, s.enabled, s.next_run_at, s.last_run_at,
                  s.last_error, s.created_by, s.created_at, s.updated_at
           FROM workflow_schedules s
           WHERE s.enabled AND s.next_run_at <= $1
             AND EXISTS (
               SELECT 1 FROM automation_rules r
               WHERE r.id = s.workflow_id AND r.enabled AND r.definition IS NOT NULL
                 AND r.trigger_event = 'trigger.schedule'
             )
           ORDER BY s.next_run_at, s.id
           LIMIT $2
           FOR UPDATE OF s SKIP LOCKED"#,
        now,
        limit
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::new();
    for schedule in rows {
        let spec = match schedule.spec() {
            Ok(spec) => spec,
            Err(detail) => {
                sqlx::query!(
                    "UPDATE workflow_schedules SET last_error = $3, updated_at = now()
                     WHERE org_id = $1 AND id = $2",
                    schedule.org_id,
                    schedule.id,
                    format!("invalid schedule spec: {detail}")
                )
                .execute(&mut *conn)
                .await?;
                continue;
            }
        };
        let slot = slot_key(schedule.next_run_at);
        let (fires, next_future) = match slot_is_current_or_missed(&spec, slot, now) {
            Ok(v) => v,
            Err(error) => {
                sqlx::query!(
                    "UPDATE workflow_schedules SET last_error = $3, updated_at = now()
                     WHERE org_id = $1 AND id = $2",
                    schedule.org_id,
                    schedule.id,
                    format!("cadence math failed: {error}")
                )
                .execute(&mut *conn)
                .await?;
                continue;
            }
        };
        let ledger_id = Uuid::now_v7();
        let inserted = sqlx::query_scalar!(
            r#"INSERT INTO workflow_schedule_runs
                 (id, org_id, schedule_id, workflow_id, slot, status)
               VALUES ($1, $2, $3, $4, $5, $6)
               ON CONFLICT (schedule_id, slot) DO NOTHING
               RETURNING id"#,
            ledger_id,
            schedule.org_id,
            schedule.id,
            schedule.workflow_id,
            slot,
            if fires { "started" } else { "missed" }
        )
        .fetch_optional(&mut *conn)
        .await?;

        let mut job_id = None;
        if inserted.is_some() && fires {
            let schedule_inputs = get_inputs(&mut *conn, schedule.org_id, schedule.id).await?;
            let payload = json!({
                "op": "start",
                "rule_id": schedule.workflow_id,
                "trigger_kind": "schedule",
                "schedule_id": schedule.id,
                "schedule_slot": slot.to_rfc3339(),
                "subject_kind": schedule.subject_kind.as_deref().unwrap_or("organization"),
                "subject_id": schedule.subject_id,
                "inputs": schedule_inputs,
            });
            let dedupe_key = format!("workflow.schedule:{}:{}", schedule.id, slot.timestamp());
            let new_job = crate::queue::NewJob {
                org_id: schedule.org_id,
                kind: WORKFLOW_RESUME_JOB.to_string(),
                payload,
                max_attempts: attempt_limit_i32(Subsystem::Queue),
            };
            job_id = crate::queue::enqueue_deduped(&mut *conn, &new_job, &dedupe_key).await?;
            if let Some(job_id) = job_id {
                sqlx::query!(
                    "UPDATE workflow_schedule_runs SET job_id = $3
                     WHERE org_id = $1 AND id = $2",
                    schedule.org_id,
                    ledger_id,
                    job_id
                )
                .execute(&mut *conn)
                .await?;
            }
        }
        sqlx::query!(
            "UPDATE workflow_schedules
             SET next_run_at = $3,
                 last_run_at = CASE WHEN $4 THEN $5 ELSE last_run_at END,
                 last_error = NULL,
                 updated_at = now()
             WHERE org_id = $1 AND id = $2",
            schedule.org_id,
            schedule.id,
            next_future,
            fires,
            now
        )
        .execute(&mut *conn)
        .await?;
        if inserted.is_some() {
            out.push(ClaimedSlot {
                schedule,
                slot,
                fires,
                next_run_at: next_future,
                job_id,
                ledger_id,
            });
        }
    }
    Ok(out)
}

/// Record the run a schedule slot started, once the worker has created the
/// run row (optional bookkeeping; slot idempotency does not depend on it).
pub async fn attach_run_to_slot(
    conn: &mut PgConnection,
    org_id: Uuid,
    schedule_id: Uuid,
    slot: DateTime<Utc>,
    run_id: Uuid,
) -> DbResult<()> {
    sqlx::query!(
        "UPDATE workflow_schedule_runs SET run_id = $4
         WHERE org_id = $1 AND schedule_id = $2 AND slot = $3",
        org_id,
        schedule_id,
        slot_key(slot),
        run_id
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The schedule ledger for one schedule, newest slot first.
pub async fn list_slot_runs(
    conn: &mut PgConnection,
    org_id: Uuid,
    schedule_id: Uuid,
    limit: i64,
) -> DbResult<Vec<Value>> {
    let rows = sqlx::query!(
        "SELECT id, slot, status, run_id, job_id, error, created_at
         FROM workflow_schedule_runs
         WHERE org_id = $1 AND schedule_id = $2
         ORDER BY slot DESC LIMIT $3",
        org_id,
        schedule_id,
        limit.clamp(1, 200)
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            json!({
                "id": row.id,
                "slot": row.slot,
                "status": row.status,
                "run_id": row.run_id,
                "job_id": row.job_id,
                "error": row.error,
                "created_at": row.created_at,
            })
        })
        .collect())
}

/// Convenience for tests/CLI: the next occurrence of a stored schedule.
pub fn preview_next(schedule: &ScheduleRow, after: DateTime<Utc>) -> Result<DateTime<Utc>, String> {
    let spec = schedule.spec()?;
    next_run_after(&spec, after).map_err(|e| e.to_string())
}

/// Parse a stored subject kind back to the closed vocabulary.
pub fn subject_kind_of(schedule: &ScheduleRow) -> Option<AutomationSubjectKind> {
    schedule
        .subject_kind
        .as_deref()
        .and_then(AutomationSubjectKind::parse)
}

/// Helper for the API: the scope kind as a typed value.
pub fn scope_kind_of(schedule: &ScheduleRow) -> Option<ScheduleScopeKind> {
    ScheduleScopeKind::parse(&schedule.scope_kind)
}

/// Expose the Postgres generic type for imports.
pub type Pg = Postgres;

/// Purges one org's schedule-slot ledger rows older than its run-retention
/// window. Schedule history follows the same `workflow.run_retention_days`
/// setting as the run ledger; the schedule itself and its `last_run_at` stay.
pub async fn purge_expired(conn: &mut PgConnection, org_id: Uuid, days: i64) -> DbResult<u64> {
    let res = sqlx::query!(
        "DELETE FROM workflow_schedule_runs
         WHERE org_id = $1
           AND created_at < now() - make_interval(days => $2::int)",
        org_id,
        days.clamp(0, i64::from(i32::MAX)) as i32
    )
    .execute(&mut *conn)
    .await?;
    Ok(res.rows_affected())
}

/// Purges every org's expired schedule ledger rows against its own window,
/// the same one-statement shape as the run-ledger sweep.
pub async fn purge_expired_everywhere(
    executor: impl sqlx::Executor<'_, Database = Postgres>,
) -> DbResult<u64> {
    let res = sqlx::query!(
        "DELETE FROM workflow_schedule_runs x
         WHERE x.created_at < now() - make_interval(days => COALESCE(
             (SELECT CASE
                       WHEN s.value #>> '{}' ~ '^[0-9]+$' THEN (s.value #>> '{}')::int
                     END
                FROM settings s
               WHERE s.org_id = x.org_id AND s.scope = 'org' AND s.key = $1),
             $2::int))",
        core_domain::workflow_runs::RUN_RETENTION_KEY,
        crate::workflow_runs::retention_default_days().clamp(0, i64::from(i32::MAX)) as i32
    )
    .execute(executor)
    .await?;
    Ok(res.rows_affected())
}
