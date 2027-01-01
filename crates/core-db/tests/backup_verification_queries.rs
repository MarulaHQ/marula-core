//! Backup verification persistence tests (issue #414): period cadence and
//! carry-forward, typed result capture, follow-up dedupe and resolution,
//! overdue sweep on-time/missed/replay, schedule timezone/DST slot claiming,
//! typed schedule inputs, and org RLS isolation for the new tables.

mod common;

use chrono::{DateTime, Duration, NaiveTime, TimeZone, Utc};
use common::{fixed_uuid, org_tx, test_db, TestDb};
use core_domain::automations::AutomationSubjectKind;
use core_domain::workflow_schedules::{next_run_after, WorkflowScheduleSpec};
use core_domain::workflow_templates;
use serde_json::{json, Value};
use uuid::Uuid;

async fn seed_org(db: &TestDb, n: u64, slug: &str) -> Uuid {
    let org = fixed_uuid(n);
    let mut tx = org_tx(&db.app, org).await;
    core_db::orgs::insert_org(&mut *tx, org, "Backup Co", slug, "BKP")
        .await
        .expect("org");
    core_db::orgs::seed_default_roles(&mut tx, org)
        .await
        .expect("roles");
    core_db::orgs::seed_default_board(&mut tx, org)
        .await
        .expect("board");
    tx.commit().await.expect("commit org");
    org
}

async fn seed_user(db: &TestDb, org: Uuid, n: u64, label: &str) -> Uuid {
    let user = fixed_uuid(n);
    let mut tx = org_tx(&db.app, org).await;
    core_db::users::create_user(
        &mut *tx,
        user,
        org,
        &format!("{label}-{n}@backup.test"),
        label,
        "argon2hash",
        "UTC",
    )
    .await
    .expect("user");
    tx.commit().await.expect("commit user");
    user
}

async fn seed_client(db: &TestDb, org: Uuid, n: u64, name: &str) -> Uuid {
    let client = fixed_uuid(n);
    let mut tx = org_tx(&db.app, org).await;
    core_db::clients::create_client(&mut *tx, org, client, name, None)
        .await
        .expect("client");
    tx.commit().await.expect("commit client");
    client
}

async fn seed_workflow(db: &TestDb, org: Uuid, author: Uuid, n: u64) -> Uuid {
    let rule = fixed_uuid(n);
    let document = workflow_templates::get("backup-verification")
        .expect("backup-verification template ships")
        .document;
    let mut tx = org_tx(&db.app, org).await;
    core_db::automations::insert_workflow_with_filter(
        &mut *tx,
        rule,
        org,
        Some(author),
        "Backup verification",
        "trigger.schedule",
        AutomationSubjectKind::Client,
        json!({}),
        document,
    )
    .await
    .expect("workflow");
    tx.commit().await.expect("commit workflow");
    rule
}

fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
}

async fn open(
    db: &TestDb,
    org: Uuid,
    workflow: Uuid,
    client: Uuid,
    period_key: &str,
    due_at: DateTime<Utc>,
    restore_every_n: i64,
) -> (core_db::backup_verification::VerificationPeriodRow, bool) {
    let mut tx = org_tx(&db.app, org).await;
    let result = core_db::backup_verification::open_period(
        &mut tx,
        org,
        workflow,
        None,
        client,
        period_key,
        Some(due_at - Duration::hours(24)),
        due_at,
        restore_every_n,
    )
    .await
    .expect("open period");
    tx.commit().await.expect("commit open");
    result
}

#[allow(clippy::too_many_arguments)]
async fn record(
    db: &TestDb,
    org: Uuid,
    period_id: Uuid,
    kind: &str,
    result: &str,
    notes: Option<&str>,
    evidence: Option<&str>,
    actor: Option<Uuid>,
    completed_at: DateTime<Utc>,
) -> core_db::backup_verification::RecordedOutcome {
    let mut tx = org_tx(&db.app, org).await;
    let outcome = core_db::backup_verification::record_result(
        &mut tx,
        org,
        period_id,
        kind,
        result,
        notes,
        evidence,
        actor,
        completed_at,
        None,
        "Backup verification result recorded",
        None,
    )
    .await
    .expect("record result");
    tx.commit().await.expect("commit record");
    outcome
}

