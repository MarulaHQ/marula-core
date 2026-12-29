//! Human workflow tasks (`workflow_tasks`, migration 0278).
//!
//! Persistence for first-class human work: create on a parked run, list the
//! assignee's inbox, atomically complete/waive/expire, and query overdue
//! work. Query style follows the workflow modules (`automations.rs`,
//! `workflow_runs.rs`): runtime `sqlx::query` because migration 0278 adds
//! the table in the same change; there is no offline `.sqlx` blob to
//! regenerate for the workflow schema.
//!
//! Concurrency: completion and waiver are single `UPDATE ... WHERE
//! status = 'open' RETURNING *` statements, so two assignees racing cannot
//! both advance the same task.

use crate::{DbError, DbResult};
use chrono::{DateTime, Utc};
use core_domain::workflow_tasks::TaskStatus;
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Row};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct TaskRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub run_id: Uuid,
    pub rule_id: Option<Uuid>,
    pub node_id: String,
    pub iteration: i32,
    pub title: String,
    pub instructions: Option<String>,
    pub assignee_kind: String,
    pub assignee_user_id: Option<Uuid>,
    pub assignee_role: Option<String>,
    pub subject_kind: Option<String>,
    pub subject_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    pub status: TaskStatus,
    pub due_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    pub form: Value,
    pub checklist: Value,
    pub evidence: Value,
    pub completed_at: Option<DateTime<Utc>>,
    pub completed_by: Option<Uuid>,
    pub completion_note: Option<String>,
    pub completion_fields: Value,
    pub completion_files: Value,
    pub waiver_reason: Option<String>,
    pub expired_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const TASK_COLUMNS: &str = "id, org_id, run_id, rule_id, node_id, iteration, title, instructions, \
     assignee_kind, assignee_user_id, assignee_role, subject_kind, subject_id, client_id, status, \
     due_at, expires_at, form, checklist, evidence, completed_at, completed_by, completion_note, \
     completion_fields, completion_files, waiver_reason, expired_at, created_at, updated_at";

