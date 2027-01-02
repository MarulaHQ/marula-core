//! Patch-window preparation persistence (issue #416).
//!
//! Query style: runtime `sqlx::query`/`query_as` statements, because the two
//! tables arrive in migration 0295 and are not in the committed offline
//! `.sqlx` cache; the migration note beside the workflow-template module
//! records the same reason for its studio tables. Every call runs inside the
//! caller's org-bound transaction (RLS via `set_org`).

use crate::{DbError, DbResult};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PatchWindowRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workflow_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub client_id: Uuid,
    pub window_key: String,
    pub slot: Option<DateTime<Utc>>,
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub timezone: String,
    pub lead_time_hours: i32,
    pub scope: Option<String>,
    pub site_ids: Value,
    pub responsible_user_id: Option<Uuid>,
    pub responsible_team: Option<String>,
    pub maintenance_note: Option<String>,
    pub status: String,
    pub conflicts: Value,
    pub risks: Value,
    pub has_conflicts: bool,
    pub schedule_confirmed_at: Option<DateTime<Utc>>,
    pub schedule_confirmed_by: Option<Uuid>,
    pub conflict_acknowledged: bool,
    pub conflict_acknowledged_at: Option<DateTime<Utc>>,
    pub conflict_acknowledged_by: Option<Uuid>,
    pub confirm_notes: Option<String>,
    pub risks_reviewed_at: Option<DateTime<Utc>>,
    pub risks_reviewed_by: Option<Uuid>,
    pub risk_notes: Option<String>,
    pub risk_links: Option<String>,
    pub notice_state: String,
    pub notice_detail: Option<String>,
    pub notice_sent_at: Option<DateTime<Utc>>,
    pub work_project_id: Option<Uuid>,
    pub work_task_ids: Value,
    pub work_lined_up_at: Option<DateTime<Utc>>,
    pub work_lined_up_by: Option<Uuid>,
    pub outcome: Option<String>,
    pub outcome_notes: Option<String>,
    pub outcome_evidence: Option<String>,
    pub follow_up_needed: bool,
    pub follow_up_task_id: Option<Uuid>,
    pub outcome_recorded_by: Option<Uuid>,
    pub outcome_recorded_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct PatchNotificationRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub window_id: Uuid,
    pub contact_id: Option<Uuid>,
    pub email: String,
    pub status: String,
    pub email_message_id: Option<Uuid>,
    pub detail: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const WINDOW_COLS: &str = "id, org_id, workflow_id, run_id, client_id, window_key, slot, \
    window_start, window_end, timezone, lead_time_hours, scope, site_ids, responsible_user_id, \
    responsible_team, maintenance_note, status, conflicts, risks, has_conflicts, \
    schedule_confirmed_at, schedule_confirmed_by, conflict_acknowledged, \
    conflict_acknowledged_at, conflict_acknowledged_by, confirm_notes, risks_reviewed_at, \
    risks_reviewed_by, risk_notes, risk_links, notice_state, notice_detail, notice_sent_at, \
    work_project_id, work_task_ids, work_lined_up_at, work_lined_up_by, outcome, outcome_notes, \
    outcome_evidence, follow_up_needed, follow_up_task_id, outcome_recorded_by, \
    outcome_recorded_at, created_by, created_at, updated_at";

const NOTIFICATION_COLS: &str = "id, org_id, window_id, contact_id, email, status, \
    email_message_id, detail, created_at, updated_at";

/// Fields written when a run opens its patch window.
pub struct NewPatchWindow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workflow_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub client_id: Uuid,
    pub window_key: String,
    pub slot: Option<DateTime<Utc>>,
    pub window_start: DateTime<Utc>,
    pub window_end: DateTime<Utc>,
    pub timezone: String,
    pub lead_time_hours: i32,
    pub scope: Option<String>,
    pub site_ids: Value,
    pub responsible_user_id: Option<Uuid>,
    pub responsible_team: Option<String>,
    pub maintenance_note: Option<String>,
    pub conflicts: Value,
    pub risks: Value,
    pub has_conflicts: bool,
    pub created_by: Option<Uuid>,
}

