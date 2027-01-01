//! Backup verification persistence and follow-up dedupe (issue #414).
//!
//! A verification period is one client + workflow + period key. Opening the
//! period decides whether the periodic restore check is due and carries any
//! pending restore forward so a cadence can never be silently skipped.
//! Recording a result is idempotent; a failure opens at most one follow-up
//! ticket per client + period + failure kind; a later pass resolves the open
//! follow-up for that kind instead of duplicating work.
//!
//! All statements are checked SQLx macros backed by the offline cache. The
//! module is called from the workflow seam, the schedule sweep and the
//! worker's overdue sweep. Every write runs in the caller's org-bound
//! transaction.

use crate::{DbError, DbResult};
use chrono::{DateTime, Utc};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct VerificationPeriodRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub workflow_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub client_id: Uuid,
    pub period_key: String,
    pub slot: Option<DateTime<Utc>>,
    pub due_at: DateTime<Utc>,
    pub restore_due: bool,
    pub verification_result: Option<String>,
    pub verification_notes: Option<String>,
    pub verification_evidence: Option<String>,
    pub verified_by: Option<Uuid>,
    pub verified_at: Option<DateTime<Utc>>,
    pub restore_result: Option<String>,
    pub restore_notes: Option<String>,
    pub restore_evidence: Option<String>,
    pub restore_verified_by: Option<Uuid>,
    pub restore_verified_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct FollowupRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub client_id: Uuid,
    pub workflow_id: Option<Uuid>,
    pub result_id: Option<Uuid>,
    pub period_key: String,
    pub failure_kind: String,
    pub status: String,
    pub ticket_id: Option<Uuid>,
    pub summary: String,
    pub resolved_at: Option<DateTime<Utc>>,
    pub resolved_by_run_id: Option<Uuid>,
    pub resolution_note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Opens (or returns) the verification period for one client + workflow +