async fn followups(
    db: &TestDb,
    org: Uuid,
    client: Uuid,
) -> Vec<core_db::backup_verification::FollowupRow> {
    let mut tx = org_tx(&db.app, org).await;
    let rows = core_db::backup_verification::list_client_followups(&mut tx, org, client)
        .await
        .expect("list followups");
    tx.commit().await.expect("commit");
    rows
}

#[tokio::test]
async fn periods_results_followups_cadence_and_rls() {
    // Fixed UUID range 96200-96299.
    let db = test_db().await;
    let org = seed_org(&db, 96200, "backup-queries-a").await;
    let org2 = seed_org(&db, 96201, "backup-queries-b").await;
    let author = seed_user(&db, org, 96202, "author").await;
    let actor = seed_user(&db, org, 96203, "checker").await;
    let workflow = seed_workflow(&db, org, author, 96204).await;
    let client = seed_client(&db, org, 96205, "Acme Backup").await;
    let first_due = utc(2099, 1, 2, 0, 0);

    // Opening is idempotent per client + workflow + period key.
    let (p1, created) = open(&db, org, workflow, client, "2026-11-01", first_due, 4).await;
    assert!(created);
    assert!(p1.restore_due, "first period is restore-due");
    let (p1_again, created_again) =
        open(&db, org, workflow, client, "2026-11-01", first_due, 4).await;
    assert!(!created_again);
    assert_eq!(p1_again.id, p1.id);

    // A non-due next period while a due restore is unresolved carries the
    // restore forward instead of skipping it.
    let (p2, _) = open(&db, org, workflow, client, "2026-11-02", first_due, 4).await;
    assert!(p2.restore_due, "pending restore carries forward");

    // Complete the restore on p1 and p2, then the cadence skips periods 3-4
    // and requires a restore again on period 5.
    for period in [&p1, &p2] {
        let outcome = record(
            &db,
            org,
            period.id,
            "restore",
            "pass",
            Some("Restore verified"),
            Some("restore-evidence"),
            Some(actor),
            utc(2026, 11, 2, 12, 0),
        )
        .await;
        assert_eq!(outcome.period.restore_result.as_deref(), Some("pass"));
        assert_eq!(outcome.period.restore_verified_by, Some(actor));
        assert_eq!(
            outcome.period.restore_verified_at,
            Some(utc(2026, 11, 2, 12, 0))
        );
    }
    let (p3, _) = open(&db, org, workflow, client, "2026-11-03", first_due, 4).await;
    assert!(!p3.restore_due);
    let (p4, _) = open(&db, org, workflow, client, "2026-11-04", first_due, 4).await;
    assert!(!p4.restore_due);
    let (p5, _) = open(&db, org, workflow, client, "2026-11-05", first_due, 4).await;
    assert!(p5.restore_due, "every-4th period is restore-due");

    // Record a failed verification: real actor, evidence, notes, and exactly
    // one follow-up with a linked ticket. Repeating the failure is idempotent.
    let failed_at = utc(2026, 11, 1, 9, 45);
    let fail = record(
        &db,
        org,
        p1.id,
        "verification",
        "fail",
        Some("Backup job failed for mailbox store"),
        Some("https://backup.test/job/9"),
        Some(actor),
        failed_at,
    )
    .await;
    assert_eq!(fail.period.verification_result.as_deref(), Some("fail"));
    assert_eq!(
        fail.period.verification_notes.as_deref(),
        Some("Backup job failed for mailbox store")
    );
    assert_eq!(
        fail.period.verification_evidence.as_deref(),
        Some("https://backup.test/job/9")
    );
    assert_eq!(fail.period.verified_by, Some(actor));
    assert_eq!(fail.period.verified_at, Some(failed_at));
    let opened = fail.opened_followup.as_ref().expect("follow-up opened");
    assert_eq!(opened.failure_kind, "verification_failed");
    assert!(opened.ticket_id.is_some(), "follow-up links a real ticket");
    assert_eq!(opened.status, "open");

    let repeat = record(
        &db,
        org,
        p1.id,
        "verification",
        "fail",
        Some("Same failure reported again"),
        Some("https://backup.test/job/9"),
        Some(actor),
        failed_at + Duration::minutes(5),
    )
    .await;
    let repeated = repeat.opened_followup.as_ref().expect("existing follow-up");
    assert_eq!(
        repeated.id, opened.id,
        "dedupe keeps one follow-up per period/kind"
    );
    assert_eq!(repeated.ticket_id, opened.ticket_id);
    let rows = followups(&db, org, client).await;
    assert_eq!(
        rows.iter()
            .filter(|f| f.failure_kind == "verification_failed")
            .count(),
        1
    );

    // not_verified records honestly and does not open or resolve follow-ups.
    let not_verified = record(
        &db,
        org,
        p3.id,
        "verification",
        "not_verified",
        Some("Console unreachable"),
        Some("timeout log"),
        Some(actor),
        failed_at + Duration::minutes(10),
    )
    .await;
    assert!(not_verified.opened_followup.is_none());
    assert_eq!(not_verified.resolved_followups, 0);
    assert_eq!(
        not_verified.period.verification_result.as_deref(),
        Some("not_verified")
    );

    // A later pass on the same period resolves the open failure follow-up.
    let pass = record(
        &db,
        org,
        p1.id,
        "verification",
        "pass",
        Some("Backup reran and was verified"),
        Some("https://backup.test/job/10"),
        Some(actor),
        failed_at + Duration::hours(1),
    )
    .await;
    assert_eq!(pass.resolved_followups, 1);
    assert!(pass.opened_followup.is_none());
    let rows = followups(&db, org, client).await;
    let resolved = rows
        .iter()
        .find(|f| f.failure_kind == "verification_failed")
        .expect("follow-up row");
    assert_eq!(resolved.status, "resolved");
    assert!(resolved.resolved_at.is_some());
    assert_eq!(resolved.ticket_id, opened.ticket_id);

    // A restore failure opens its own follow-up kind and a later restore pass
    // resolves it without disturbing the verification follow-up.
    let restore_fail = record(
        &db,
        org,
        p5.id,
        "restore",
        "fail",
        Some("Restore failed"),
        Some("restore-error"),
        Some(actor),
        failed_at + Duration::hours(2),
    )
    .await;
    let restore_followup = restore_fail
        .opened_followup
        .as_ref()
        .expect("restore follow-up opened");
    assert_eq!(restore_followup.failure_kind, "restore_failed");
    assert_ne!(restore_followup.id, opened.id);
    let restore_pass = record(
        &db,
        org,
        p5.id,
        "restore",
        "pass",
        Some("Restore retried"),
        Some("restore-ok"),
        Some(actor),
        failed_at + Duration::hours(3),
    )
    .await;
    assert_eq!(restore_pass.resolved_followups, 1);

    // Invalid kind/result values are a typed refusal, never a stored value.
    let mut tx = org_tx(&db.app, org).await;
    let invalid = core_db::backup_verification::record_result(
        &mut tx,
        org,
        p1.id,
        "verification",
        "maybe",
        None,
        None,
        None,
        Utc::now(),
        None,
        "fallback",
        None,
    )
    .await;
    assert!(invalid.is_err(), "unknown result is refused");
    let invalid_kind = core_db::backup_verification::record_result(
        &mut tx,
        org,
        p1.id,
        "other",
        "pass",
        None,
        None,
        None,
        Utc::now(),
        None,
        "fallback",
        None,
    )
    .await;
    assert!(invalid_kind.is_err(), "unknown kind is refused");
    tx.commit().await.expect("commit");

    // Attention queue: a past-due period with no result, plus a failed
    // result, show up; a future clean period does not.
    let queue_client = seed_client(&db, org, 96206, "Queue Backup").await;
    let now = utc(2026, 12, 31, 12, 0);
    let (past_due, _) = open(
        &db,
        org,
        workflow,
        queue_client,
        "2026-12-01",
        now - Duration::hours(2),
        1,
    )
    .await;
    let (future_clean, _) = open(
        &db,
        org,
        workflow,
        queue_client,
        "2027-01-01",
        now + Duration::days(5),
        1,
    )
    .await;
    let _ = future_clean;
    let (future_failed, _) = open(
        &db,
        org,
        workflow,
        queue_client,
        "2026-12-10",
        now + Duration::days(3),
        1,
    )
    .await;
    record(
        &db,
        org,
        future_failed.id,
        "verification",
        "fail",
        Some("Failed backup job"),
        Some("job-fail"),
        Some(actor),
        now - Duration::minutes(5),
    )
    .await;
    let mut tx = org_tx(&db.app, org).await;
    let attention = core_db::backup_verification::list_attention_queue(
        &mut tx, org, actor, true, now, None, None, 200,
    )
    .await
    .expect("attention queue");
    tx.commit().await.expect("commit");
    assert!(
        attention.iter().any(|row| row.id == past_due.id),
        "past-due missing result is in the attention queue"
    );
    assert!(
        attention.iter().any(|row| row.id == future_failed.id),
        "a failed result keeps the client in the queue"
    );

    // Close the queue probe periods so the overdue sweep below sees only the
    // periods it is meant to sweep.
    record(
        &db,
        org,
        past_due.id,
        "verification",
        "pass",
        Some("Queue probe verified"),
        Some("queue-probe-evidence"),
        Some(actor),
        now - Duration::hours(1),
    )
    .await;
    record(
        &db,
        org,
        past_due.id,
        "restore",
        "pass",
        Some("Queue probe restore verified"),
        Some("queue-probe-restore-evidence"),
        Some(actor),
        now - Duration::minutes(30),
    )
    .await;

    // Sweep: on-time is untouched, missed opens once, restore_missed opens
    // once, replay creates nothing, and later passes resolve.
    let sweep_client = seed_client(&db, org, 96207, "Sweep Backup").await;
    let (missed, _) = open(
        &db,
        org,
        workflow,
        sweep_client,
        "2026-12-05",
        now - Duration::hours(3),
        2,
    )
    .await;
    let (on_time, _) = open(
        &db,
        org,
        workflow,
        sweep_client,
        "2026-12-20",
        now + Duration::days(2),
        2,
    )
    .await;
    let restore_client = seed_client(&db, org, 96208, "Restore Sweep").await;
    let (restore_missed, _) = open(
        &db,
        org,
        workflow,
        restore_client,
        "2026-12-05",
        now - Duration::hours(3),
        4,
    )
    .await;
    assert!(restore_missed.restore_due);
    record(
        &db,
        org,
        restore_missed.id,
        "verification",
        "pass",
        Some("Verified"),
        Some("job-ok"),
        Some(actor),
        now - Duration::hours(2),
    )
    .await;

    let mut tx = org_tx(&db.app, org).await;
    let created = core_db::backup_verification::sweep_overdue_for_org(&mut tx, org, now, 100)
        .await
        .expect("sweep");
    tx.commit().await.expect("commit sweep");
    assert_eq!(created, 2, "one missed and one restore_missed follow-up");

    let missed_rows = followups(&db, org, sweep_client).await;
    assert_eq!(missed_rows.len(), 1);
    assert_eq!(missed_rows[0].failure_kind, "missed");
    assert_eq!(missed_rows[0].period_key, missed.period_key);
    assert!(missed_rows[0].ticket_id.is_some());
    assert!(
        !missed_rows
            .iter()
            .any(|f| f.period_key == on_time.period_key),
        "on-time future period is not swept"
    );
    let restore_rows = followups(&db, org, restore_client).await;
    assert_eq!(restore_rows.len(), 1);
    assert_eq!(restore_rows[0].failure_kind, "restore_missed");
    assert!(restore_rows[0].ticket_id.is_some());

    let mut tx = org_tx(&db.app, org).await;
    let replay = core_db::backup_verification::sweep_overdue_for_org(&mut tx, org, now, 100)
        .await
        .expect("sweep replay");
    tx.commit().await.expect("commit replay");
    assert_eq!(replay, 0, "replay opens no duplicate follow-up");
    assert_eq!(followups(&db, org, sweep_client).await.len(), 1);
    assert_eq!(followups(&db, org, restore_client).await.len(), 1);

    // A later pass resolves the missed follow-up; a restore pass resolves the
    // restore missed follow-up.
    let late_pass = record(
        &db,
        org,
        missed.id,
        "verification",
        "pass",
        Some("Late check completed"),
        Some("late-evidence"),
        Some(actor),
        now + Duration::hours(1),
    )
    .await;
    assert_eq!(late_pass.resolved_followups, 1);
    let late_restore = record(
        &db,
        org,
        restore_missed.id,
        "restore",
        "pass",
        Some("Late restore completed"),
        Some("late-restore-evidence"),
        Some(actor),
        now + Duration::hours(2),
    )
    .await;
    assert_eq!(late_restore.resolved_followups, 1);
    assert_eq!(
        followups(&db, org, sweep_client).await[0].status,
        "resolved"
    );
    assert_eq!(
        followups(&db, org, restore_client).await[0].status,
        "resolved"
    );

    // RLS: another org's transaction sees none of these periods or
    // follow-ups, even when it passes the first org's ids.
    let mut tx2 = org_tx(&db.app, org2).await;
    assert!(
        core_db::backup_verification::get_period(&mut tx2, org, p1.id)
            .await
            .is_err(),
        "foreign period is hidden by RLS"
    );
    let hidden_periods =
        core_db::backup_verification::list_client_periods(&mut tx2, org, client, 50)
            .await
            .expect("rls periods");
    assert!(hidden_periods.is_empty());
    let hidden_followups =
        core_db::backup_verification::list_client_followups(&mut tx2, org, client)
            .await
            .expect("rls followups");
    assert!(hidden_followups.is_empty());
    let hidden_queue = core_db::backup_verification::list_attention_queue(
        &mut tx2, org, actor, true, now, None, None, 200,
    )
    .await
    .expect("rls queue");
    assert!(hidden_queue.is_empty());
    let hidden_sweep = core_db::backup_verification::sweep_overdue_for_org(&mut tx2, org, now, 100)
        .await
        .expect("rls sweep");
    assert_eq!(hidden_sweep, 0);
    let period_count: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM workflow_verification_results WHERE org_id = $1",
        org
    )
    .fetch_one(&mut *tx2)
    .await
    .expect("rls count periods")
    .unwrap_or(0);
    let followup_count: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM workflow_followups WHERE org_id = $1",
        org
    )
    .fetch_one(&mut *tx2)
    .await
    .expect("rls count followups")
    .unwrap_or(0);
    tx2.commit().await.expect("commit org2");
    assert_eq!(
        period_count, 0,
        "workflow_verification_results is org-scoped"
    );
    assert_eq!(followup_count, 0, "workflow_followups is org-scoped");
}