/// Opens a window idempotently for one run (or one window key). A replay
/// returns the existing row and `false`.
pub async fn open_window(
    conn: &mut PgConnection,
    w: &NewPatchWindow,
) -> DbResult<(PatchWindowRow, bool)> {
    let sql = format!(
        r#"INSERT INTO patch_windows
             (id, org_id, workflow_id, run_id, client_id, window_key, slot, window_start,
              window_end, timezone, lead_time_hours, scope, site_ids, responsible_user_id,
              responsible_team, maintenance_note, conflicts, risks, has_conflicts, created_by)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)
           ON CONFLICT DO NOTHING
           RETURNING {WINDOW_COLS}"#
    );
    let inserted = sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(w.id)
        .bind(w.org_id)
        .bind(w.workflow_id)
        .bind(w.run_id)
        .bind(w.client_id)
        .bind(&w.window_key)
        .bind(w.slot)
        .bind(w.window_start)
        .bind(w.window_end)
        .bind(&w.timezone)
        .bind(w.lead_time_hours)
        .bind(&w.scope)
        .bind(&w.site_ids)
        .bind(w.responsible_user_id)
        .bind(&w.responsible_team)
        .bind(&w.maintenance_note)
        .bind(&w.conflicts)
        .bind(&w.risks)
        .bind(w.has_conflicts)
        .bind(w.created_by)
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(row) = inserted {
        return Ok((row, true));
    }
    let existing = if let Some(run_id) = w.run_id {
        find_window_for_run(&mut *conn, w.org_id, run_id).await?
    } else {
        None
    };
    let existing = match existing {
        Some(row) => Some(row),
        None => {
            find_window_by_key(
                &mut *conn,
                w.org_id,
                w.workflow_id,
                w.client_id,
                &w.window_key,
            )
            .await?
        }
    };
    match existing {
        Some(row) => Ok((row, false)),
        None => Err(DbError::Conflict(
            "patch window could not be opened for this run".into(),
        )),
    }
}