/// period key. `restore_due` is true when no restore has ever been proven, when
/// the configured every-N cadence says this period requires one, or when an
/// earlier restore-due period is still without a result.
#[allow(clippy::too_many_arguments)]
pub async fn open_period(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
    run_id: Option<Uuid>,
    client_id: Uuid,
    period_key: &str,
    slot: Option<DateTime<Utc>>,
    due_at: DateTime<Utc>,
    restore_every_n: i64,
) -> DbResult<(VerificationPeriodRow, bool)> {
    let every = restore_every_n.clamp(1, 365);
    if let Some(existing) = sqlx::query_as!(
        VerificationPeriodRow,
        r#"SELECT id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at
             FROM workflow_verification_results
            WHERE org_id = $1 AND workflow_id = $2 AND client_id = $3 AND period_key = $4"#,
        org_id,
        workflow_id,
        client_id,
        period_key
    )
    .fetch_optional(&mut *conn)
    .await?
    {
        return Ok((existing, false));
    }

    let prior: i64 = sqlx::query_scalar!(
        "SELECT count(*) FROM workflow_verification_results
          WHERE org_id = $1 AND workflow_id = $2 AND client_id = $3 AND period_key < $4",
        org_id,
        workflow_id,
        client_id,
        period_key
    )
    .fetch_one(&mut *conn)
    .await?
    .unwrap_or(0);
    let pending_restore: i64 = sqlx::query_scalar!(
        "SELECT count(*) FROM workflow_verification_results p
          WHERE p.org_id = $1 AND p.workflow_id = $2 AND p.client_id = $3
            AND p.restore_due AND p.restore_result IS NULL
            AND NOT EXISTS (
              SELECT 1 FROM workflow_verification_results r
               WHERE r.org_id = p.org_id AND r.workflow_id = p.workflow_id
                 AND r.client_id = p.client_id
                 AND r.restore_result = 'pass' AND r.period_key > p.period_key
            )",
        org_id,
        workflow_id,
        client_id
    )
    .fetch_one(&mut *conn)
    .await?
    .unwrap_or(0);
    let restore_due = pending_restore > 0 || prior % every == 0;

    let id = Uuid::now_v7();
    let inserted = sqlx::query!(
        "INSERT INTO workflow_verification_results
           (id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at, restore_due)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (org_id, workflow_id, client_id, period_key) DO NOTHING",
        id,
        org_id,
        workflow_id,
        run_id,
        client_id,
        period_key,
        slot,
        due_at,
        restore_due
    )
    .execute(&mut *conn)
    .await?;
    let row = sqlx::query_as!(
        VerificationPeriodRow,
        r#"SELECT id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at
             FROM workflow_verification_results
            WHERE org_id = $1 AND workflow_id = $2 AND client_id = $3 AND period_key = $4"#,
        org_id,
        workflow_id,
        client_id,
        period_key
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok((row, inserted.rows_affected() > 0))
}

pub async fn get_period(
    conn: &mut PgConnection,
    org_id: Uuid,
    period_id: Uuid,
) -> DbResult<VerificationPeriodRow> {
    sqlx::query_as!(
        VerificationPeriodRow,
        r#"SELECT id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at
             FROM workflow_verification_results
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        period_id
    )
    .fetch_optional(&mut *conn)
    .await?
    .ok_or(DbError::NotFound)
}

pub async fn find_period(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
    client_id: Uuid,
    period_key: &str,
) -> DbResult<Option<VerificationPeriodRow>> {
    Ok(sqlx::query_as!(
        VerificationPeriodRow,
        r#"SELECT id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at
             FROM workflow_verification_results
            WHERE org_id = $1 AND workflow_id = $2 AND client_id = $3 AND period_key = $4"#,
        org_id,
        workflow_id,
        client_id,
        period_key
    )
    .fetch_optional(&mut *conn)
    .await?)
}

#[derive(Debug, Clone)]
pub struct RecordedOutcome {
    pub period: VerificationPeriodRow,
    pub opened_followup: Option<FollowupRow>,
    pub resolved_followups: i64,
}

/// Records a typed verification or restore result and applies the follow-up
/// policy: a fail opens at most one follow-up for the period + failure kind; a
/// pass resolves open follow-ups for the kinds it supersedes.
#[allow(clippy::too_many_arguments)]
pub async fn record_result(
    conn: &mut PgConnection,
    org_id: Uuid,
    period_id: Uuid,
    kind: &str,
    result: &str,
    notes: Option<&str>,
    evidence: Option<&str>,
    actor: Option<Uuid>,
    completed_at: DateTime<Utc>,
    run_id: Option<Uuid>,
    fallback_summary: &str,
    assignee_user_id: Option<Uuid>,
) -> DbResult<RecordedOutcome> {
    if !matches!(kind, "verification" | "restore") {
        return Err(DbError::Corrupt(format!(
            "unknown verification result kind {kind:?}"
        )));
    }
    if !matches!(result, "pass" | "fail" | "not_verified") {
        return Err(DbError::Corrupt(format!(
            "unknown verification result value {result:?}"
        )));
    }
    let period = get_period(&mut *conn, org_id, period_id).await?;
    let updated = if kind == "verification" {
        sqlx::query_as!(
            VerificationPeriodRow,
            r#"UPDATE workflow_verification_results
                SET verification_result = $3, verification_notes = $4,
                    verification_evidence = $5, verified_by = $6,
                    verified_at = $7, updated_at = now()
              WHERE org_id = $1 AND id = $2
              RETURNING id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at"#,
            org_id,
            period_id,
            result,
            notes,
            evidence,
            actor,
            completed_at
        )
        .fetch_one(&mut *conn)
        .await?
    } else {
        sqlx::query_as!(
            VerificationPeriodRow,
            r#"UPDATE workflow_verification_results
                SET restore_result = $3, restore_notes = $4,
                    restore_evidence = $5, restore_verified_by = $6,
                    restore_verified_at = $7, updated_at = now()
              WHERE org_id = $1 AND id = $2
              RETURNING id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at"#,
            org_id,
            period_id,
            result,
            notes,
            evidence,
            actor,
            completed_at
        )
        .fetch_one(&mut *conn)
        .await?
    };

    let mut resolved = 0_i64;
    let mut opened = None;
    if result == "pass" {
        let kinds: &[&str] = if kind == "verification" {
            &["verification_failed", "missed"]
        } else {
            &["restore_failed", "restore_missed"]
        };
        for failure_kind in kinds {
            let res = sqlx::query!(
                "UPDATE workflow_followups
                    SET status = 'resolved', resolved_at = $4,
                        resolved_by_run_id = $5, resolution_note = $6, updated_at = now()
                  WHERE org_id = $1 AND client_id = $2 AND period_key = $3
                    AND failure_kind = $7 AND status = 'open'",
                org_id,
                updated.client_id,
                &updated.period_key,
                completed_at,
                run_id,
                format!("{kind} pass recorded"),
                *failure_kind
            )
            .execute(&mut *conn)
            .await?;
            resolved += res.rows_affected() as i64;
        }
    } else if result == "fail" {
        let failure_kind = if kind == "verification" {
            "verification_failed"
        } else {
            "restore_failed"
        };
        let summary = notes
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(fallback_summary);
        opened = Some(
            ensure_followup(
                &mut *conn,
                org_id,
                updated.client_id,
                updated.workflow_id.or(period.workflow_id),
                Some(updated.id),
                &updated.period_key,
                failure_kind,
                summary,
                assignee_user_id,
                run_id,
            )
            .await?
            .0,
        );
    }
    Ok(RecordedOutcome {
        period: updated,
        opened_followup: opened,
        resolved_followups: resolved,
    })
}

/// Ensures at most one follow-up exists for client + period + failure kind,
/// and opens a normal ticket on the org's default board when it is new.
/// Returns the follow-up row and whether this call created it.
#[allow(clippy::too_many_arguments)]
pub async fn ensure_followup(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    workflow_id: Option<Uuid>,
    result_id: Option<Uuid>,
    period_key: &str,
    failure_kind: &str,
    summary: &str,
    assignee_user_id: Option<Uuid>,
    run_id: Option<Uuid>,
) -> DbResult<(FollowupRow, bool)> {
    let summary = summary.trim();
    let summary = if summary.is_empty() {
        format!("Backup verification {failure_kind} for period {period_key}")
    } else {
        summary.chars().take(4000).collect::<String>()
    };
    if let Some(existing) = sqlx::query_as!(
        FollowupRow,
        r#"SELECT id, org_id, client_id, workflow_id, result_id, period_key, failure_kind, status,
                  ticket_id, summary, resolved_at, resolved_by_run_id, resolution_note,
                  created_at, updated_at FROM workflow_followups
          WHERE org_id = $1 AND client_id = $2 AND period_key = $3 AND failure_kind = $4"#,
        org_id,
        client_id,
        period_key,
        failure_kind
    )
    .fetch_optional(&mut *conn)
    .await?
    {
        if existing.status == "open" {
            return Ok((existing, false));
        }
        let reopened = sqlx::query_as!(
            FollowupRow,
            r#"UPDATE workflow_followups
                SET status = 'open', resolved_at = NULL, resolved_by_run_id = NULL,
                    resolution_note = NULL, result_id = $3, summary = $4, updated_at = now()
              WHERE org_id = $1 AND id = $2
              RETURNING id, org_id, client_id, workflow_id, result_id, period_key, failure_kind, status,
                  ticket_id, summary, resolved_at, resolved_by_run_id, resolution_note,
                  created_at, updated_at"#,
            org_id,
            existing.id,
            result_id,
            &summary
        )
        .fetch_one(&mut *conn)
        .await?;
        return Ok((reopened, true));
    }

    let id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO workflow_followups
           (id, org_id, client_id, workflow_id, result_id, period_key, failure_kind, summary)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         ON CONFLICT (org_id, client_id, period_key, failure_kind) DO NOTHING",
        id,
        org_id,
        client_id,
        workflow_id,
        result_id,
        period_key,
        failure_kind,
        &summary
    )
    .execute(&mut *conn)
    .await?;

    let mut followup = sqlx::query_as!(
        FollowupRow,
        r#"SELECT id, org_id, client_id, workflow_id, result_id, period_key, failure_kind, status,
                  ticket_id, summary, resolved_at, resolved_by_run_id, resolution_note,
                  created_at, updated_at FROM workflow_followups
          WHERE org_id = $1 AND client_id = $2 AND period_key = $3 AND failure_kind = $4"#,
        org_id,
        client_id,
        period_key,
        failure_kind
    )
    .fetch_one(&mut *conn)
    .await?;
    if followup.id != id || followup.ticket_id.is_some() {
        let created_here = followup.id == id;
        return Ok((followup, created_here));
    }

    // Open a normal ticket on the org's default board. The ticket is the
    // follow-up work item; the follow-up row is the idempotency key that
    // guarantees one per client + period + failure kind.
    let client_name = crate::clients::get_client(&mut *conn, org_id, client_id)
        .await
        .map(|c| c.name)
        .unwrap_or_else(|_| "client".to_string());
    let boards = crate::boards::list_boards(&mut *conn, org_id).await?;
    if let Some(board) = boards.first() {
        let status = crate::boards::default_status_for_board(&mut *conn, board.id).await?;
        let (prefix, seq) = crate::orgs::next_ticket_number(&mut *conn, org_id).await?;
        let number = format!("{prefix}-{seq}");
        let title = format!("Backup verification follow-up: {client_name} ({period_key})");
        let body = format!(
            "Workflow verification follow-up.\n\nClient: {client_name}\nPeriod: {period_key}\nKind: {failure_kind}\n\n{summary}"
        );
        let ticket = crate::tickets::insert_ticket(
            &mut *conn,
            crate::tickets::NewTicket {
                id: Uuid::now_v7(),
                org_id,
                number: &number,
                board_id: board.id,
                status_id: status.id,
                title: &title,
                body: Some(&body),
                priority: core_domain::status::Priority::P3,
                client_id: Some(client_id),
                site_id: None,
                contact_id: None,
                assignee_id: assignee_user_id,
                requester_id: None,
                due_at: Some(Utc::now() + chrono::Duration::days(3)),
            },
        )
        .await?;
        sqlx::query!(
            "UPDATE workflow_followups SET ticket_id = $3, updated_at = now()
              WHERE org_id = $1 AND id = $2",
            org_id,
            followup.id,
            ticket.id
        )
        .execute(&mut *conn)
        .await?;
        followup.ticket_id = Some(ticket.id);
        crate::outbox::insert_with_conn(
            &mut *conn,
            Uuid::now_v7(),
            org_id,
            core_domain::events::types::TICKET_CREATED,
            "ticket",
            Some(&ticket.id.to_string()),
            &json!({
                "ticket_id": ticket.id,
                "number": ticket.number.0,
                "board_id": ticket.board_id,
                "title": ticket.title,
                "priority": ticket.priority,
                "client_id": ticket.client_id,
                "assignee_id": ticket.assignee_id,
                "created_at": ticket.created_at,
                "via_automation": true,
            }),
        )
        .await?;
    }
    crate::outbox::insert_with_conn(
        &mut *conn,
        Uuid::now_v7(),
        org_id,
        "workflow.verification_followup_created",
        "workflow_followup",
        Some(&followup.id.to_string()),
        &json!({
            "followup_id": followup.id,
            "client_id": followup.client_id,
            "period_key": followup.period_key,
            "failure_kind": followup.failure_kind,
            "ticket_id": followup.ticket_id,
            "run_id": run_id,
        }),
    )
    .await?;
    crate::audit::insert(
        &mut *conn,
        &core_domain::entities::AuditEvent {
            id: Uuid::now_v7(),
            org_id,
            actor: core_domain::entities::Actor::System,
            action: "workflow.verification_followup_created".into(),
            entity_type: Some("workflow_followup".into()),
            entity_id: Some(followup.id.to_string()),
            detail: json!({
                "client_id": followup.client_id,
                "period_key": followup.period_key,
                "failure_kind": followup.failure_kind,
                "ticket_id": followup.ticket_id,
            }),
            ip: None,
            occurred_at: Utc::now(),
        },
    )
    .await?;
    Ok((followup, true))
}