fn task_from_row(row: &sqlx::postgres::PgRow) -> Result<TaskRow, sqlx::Error> {
    let status_raw: String = row.get("status");
    let status = TaskStatus::parse(&status_raw).ok_or_else(|| sqlx::Error::ColumnDecode {
        index: "status".into(),
        source: Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("unknown workflow task status {status_raw:?}"),
        )),
    })?;
    Ok(TaskRow {
        id: row.get("id"),
        org_id: row.get("org_id"),
        run_id: row.get("run_id"),
        rule_id: row.get("rule_id"),
        node_id: row.get("node_id"),
        iteration: row.get("iteration"),
        title: row.get("title"),
        instructions: row.get("instructions"),
        assignee_kind: row.get("assignee_kind"),
        assignee_user_id: row.get("assignee_user_id"),
        assignee_role: row.get("assignee_role"),
        subject_kind: row.get("subject_kind"),
        subject_id: row.get("subject_id"),
        client_id: row.get("client_id"),
        status,
        due_at: row.get("due_at"),
        expires_at: row.get("expires_at"),
        form: row.get("form"),
        checklist: row.get("checklist"),
        evidence: row.get("evidence"),
        completed_at: row.get("completed_at"),
        completed_by: row.get("completed_by"),
        completion_note: row.get("completion_note"),
        completion_fields: row.get("completion_fields"),
        completion_files: row.get("completion_files"),
        waiver_reason: row.get("waiver_reason"),
        expired_at: row.get("expired_at"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

/// Fields for one new task. The worker supplies a resolved concrete
/// `assignee_user_id` for user/starter/subject_owner rules, or
/// `assignee_role` for a role/any rule.
#[derive(Debug, Clone)]
pub struct NewTask {
    pub org_id: Uuid,
    pub run_id: Uuid,
    pub rule_id: Option<Uuid>,
    pub node_id: String,
    pub iteration: i32,
    pub title: String,
    pub instructions: Option<String>,
    pub assignee_kind: String,
    pub assignee_user_id: Option<Uuid>,
    pub assignee_role: Option<String>,
    pub subject_kind: Option<String>,
    pub subject_id: Option<Uuid>,
    pub client_id: Option<Uuid>,
    pub due_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
    pub form: Value,
    pub checklist: Value,
    pub evidence: Value,
}

/// Inserts a task idempotently on `(run_id, node_id, iteration)`: a replay
/// of the same node returns the existing row instead of minting a second
/// task (the unique constraint is the concurrency backstop).
pub async fn insert_task(conn: &mut PgConnection, id: Uuid, task: &NewTask) -> DbResult<TaskRow> {
    let sql = format!(
        "INSERT INTO workflow_tasks
           (id, org_id, run_id, rule_id, node_id, iteration, title, instructions,
            assignee_kind, assignee_user_id, assignee_role, subject_kind, subject_id,
            client_id, due_at, expires_at, form, checklist, evidence)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)
         ON CONFLICT (run_id, node_id, iteration)
         DO UPDATE SET updated_at = workflow_tasks.updated_at
         RETURNING {TASK_COLUMNS}"
    );
    let row = sqlx::query(&sql)
        .bind(id)
        .bind(task.org_id)
        .bind(task.run_id)
        .bind(task.rule_id)
        .bind(&task.node_id)
        .bind(task.iteration)
        .bind(&task.title)
        .bind(&task.instructions)
        .bind(&task.assignee_kind)
        .bind(task.assignee_user_id)
        .bind(&task.assignee_role)
        .bind(&task.subject_kind)
        .bind(task.subject_id)
        .bind(task.client_id)
        .bind(task.due_at)
        .bind(task.expires_at)
        .bind(&task.form)
        .bind(&task.checklist)
        .bind(&task.evidence)
        .fetch_one(&mut *conn)
        .await?;
    task_from_row(&row).map_err(DbError::from)
}

pub async fn get_task(conn: &mut PgConnection, org_id: Uuid, id: Uuid) -> DbResult<TaskRow> {
    let sql = format!("SELECT {TASK_COLUMNS} FROM workflow_tasks WHERE org_id = $1 AND id = $2");
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)?;
    task_from_row(&row).map_err(DbError::from)
}

pub async fn get_task_for_node(
    conn: &mut PgConnection,
    org_id: Uuid,
    run_id: Uuid,
    node_id: &str,
    iteration: i32,
) -> DbResult<TaskRow> {
    let sql = format!(
        "SELECT {TASK_COLUMNS} FROM workflow_tasks
         WHERE org_id = $1 AND run_id = $2 AND node_id = $3 AND iteration = $4"
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(run_id)
        .bind(node_id)
        .bind(iteration)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)?;
    task_from_row(&row).map_err(DbError::from)
}

/// Who is reading the inbox, for assignment + ClientScope filtering.
#[derive(Debug, Clone)]
pub struct TaskInboxViewer {
    pub user_id: Uuid,
    /// Role names, builtin keys and role keys the user holds.
    pub role_names: Vec<String>,
    /// Owner/Admin bypasses per-client `restricted_to` exactly like every
    /// other client-scoped reader.
    pub sees_all_clients: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TaskInboxFilter {
    pub status: Option<TaskStatus>,
    /// Include completed/waived/expired history when no status is given.
    pub history: bool,
    pub workflow_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub subject_kind: Option<String>,
    pub subject_id: Option<Uuid>,
    pub overdue_only: bool,
    pub limit: i64,
}

/// One page of the caller's task inbox: tasks assigned to the user, to a
/// role they hold, or to everyone (`*`), filtered by ClientScope and the
/// closed filter shape.
pub async fn list_inbox(
    conn: &mut PgConnection,
    org_id: Uuid,
    viewer: &TaskInboxViewer,
    filter: &TaskInboxFilter,
) -> DbResult<Vec<TaskRow>> {
    let limit = filter.limit.clamp(1, 200);
    let sql = format!(
        "SELECT {TASK_COLUMNS} FROM workflow_tasks t
         WHERE t.org_id = $1
           AND (t.assignee_user_id = $2 OR t.assignee_role = ANY($3) OR t.assignee_role = '*')
           AND (t.client_id IS NULL OR $4::boolean
                OR EXISTS (SELECT 1 FROM clients c
                           WHERE c.org_id = t.org_id AND c.id = t.client_id
                             AND (jsonb_array_length(c.restricted_to) = 0
                                  OR c.restricted_to ? $5::text)))
           AND (t.status = $6::text
                OR ($6::text IS NULL AND ($7::boolean OR t.status = 'open')))
           AND ($8::uuid IS NULL OR t.rule_id = $8)
           AND ($9::uuid IS NULL OR t.run_id = $9)
           AND ($10::text IS NULL OR t.subject_kind = $10)
           AND ($11::uuid IS NULL OR t.subject_id = $11)
           AND ($12::boolean = false
                OR (t.status = 'open' AND t.due_at IS NOT NULL AND t.due_at < now()))
         ORDER BY CASE WHEN t.status = 'open' THEN 0 ELSE 1 END,
                  t.due_at ASC NULLS LAST, t.created_at DESC, t.id DESC
         LIMIT $13"
    );
    let rows = sqlx::query(&sql)
        .bind(org_id)
        .bind(viewer.user_id)
        .bind(&viewer.role_names)
        .bind(viewer.sees_all_clients)
        .bind(viewer.user_id)
        .bind(filter.status.map(TaskStatus::as_str))
        .bind(filter.history)
        .bind(filter.workflow_id)
        .bind(filter.run_id)
        .bind(&filter.subject_kind)
        .bind(filter.subject_id)
        .bind(filter.overdue_only)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await?;
    rows.iter()
        .map(task_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(DbError::from)
}

/// Count of the caller's open tasks that are past due, scoped exactly like
/// the inbox (assignment + ClientScope).
pub async fn overdue_count(
    conn: &mut PgConnection,
    org_id: Uuid,
    viewer: &TaskInboxViewer,
) -> DbResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM workflow_tasks t
         WHERE t.org_id = $1
           AND t.status = 'open' AND t.due_at IS NOT NULL AND t.due_at < now()
           AND (t.assignee_user_id = $2 OR t.assignee_role = ANY($3) OR t.assignee_role = '*')
           AND (t.client_id IS NULL OR $4::boolean
                OR EXISTS (SELECT 1 FROM clients c
                           WHERE c.org_id = t.org_id AND c.id = t.client_id
                             AND (jsonb_array_length(c.restricted_to) = 0
                                  OR c.restricted_to ? $5::text)))",
    )
    .bind(org_id)
    .bind(viewer.user_id)
    .bind(&viewer.role_names)
    .bind(viewer.sees_all_clients)
    .bind(viewer.user_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(count)
}

/// Atomic completion: only an open task moves, so two racing assignees
/// cannot both complete and double-advance the run.
#[allow(clippy::too_many_arguments)]
pub async fn complete_task(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    actor_id: Uuid,
    note: Option<&str>,
    fields: &Value,
    files: &Value,
    now: DateTime<Utc>,
) -> DbResult<TaskRow> {
    let sql = format!(
        "UPDATE workflow_tasks
         SET status = 'completed', completed_at = $3, completed_by = $4,
             completion_note = $5, completion_fields = $6, completion_files = $7,
             updated_at = now()
         WHERE org_id = $1 AND id = $2 AND status = 'open' AND expires_at > $3
         RETURNING {TASK_COLUMNS}"
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .bind(now)
        .bind(actor_id)
        .bind(note)
        .bind(fields)
        .bind(files)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)?;
    task_from_row(&row).map_err(DbError::from)
}

/// Atomic waiver: requires a non-empty reason (validated by the route), and
/// only an open task can be waived.
pub async fn waive_task(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    actor_id: Uuid,
    reason: &str,
    now: DateTime<Utc>,
) -> DbResult<TaskRow> {
    let sql = format!(
        "UPDATE workflow_tasks
         SET status = 'waived', completed_at = $3, completed_by = $4,
             waiver_reason = $5, updated_at = now()
         WHERE org_id = $1 AND id = $2 AND status = 'open' AND expires_at > $3
         RETURNING {TASK_COLUMNS}"
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .bind(now)
        .bind(actor_id)
        .bind(reason)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)?;
    task_from_row(&row).map_err(DbError::from)
}

/// Marks an open task expired (called by the worker on an expiry wake).
pub async fn expire_task(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    now: DateTime<Utc>,
) -> DbResult<TaskRow> {
    let sql = format!(
        "UPDATE workflow_tasks
         SET status = 'expired', expired_at = $3, updated_at = now()
         WHERE org_id = $1 AND id = $2 AND status = 'open'
         RETURNING {TASK_COLUMNS}"
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(id)
        .bind(now)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(DbError::NotFound)?;
    task_from_row(&row).map_err(DbError::from)
}

/// Active users holding a named role (user role, directory group role, or
/// builtin key). Bounded so a notification fan-out cannot run away.
pub async fn role_recipient_ids(
    conn: &mut PgConnection,
    org_id: Uuid,
    role: &str,
) -> DbResult<Vec<Uuid>> {
    if role == "*" {
        let rows: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM users WHERE org_id = $1 AND is_active ORDER BY id LIMIT 200",
        )
        .bind(org_id)
        .fetch_all(&mut *conn)
        .await?;
        return Ok(rows.into_iter().map(|(id,)| id).collect());
    }
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT DISTINCT u.id FROM users u
         WHERE u.org_id = $1 AND u.is_active
           AND (EXISTS (
                  SELECT 1 FROM user_roles ur JOIN roles r ON r.id = ur.role_id
                  WHERE ur.user_id = u.id AND r.org_id = $1
                    AND (lower(r.name) = lower($2) OR lower(coalesce(r.builtin, '')) = lower($2))
                )
                OR EXISTS (
                  SELECT 1 FROM directory_group_members dgm
                  JOIN directory_group_roles dgr ON dgr.group_id = dgm.group_id
                  JOIN roles r ON r.id = dgr.role_id
                  WHERE dgm.user_id = u.id AND r.org_id = $1
                    AND (lower(r.name) = lower($2) OR lower(coalesce(r.builtin, '')) = lower($2))
                ))
         ORDER BY u.id LIMIT 200",
    )
    .bind(org_id)
    .bind(role)
    .fetch_all(&mut *conn)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Active users eligible for an `any` task (bounded).
pub async fn any_recipient_ids(conn: &mut PgConnection, org_id: Uuid) -> DbResult<Vec<Uuid>> {
    role_recipient_ids(conn, org_id, "*").await
}

/// The role names/keys a user holds, as used by task entitlement/inbox.
pub async fn role_names_for_user(
    conn: &mut PgConnection,
    org_id: Uuid,
    user_id: Uuid,
) -> DbResult<Vec<String>> {
    let roles = crate::users::effective_roles_for_user(&mut *conn, user_id, org_id).await?;
    let mut names: Vec<String> = Vec::new();
    for role in roles {
        if !role.name.is_empty() {
            names.push(role.name.clone());
        }
        if let Some(builtin) = role.builtin {
            names.push(builtin.as_str().to_string());
        }
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// A task assigned to a user/role exists in the org for the given run+node,
/// used by the worker to recover a parked task without trusting job payloads.
pub async fn open_task_for_run(
    conn: &mut PgConnection,
    org_id: Uuid,
    run_id: Uuid,
) -> DbResult<Vec<TaskRow>> {
    let sql = format!(
        "SELECT {TASK_COLUMNS} FROM workflow_tasks
         WHERE org_id = $1 AND run_id = $2 AND status = 'open'
         ORDER BY created_at, id"
    );
    let rows = sqlx::query(&sql)
        .bind(org_id)
        .bind(run_id)
        .fetch_all(&mut *conn)
        .await?;
    rows.iter()
        .map(task_from_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(DbError::from)
}

/// Runtime query helper so workers can update task status without a
/// separate connection type.
pub async fn mark_overdue_notified(
    _conn: &mut PgConnection,
    _org_id: Uuid,
    _id: Uuid,
) -> DbResult<()> {
    // The overdue projection is derived from due_at/status; no mutable flag
    // is needed for correctness. Kept as an explicit no-op seam for callers.
    Ok(())
}

/// Expose the Postgres generic type so imports read naturally.
pub type Pg = Postgres;