#[tokio::test]
async fn schedule_claim_respects_timezone_dst_and_missed_policy() {
    // Fixed UUID range 96300-96349.
    let db = test_db().await;
    let org = seed_org(&db, 96300, "backup-dst").await;
    let author = seed_user(&db, org, 96301, "author").await;
    let client = seed_client(&db, org, 96302, "DST Client").await;
    let workflow = seed_workflow(&db, org, author, 96303).await;
    let time_of_day = NaiveTime::from_hms_opt(2, 30, 0).expect("time");
    let spec = WorkflowScheduleSpec::new(
        "daily",
        "02:30",
        None,
        None,
        "America/New_York",
        "subject",
        Some("client"),
        Some(client),
    )
    .expect("spec");

    // 2026-03-07 07:30 UTC is 02:30 EST. The next local 02:30 falls on the
    // spring-forward gap (2026-03-08 02:30 does not exist), so the next slot
    // is 2026-03-09 02:30 EDT = 06:30 UTC.
    let first_slot = utc(2026, 3, 7, 7, 30);
    assert_eq!(
        next_run_after(&spec, first_slot).expect("next"),
        utc(2026, 3, 9, 6, 30)
    );

    // A second workflow carries the missed-slot schedule, because one
    // workflow + subject scope holds at most one schedule.
    let workflow2 = fixed_uuid(96306);
    let document = workflow_templates::get("backup-verification")
        .expect("template")
        .document;
    {
        let mut tx = org_tx(&db.app, org).await;
        core_db::automations::insert_workflow_with_filter(
            &mut *tx,
            workflow2,
            org,
            Some(author),
            "Backup verification missed",
            "trigger.schedule",
            AutomationSubjectKind::Client,
            json!({}),
            document,
        )
        .await
        .expect("workflow2");
        tx.commit().await.expect("commit workflow2");
    }

    let schedule_id = fixed_uuid(96304);
    let missed_schedule_id = fixed_uuid(96305);
    {
        let mut tx = org_tx(&db.app, org).await;
        for (id, workflow_id, next_run) in [
            (schedule_id, workflow, first_slot),
            (missed_schedule_id, workflow2, utc(2026, 3, 1, 7, 30)),
        ] {
            core_db::workflow_schedules::insert(
                &mut tx,
                id,
                org,
                author,
                &core_db::workflow_schedules::ScheduleFields {
                    workflow_id,
                    name: "Backup DST check".into(),
                    cadence: "daily".into(),
                    time_of_day,
                    day_of_week: None,
                    day_of_month: None,
                    timezone: "America/New_York".into(),
                    scope_kind: "subject".into(),
                    scope_key: format!("subject:client:{client}"),
                    subject_kind: Some("client".into()),
                    subject_id: Some(client),
                    enabled: true,
                    next_run_at: next_run,
                },
            )
            .await
            .expect("schedule");
        }
        let inputs = json!({
            "responsible_team": "Network operations",
            "backup_sources": "Veeam nightly",
            "restore_check_every_n": 4,
        });
        core_db::workflow_schedules::set_inputs(&mut tx, org, schedule_id, &inputs)
            .await
            .expect("set inputs");
        let stored = core_db::workflow_schedules::get_inputs(&mut tx, org, schedule_id)
            .await
            .expect("get inputs");
        assert_eq!(stored, inputs, "typed schedule inputs round-trip");
        tx.commit().await.expect("commit schedules");
    }

    // Claim just after the 2026-03-07 slot: fires once, enqueues the run job
    // with typed inputs, and advances across the DST gap to 06:30 UTC.
    let now = utc(2026, 3, 7, 9, 0);
    let mut tx = org_tx(&db.app, org).await;
    let claimed = core_db::workflow_schedules::claim_due(&mut tx, now, 100)
        .await
        .expect("claim");
    tx.commit().await.expect("commit claim");
    let fired = claimed
        .iter()
        .find(|slot| slot.schedule.id == schedule_id)
        .expect("dst schedule claimed");
    assert!(fired.fires);
    assert_eq!(fired.slot, first_slot);
    assert_eq!(fired.next_run_at, utc(2026, 3, 9, 6, 30));
    let job_id = fired.job_id.expect("fired slot enqueues a resume job");
    let mut tx = org_tx(&db.app, org).await;
    let payload: Value = sqlx::query_scalar!("SELECT payload FROM jobs WHERE id = $1", job_id)
        .fetch_one(&mut *tx)
        .await
        .expect("job payload");
    tx.commit().await.expect("commit");
    assert_eq!(payload["trigger_kind"], json!("schedule"));
    assert_eq!(payload["subject_kind"], json!("client"));
    assert_eq!(payload["subject_id"], json!(client.to_string()));
    assert_eq!(payload["inputs"]["restore_check_every_n"], json!(4));
    assert_eq!(
        payload["inputs"]["responsible_team"],
        json!("Network operations")
    );

    // The second schedule's stored slot (Mar 1) is behind a later occurrence
    // at Mar 7, so the claim records a missed slot and enqueues no job.
    let mut tx = org_tx(&db.app, org).await;
    let missed = claimed
        .iter()
        .find(|slot| slot.schedule.id == missed_schedule_id)
        .expect("missed schedule claimed");
    assert!(
        !missed.fires,
        "a stale slot behind a later occurrence is missed"
    );
    assert!(missed.job_id.is_none());
    assert_eq!(missed.next_run_at, utc(2026, 3, 9, 6, 30));
    let ledger = core_db::workflow_schedules::list_slot_runs(&mut tx, org, missed_schedule_id, 10)
        .await
        .expect("ledger");
    tx.commit().await.expect("commit ledger");
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0]["status"], json!("missed"));

    // The same claim instant again claims nothing: the slots advanced.
    let mut tx = org_tx(&db.app, org).await;
    let again = core_db::workflow_schedules::claim_due(&mut tx, now, 100)
        .await
        .expect("claim again");
    tx.commit().await.expect("commit again");
    assert!(again.is_empty());
}