/// Complete client summary independent of the paged history arrays.
pub async fn client_verification_summary(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
) -> DbResult<(Option<VerificationPeriodRow>, Option<DateTime<Utc>>, i64)> {
    let last_verification = sqlx::query_as!(
        VerificationPeriodRow,
        r#"SELECT id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at FROM workflow_verification_results
          WHERE org_id = $1 AND client_id = $2 AND verification_result IS NOT NULL
          ORDER BY due_at DESC, created_at DESC, id DESC LIMIT 1"#,
        org_id,
        client_id
    )
    .fetch_optional(&mut *conn)
    .await?;
    let last_restore_at: Option<DateTime<Utc>> = sqlx::query_scalar!(
        "SELECT max(restore_verified_at) FROM workflow_verification_results
          WHERE org_id = $1 AND client_id = $2 AND restore_result = 'pass'",
        org_id,
        client_id
    )
    .fetch_one(&mut *conn)
    .await?;
    let open_followups: i64 = sqlx::query_scalar!(
        "SELECT count(*) FROM workflow_followups
          WHERE org_id = $1 AND client_id = $2 AND status = 'open'",
        org_id,
        client_id
    )
    .fetch_one(&mut *conn)
    .await?
    .unwrap_or(0);
    Ok((last_verification, last_restore_at, open_followups))
}