pub async fn get_window(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<PatchWindowRow> {
    let sql = format!("SELECT {WINDOW_COLS} FROM patch_windows WHERE org_id = $1 AND id = $2");
    sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn get_window_for_update(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
) -> DbResult<PatchWindowRow> {
    let sql =
        format!("SELECT {WINDOW_COLS} FROM patch_windows WHERE org_id = $1 AND id = $2 FOR UPDATE");
    sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn find_window_for_run(
    conn: &mut PgConnection,
    org_id: Uuid,
    run_id: Uuid,
) -> DbResult<Option<PatchWindowRow>> {
    let sql = format!("SELECT {WINDOW_COLS} FROM patch_windows WHERE org_id = $1 AND run_id = $2");
    Ok(sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(run_id)
        .fetch_optional(&mut *conn)
        .await?)
}

pub async fn find_window_for_run_for_update(
    conn: &mut PgConnection,
    org_id: Uuid,
    run_id: Uuid,
) -> DbResult<Option<PatchWindowRow>> {
    let sql = format!(
        "SELECT {WINDOW_COLS} FROM patch_windows WHERE org_id = $1 AND run_id = $2 FOR UPDATE"
    );
    Ok(sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(run_id)
        .fetch_optional(&mut *conn)
        .await?)
}

pub async fn find_window_by_key(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Option<Uuid>,
    client_id: Uuid,
    window_key: &str,
) -> DbResult<Option<PatchWindowRow>> {
    let sql = format!(
        "SELECT {WINDOW_COLS} FROM patch_windows
          WHERE org_id = $1 AND workflow_id IS NOT DISTINCT FROM $2
            AND client_id = $3 AND window_key = $4"
    );
    Ok(sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(workflow_id)
        .bind(client_id)
        .bind(window_key)
        .fetch_optional(&mut *conn)
        .await?)
}

pub async fn list_client_windows(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    limit: i64,
) -> DbResult<Vec<PatchWindowRow>> {
    let sql = format!(
        "SELECT {WINDOW_COLS} FROM patch_windows
          WHERE org_id = $1 AND client_id = $2
          ORDER BY window_start DESC, id DESC LIMIT $3"
    );
    Ok(sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(client_id)
        .bind(limit.clamp(1, 200))
        .fetch_all(&mut *conn)
        .await?)
}

pub async fn confirm_window(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    actor_id: Uuid,
    acknowledged: bool,
    notes: Option<&str>,
) -> DbResult<PatchWindowRow> {
    let sql = format!(
        r#"UPDATE patch_windows
              SET status = CASE WHEN status = 'prep' THEN 'confirmed' ELSE status END,
                  schedule_confirmed_at = COALESCE(schedule_confirmed_at, now()),
                  schedule_confirmed_by = COALESCE(schedule_confirmed_by, $3),
                  conflict_acknowledged = conflict_acknowledged OR $4,
                  conflict_acknowledged_at = CASE
                      WHEN $4 AND conflict_acknowledged_at IS NULL THEN now()
                      ELSE conflict_acknowledged_at END,
                  conflict_acknowledged_by = CASE
                      WHEN $4 AND conflict_acknowledged_by IS NULL THEN $3
                      ELSE conflict_acknowledged_by END,
                  confirm_notes = COALESCE($5, confirm_notes),
                  updated_at = now()
            WHERE org_id = $1 AND id = $2
            RETURNING {WINDOW_COLS}"#
    );
    sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(actor_id)
        .bind(acknowledged)
        .bind(notes)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn review_risks(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    actor_id: Uuid,
    notes: Option<&str>,
    links: Option<&str>,
) -> DbResult<PatchWindowRow> {
    let sql = format!(
        r#"UPDATE patch_windows
              SET risks_reviewed_at = COALESCE(risks_reviewed_at, now()),
                  risks_reviewed_by = COALESCE(risks_reviewed_by, $3),
                  risk_notes = COALESCE($4, risk_notes),
                  risk_links = COALESCE($5, risk_links),
                  updated_at = now()
            WHERE org_id = $1 AND id = $2
            RETURNING {WINDOW_COLS}"#
    );
    sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(actor_id)
        .bind(notes)
        .bind(links)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn set_notice_state(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    state: &str,
    detail: Option<&str>,
) -> DbResult<PatchWindowRow> {
    let sql = format!(
        r#"UPDATE patch_windows
              SET notice_state = $3,
                  notice_detail = $4,
                  notice_sent_at = CASE WHEN $3 = 'queued' THEN COALESCE(notice_sent_at, now())
                                        ELSE notice_sent_at END,
                  updated_at = now()
            WHERE org_id = $1 AND id = $2
            RETURNING {WINDOW_COLS}"#
    );
    sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(state)
        .bind(detail)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

pub async fn get_notification(
    conn: &mut PgConnection,
    org_id: Uuid,
    window_id: Uuid,
    email: &str,
) -> DbResult<Option<PatchNotificationRow>> {
    let sql = format!(
        "SELECT {NOTIFICATION_COLS} FROM patch_window_notifications
          WHERE org_id = $1 AND window_id = $2 AND email = $3"
    );
    Ok(sqlx::query_as::<_, PatchNotificationRow>(&sql)
        .bind(org_id)
        .bind(window_id)
        .bind(email)
        .fetch_optional(&mut *conn)
        .await?)
}

#[allow(clippy::too_many_arguments)]
pub async fn upsert_notification(
    conn: &mut PgConnection,
    id: Uuid,
    org_id: Uuid,
    window_id: Uuid,
    contact_id: Option<Uuid>,
    email: &str,
    status: &str,
    message_id: Option<Uuid>,
    detail: Option<&str>,
) -> DbResult<PatchNotificationRow> {
    let sql = format!(
        r#"INSERT INTO patch_window_notifications
             (id, org_id, window_id, contact_id, email, status, email_message_id, detail)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
           ON CONFLICT (org_id, window_id, email) DO UPDATE
             SET status = EXCLUDED.status,
                 email_message_id = COALESCE(EXCLUDED.email_message_id, patch_window_notifications.email_message_id),
                 detail = EXCLUDED.detail,
                 contact_id = COALESCE(EXCLUDED.contact_id, patch_window_notifications.contact_id),
                 updated_at = now()
           RETURNING {NOTIFICATION_COLS}"#
    );
    sqlx::query_as::<_, PatchNotificationRow>(&sql)
        .bind(id)
        .bind(org_id)
        .bind(window_id)
        .bind(contact_id)
        .bind(email)
        .bind(status)
        .bind(message_id)
        .bind(detail)
        .fetch_one(&mut *conn)
        .await
        .map_err(DbError::from)
}

pub async fn list_window_notifications(
    conn: &mut PgConnection,
    org_id: Uuid,
    window_id: Uuid,
) -> DbResult<Vec<PatchNotificationRow>> {
    let sql = format!(
        "SELECT {NOTIFICATION_COLS} FROM patch_window_notifications
          WHERE org_id = $1 AND window_id = $2 ORDER BY created_at, email"
    );
    Ok(sqlx::query_as::<_, PatchNotificationRow>(&sql)
        .bind(org_id)
        .bind(window_id)
        .fetch_all(&mut *conn)
        .await?)
}

pub async fn record_work(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    actor_id: Uuid,
    project_id: Uuid,
    task_ids: &Value,
) -> DbResult<PatchWindowRow> {
    let sql = format!(
        r#"UPDATE patch_windows
              SET work_project_id = COALESCE(work_project_id, $3),
                  work_task_ids = CASE
                      WHEN jsonb_array_length(work_task_ids) > 0 THEN work_task_ids
                      ELSE $4 END,
                  work_lined_up_at = COALESCE(work_lined_up_at, now()),
                  work_lined_up_by = COALESCE(work_lined_up_by, $5),
                  updated_at = now()
            WHERE org_id = $1 AND id = $2
            RETURNING {WINDOW_COLS}"#
    );
    sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(project_id)
        .bind(task_ids)
        .bind(actor_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

#[allow(clippy::too_many_arguments)]
pub async fn record_outcome(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    outcome: &str,
    notes: &str,
    evidence: Option<&str>,
    follow_up_needed: bool,
    follow_up_task_id: Option<Uuid>,
    actor_id: Uuid,
    recorded_at: DateTime<Utc>,
) -> DbResult<PatchWindowRow> {
    let sql = format!(
        r#"UPDATE patch_windows
              SET outcome = $3,
                  outcome_notes = $4,
                  outcome_evidence = $5,
                  follow_up_needed = $6,
                  follow_up_task_id = COALESCE(follow_up_task_id, $7),
                  outcome_recorded_by = $8,
                  outcome_recorded_at = $9,
                  status = 'completed',
                  updated_at = now()
            WHERE org_id = $1 AND id = $2
            RETURNING {WINDOW_COLS}"#
    );
    sqlx::query_as::<_, PatchWindowRow>(&sql)
        .bind(org_id)
        .bind(id)
        .bind(outcome)
        .bind(notes)
        .bind(evidence)
        .bind(follow_up_needed)
        .bind(follow_up_task_id)
        .bind(actor_id)
        .bind(recorded_at)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)
}

/// Task completion summary for the run that opened a window.
pub async fn prep_state(conn: &mut PgConnection, org_id: Uuid, run_id: Uuid) -> DbResult<Value> {
    // A parked workflow resumes into a NEW run row whose resumed_from points
    // at the run it continues, so the window's task rows span the run chain.
    let row = sqlx::query(
        r#"WITH RECURSIVE run_chain(id) AS (
             SELECT $2::uuid
             UNION
             SELECT r.id FROM workflow_runs r
               JOIN run_chain c ON r.resumed_from = c.id OR r.retry_of = c.id
              WHERE r.org_id = $1
           )
           SELECT
             COUNT(*)::bigint AS total,
             COUNT(*) FILTER (WHERE status = 'open')::bigint AS open,
             COUNT(*) FILTER (WHERE status = 'completed')::bigint AS completed,
             COUNT(*) FILTER (WHERE status = 'waived')::bigint AS waived,
             COUNT(*) FILTER (WHERE status = 'expired')::bigint AS expired,
             COUNT(*) FILTER (WHERE status = 'cancelled')::bigint AS cancelled
           FROM workflow_tasks
          WHERE org_id = $1 AND run_id IN (SELECT id FROM run_chain)"#,
    )
    .bind(org_id)
    .bind(run_id)
    .fetch_one(&mut *conn)
    .await?;
    let total: i64 = row.try_get("total")?;
    let open: i64 = row.try_get("open")?;
    let completed: i64 = row.try_get("completed")?;
    let waived: i64 = row.try_get("waived")?;
    let expired: i64 = row.try_get("expired")?;
    let cancelled: i64 = row.try_get("cancelled")?;
    Ok(serde_json::json!({
        "total": total,
        "open": open,
        "completed": completed,
        "waived": waived,
        "expired": expired,
        "cancelled": cancelled,
        "ready": total > 0 && open == 0 && expired == 0 && cancelled == 0,
    }))
}

/// Open high-priority tickets and tickets due before the window end for one
/// client, bounded and ordered by priority then due date.
pub async fn open_risks_for_window(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    window_end: DateTime<Utc>,
) -> DbResult<Vec<Value>> {
    let rows = sqlx::query(
        r#"SELECT t.id, t.number::text AS number, t.title, t.priority::text AS priority,
                  t.due_at, st.name AS status_name, st.category AS status_category
             FROM tickets t
             JOIN board_statuses st ON st.id = t.status_id AND st.org_id = t.org_id
            WHERE t.org_id = $1 AND t.client_id = $2
              AND st.category <> 'closed'
              AND (t.priority IN ('p1','p2') OR (t.due_at IS NOT NULL AND t.due_at < $3))
            ORDER BY CASE t.priority WHEN 'p1' THEN 0 WHEN 'p2' THEN 1 WHEN 'p3' THEN 2 ELSE 3 END,
                     t.due_at NULLS LAST, t.created_at
            LIMIT 50"#,
    )
    .bind(org_id)
    .bind(client_id)
    .bind(window_end)
    .fetch_all(&mut *conn)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let due_at: Option<DateTime<Utc>> = row.try_get("due_at")?;
        out.push(serde_json::json!({
            "kind": "ticket",
            "id": row.try_get::<Uuid, _>("id")?,
            "number": row.try_get::<String, _>("number")?,
            "title": row.try_get::<String, _>("title")?,
            "priority": row.try_get::<String, _>("priority")?,
            "due_at": due_at,
            "status": row.try_get::<String, _>("status_name")?,
            "status_category": row.try_get::<String, _>("status_category")?,
        }));
    }
    Ok(out)
}

/// Calendar, appointment, exclusion and SLA maintenance conflicts overlapping
/// a window. Records are real rows (or named calendar maintenance entries).
#[allow(clippy::too_many_arguments)]
pub async fn conflicts_for_window(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    responsible_user_id: Option<Uuid>,
    window_start: DateTime<Utc>,
    window_end: DateTime<Utc>,
) -> DbResult<Vec<Value>> {
    let mut out = Vec::new();
    let appointments = sqlx::query(
        r#"SELECT id, title, starts_at, ends_at, user_id, client_id, status::text AS status
             FROM appointments
            WHERE org_id = $1 AND status <> 'cancelled'
              AND starts_at < $4 AND ends_at > $3
              AND (client_id = $2 OR ($5::uuid IS NOT NULL AND user_id = $5))
            ORDER BY starts_at
            LIMIT 50"#,
    )
    .bind(org_id)
    .bind(client_id)
    .bind(window_start)
    .bind(window_end)
    .bind(responsible_user_id)
    .fetch_all(&mut *conn)
    .await?;
    for row in appointments {
        out.push(serde_json::json!({
            "kind": "appointment",
            "id": row.try_get::<Uuid, _>("id")?,
            "title": row.try_get::<String, _>("title")?,
            "starts_at": row.try_get::<DateTime<Utc>, _>("starts_at")?,
            "ends_at": row.try_get::<DateTime<Utc>, _>("ends_at")?,
            "user_id": row.try_get::<Uuid, _>("user_id")?,
            "client_id": row.try_get::<Option<Uuid>, _>("client_id")?,
        }));
    }
    if let Some(user_id) = responsible_user_id {
        let exclusions = sqlx::query(
            r#"SELECT id, starts_at, ends_at, reason
                 FROM calendar_exclusions
                WHERE org_id = $1 AND user_id = $2
                  AND starts_at < $4 AND ends_at > $3
                ORDER BY starts_at
                LIMIT 50"#,
        )
        .bind(org_id)
        .bind(user_id)
        .bind(window_start)
        .bind(window_end)
        .fetch_all(&mut *conn)
        .await?;
        for row in exclusions {
            out.push(serde_json::json!({
                "kind": "calendar_exclusion",
                "id": row.try_get::<Uuid, _>("id")?,
                "title": row.try_get::<Option<String>, _>("reason")?.unwrap_or_else(|| "Time off".into()),
                "starts_at": row.try_get::<DateTime<Utc>, _>("starts_at")?,
                "ends_at": row.try_get::<DateTime<Utc>, _>("ends_at")?,
            }));
        }
    }
    let calendars = crate::sla::list_calendars(&mut *conn, org_id).await?;
    for calendar in calendars {
        for maintenance in &calendar.calendar.maintenance {
            if maintenance.starts_at < window_end && maintenance.ends_at > window_start {
                out.push(serde_json::json!({
                    "kind": "maintenance_window",
                    "id": calendar.id,
                    "title": format!("{} — {}", calendar.name, maintenance.name),
                    "starts_at": maintenance.starts_at,
                    "ends_at": maintenance.ends_at,
                }));
            }
        }
    }
    Ok(out)
}