/// Recent verification periods for one client, newest first.
pub async fn list_client_periods(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
    limit: i64,
) -> DbResult<Vec<VerificationPeriodRow>> {
    Ok(sqlx::query_as!(
        VerificationPeriodRow,
        r#"SELECT id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at
             FROM workflow_verification_results
          WHERE org_id = $1 AND client_id = $2
          ORDER BY due_at DESC, created_at DESC LIMIT $3"#,
        org_id,
        client_id,
        limit.clamp(1, 200)
    )
    .fetch_all(&mut *conn)
    .await?)
}

/// Open or resolved follow-ups for one client, newest first.
pub async fn list_client_followups(
    conn: &mut PgConnection,
    org_id: Uuid,
    client_id: Uuid,
) -> DbResult<Vec<FollowupRow>> {
    Ok(sqlx::query_as!(
        FollowupRow,
        r#"SELECT id, org_id, client_id, workflow_id, result_id, period_key, failure_kind, status,
                  ticket_id, summary, resolved_at, resolved_by_run_id, resolution_note,
                  created_at, updated_at
             FROM workflow_followups
          WHERE org_id = $1 AND client_id = $2
          ORDER BY created_at DESC LIMIT 100"#,
        org_id,
        client_id
    )
    .fetch_all(&mut *conn)
    .await?)
}

/// Clients due, overdue or failing: a period with no result past due, a
/// restore check due with no result past due, a failed result, or an open
/// follow-up.
#[allow(clippy::too_many_arguments)]
pub async fn list_attention_queue(
    conn: &mut PgConnection,
    org_id: Uuid,
    viewer_id: Uuid,
    is_admin: bool,
    now: DateTime<Utc>,
    after_due_at: Option<DateTime<Utc>>,
    after_id: Option<Uuid>,
    limit: i64,
) -> DbResult<Vec<VerificationPeriodRow>> {
    Ok(sqlx::query_as!(
        VerificationPeriodRow,
        r#"SELECT id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at
             FROM workflow_verification_results
          WHERE org_id = $1
            AND EXISTS (
              SELECT 1 FROM clients c
               WHERE c.org_id = workflow_verification_results.org_id
                 AND c.id = workflow_verification_results.client_id
                 AND (jsonb_array_length(c.restricted_to) = 0
                      OR c.restricted_to ? $3::text OR $4::boolean)
            )
            AND (
              (verification_result IS NULL AND due_at < $2)
              OR verification_result = 'fail'
              OR (restore_due AND restore_result IS NULL AND due_at < $2)
              OR restore_result = 'fail'
              OR EXISTS (
                SELECT 1 FROM workflow_followups f
                 WHERE f.org_id = workflow_verification_results.org_id
                   AND f.client_id = workflow_verification_results.client_id
                   AND f.period_key = workflow_verification_results.period_key
                   AND f.status = 'open'
              )
            )
            AND ($5::timestamptz IS NULL OR (due_at, id) > ($5::timestamptz, $6::uuid))
          ORDER BY due_at ASC, id ASC
          LIMIT $7"#,
        org_id,
        now,
        viewer_id.to_string(),
        is_admin,
        after_due_at,
        after_id,
        limit.clamp(1, 201)
    )
    .fetch_all(&mut *conn)
    .await?)
}

/// Worker sweep for one org: every period past its due date with no
/// verification result opens a `missed` follow-up; a period with a
/// verification result but a due restore still missing opens a
/// `restore_missed` follow-up. Replays are safe through the unique key.
pub async fn sweep_overdue_for_org(
    conn: &mut PgConnection,
    org_id: Uuid,
    now: DateTime<Utc>,
    batch_limit: i64,
) -> DbResult<usize> {
    let rows = sqlx::query_as!(
        VerificationPeriodRow,
        r#"SELECT id, org_id, workflow_id, run_id, client_id, period_key, slot, due_at,
                  restore_due, verification_result, verification_notes, verification_evidence,
                  verified_by, verified_at, restore_result, restore_notes, restore_evidence,
                  restore_verified_by, restore_verified_at, created_at, updated_at FROM workflow_verification_results
          WHERE org_id = $1 AND due_at < $2
            AND (
              (verification_result IS NULL AND NOT EXISTS (
                SELECT 1 FROM workflow_followups f
                 WHERE f.org_id = workflow_verification_results.org_id
                   AND f.client_id = workflow_verification_results.client_id
                   AND f.period_key = workflow_verification_results.period_key
                   AND f.failure_kind = 'missed'
              ))
              OR (restore_due AND verification_result IS NOT NULL AND restore_result IS NULL
                  AND NOT EXISTS (
                SELECT 1 FROM workflow_followups f
                 WHERE f.org_id = workflow_verification_results.org_id
                   AND f.client_id = workflow_verification_results.client_id
                   AND f.period_key = workflow_verification_results.period_key
                   AND f.failure_kind = 'restore_missed'
              ))
            )
          ORDER BY due_at ASC
          LIMIT $3
          FOR UPDATE"#,
        org_id,
        now,
        batch_limit.clamp(1, 200)
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut created = 0usize;
    for period in rows {
        let candidate: Option<String> = sqlx::query_scalar!(
            "SELECT inputs::text FROM workflow_schedules
              WHERE org_id = $1 AND workflow_id = $2 AND subject_kind = 'client' AND subject_id = $3
              LIMIT 1",
            org_id,
            period.workflow_id,
            period.client_id
        )
        .fetch_optional(&mut *conn)
        .await?
        .flatten();
        let candidate = candidate
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|value| {
                [
                    "escalation_assignee_id",
                    "escalation_assignee",
                    "responsible_user_id",
                ]
                .iter()
                .find_map(|key| {
                    value
                        .get(*key)
                        .and_then(serde_json::Value::as_str)
                        .and_then(|id| Uuid::parse_str(id).ok())
                })
            });
        let assignee = match candidate {
            Some(id) => crate::users::get_user(&mut *conn, org_id, id)
                .await
                .ok()
                .filter(|user| user.is_active)
                .map(|user| user.id),
            None => None,
        };
        let (failure_kind, summary) = if period.verification_result.is_none() {
            (
                "missed",
                format!(
                    "Backup verification period {} has no result after its due date",
                    period.period_key
                ),
            )
        } else if period.restore_due && period.restore_result.is_none() {
            (
                "restore_missed",
                format!(
                    "Restore check for period {} is due but has no result",
                    period.period_key
                ),
            )
        } else {
            continue;
        };
        sqlx::query!("SAVEPOINT backup_verification_followup")
            .execute(&mut *conn)
            .await?;
        match ensure_followup(
            &mut *conn,
            org_id,
            period.client_id,
            period.workflow_id,
            Some(period.id),
            &period.period_key,
            failure_kind,
            &summary,
            assignee,
            None,
        )
        .await
        {
            Ok((_, made)) => {
                sqlx::query!("RELEASE SAVEPOINT backup_verification_followup")
                    .execute(&mut *conn)
                    .await?;
                if made {
                    created += 1;
                }
            }
            Err(error) => {
                tracing::warn!(
                    %org_id,
                    client_id = %period.client_id,
                    period_key = %period.period_key,
                    %error,
                    "backup verification follow-up skipped for one period"
                );
                sqlx::query!("ROLLBACK TO SAVEPOINT backup_verification_followup")
                    .execute(&mut *conn)
                    .await?;
                sqlx::query!("RELEASE SAVEPOINT backup_verification_followup")
                    .execute(&mut *conn)
                    .await?;
            }
        }
    }
    Ok(created)
}

/// The latest successful restore check for one client + workflow, if any.
pub async fn latest_restore_at(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
    client_id: Uuid,
) -> DbResult<Option<DateTime<Utc>>> {
    Ok(sqlx::query_scalar!(
        "SELECT max(restore_verified_at) FROM workflow_verification_results
          WHERE org_id = $1 AND workflow_id = $2 AND client_id = $3
            AND restore_result = 'pass'",
        org_id,
        workflow_id,
        client_id
    )
    .fetch_one(&mut *conn)
    .await?)
}

/// Whether a workflow definition uses the backup verification open node.
pub async fn workflow_uses_verification(
    conn: &mut PgConnection,
    org_id: Uuid,
    workflow_id: Uuid,
) -> DbResult<bool> {
    let found = sqlx::query_scalar!(
        "SELECT EXISTS(
           SELECT 1 FROM automation_rules
            WHERE org_id = $1 AND id = $2
              AND definition IS NOT NULL
              AND (definition::text LIKE '%backupVerification.open%'
                   OR template_key = 'backup-verification')
         )",
        org_id,
        workflow_id
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(found.unwrap_or(false))
}
