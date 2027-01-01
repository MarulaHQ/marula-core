//! Live-database worker tests for backup verification (issue #414):
//! overdue sweeps create one missed/restore_missed follow-up per period and
//! replay cleanly, and the schedule sweep records a missed slot with its
//! follow-ups in the configured timezone without creating duplicates.
//!
//! The sweeps are global over the database, so the two cases serialize on a
//! process lock and share one reset+migrated schema, matching the other
//! worker suites.

use chrono::{Duration, NaiveTime, TimeZone, Utc};
use core_domain::automations::AutomationSubjectKind;
use core_domain::workflow_schedules::WorkflowScheduleSpec;
use core_domain::workflow_templates;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

static SWEEP_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn test_pool() -> PgPool {
    static BOOTSTRAP: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let url = BOOTSTRAP
        .get_or_init(|| async {
            let url = std::env::var("MARULA_TEST_DATABASE_URL")
                .or_else(|_| std::env::var("DATABASE_URL"))
                .expect(
                    "set MARULA_TEST_DATABASE_URL (or DATABASE_URL) to a privileged \
                     Postgres for the backup verification sweep test",
                );
            let admin = core_db::connect(&url).await.expect("connect");
            sqlx::query(
                "DO $$ BEGIN DROP SCHEMA IF EXISTS ops CASCADE; DROP SCHEMA IF EXISTS public CASCADE; END $$",
            )
            .execute(&admin)
            .await
            .expect("drop schema");
            sqlx::query("CREATE SCHEMA public")
                .execute(&admin)
                .await
                .expect("create schema");
            core_db::run_migrations(&admin).await.expect("migrations");
            url
        })
        .await
        .clone();
    core_db::connect(&url).await.expect("pool")
}

struct Seeded {
    org_id: Uuid,
    user_id: Uuid,
    workflow_id: Uuid,
}

async fn seed_org(pool: &PgPool, prefix: &str) -> Seeded {
    let org_id = Uuid::now_v7();
    let user_id = Uuid::now_v7();
    let workflow_id = Uuid::now_v7();
    let slug = format!("{prefix}-{}", org_id.simple());
    let mut tx = pool.begin().await.expect("begin seed");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    core_db::orgs::insert_org(&mut *tx, org_id, "Backup Worker Co", &slug, "BKW")
        .await
        .expect("org");
    core_db::orgs::seed_default_roles(&mut tx, org_id)
        .await
        .expect("roles");
    core_db::orgs::seed_default_board(&mut tx, org_id)
        .await
        .expect("board");
    core_db::users::create_user(
        &mut *tx,
        user_id,
        org_id,
        &format!("owner-{}@backup-worker.test", org_id.simple()),
        "Owner",
        "argon2hash",
        "UTC",
    )
    .await
    .expect("user");
    let document = workflow_templates::get("backup-verification")
        .expect("backup-verification template ships")
        .document;
    core_db::automations::insert_workflow_with_filter(
        &mut *tx,
        workflow_id,
        org_id,
        Some(user_id),
        "Backup verification",
        "trigger.schedule",
        AutomationSubjectKind::Client,
        json!({}),
        document,
    )
    .await
    .expect("workflow");
    tx.commit().await.expect("commit seed");
    Seeded {
        org_id,
        user_id,
        workflow_id,
    }
}

async fn seed_client(pool: &PgPool, org_id: Uuid, name: &str) -> Uuid {
    let client_id = Uuid::now_v7();
    let mut tx = pool.begin().await.expect("begin client");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    core_db::clients::create_client(&mut *tx, org_id, client_id, name, None)
        .await
        .expect("client");
    tx.commit().await.expect("commit client");
    client_id
}

async fn open_period(
    pool: &PgPool,
    org_id: Uuid,
    workflow_id: Uuid,
    client_id: Uuid,
    period_key: &str,
    due_at: chrono::DateTime<Utc>,
    restore_every_n: i64,
) -> core_db::backup_verification::VerificationPeriodRow {
    let mut tx = pool.begin().await.expect("begin period");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let (period, _) = core_db::backup_verification::open_period(
        &mut tx,
        org_id,
        workflow_id,
        None,
        client_id,
        period_key,
        Some(due_at - Duration::hours(24)),
        due_at,
        restore_every_n,
    )
    .await
    .expect("open period");
    tx.commit().await.expect("commit period");
    period
}

async fn record_pass(
    pool: &PgPool,
    org_id: Uuid,
    period_id: Uuid,
    actor: Uuid,
    now: chrono::DateTime<Utc>,
) -> core_db::backup_verification::RecordedOutcome {
    let mut tx = pool.begin().await.expect("begin record");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let outcome = core_db::backup_verification::record_result(
        &mut tx,
        org_id,
        period_id,
        "verification",
        "pass",
        Some("Verified in worker sweep test"),
        Some("sweep-evidence"),
        Some(actor),
        now,
        None,
        "Backup verification result recorded",
        None,
    )
    .await
    .expect("record pass");
    tx.commit().await.expect("commit record");
    outcome
}

async fn list_followups(
    pool: &PgPool,
    org_id: Uuid,
    client_id: Uuid,
) -> Vec<core_db::backup_verification::FollowupRow> {
    let mut tx = pool.begin().await.expect("begin followups");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let rows = core_db::backup_verification::list_client_followups(&mut tx, org_id, client_id)
        .await
        .expect("list followups");
    tx.commit().await.expect("commit followups");
    rows
}

#[tokio::test]
async fn overdue_sweep_opens_missed_and_restore_missed_once_and_replays_cleanly() {
    let _serial = SWEEP_TEST_LOCK.lock().await;
    let pool = test_pool().await;
    let seeded = seed_org(&pool, "overdue").await;
    let now = Utc::now();

    let on_time_client = seed_client(&pool, seeded.org_id, "On Time Client").await;
    let missed_client = seed_client(&pool, seeded.org_id, "Missed Client").await;
    let restore_client = seed_client(&pool, seeded.org_id, "Restore Missed Client").await;

    // On-time period: due in the future, no result. Must stay untouched.
    let on_time = open_period(
        &pool,
        seeded.org_id,
        seeded.workflow_id,
        on_time_client,
        "2026-12-20",
        now + Duration::days(2),
        4,
    )
    .await;

    // Missed period: past due with no verification result.
    let missed = open_period(
        &pool,
        seeded.org_id,
        seeded.workflow_id,
        missed_client,
        "2026-12-05",
        now - Duration::hours(2),
        4,
    )
    .await;

    // Restore missed: verification passed, restore due, but the restore is
    // still missing past due.
    let restore_period = open_period(
        &pool,
        seeded.org_id,
        seeded.workflow_id,
        restore_client,
        "2026-12-05",
        now - Duration::hours(2),
        4,
    )
    .await;
    assert!(restore_period.restore_due);
    let verified = record_pass(
        &pool,
        seeded.org_id,
        restore_period.id,
        seeded.user_id,
        now - Duration::hours(1),
    )
    .await;
    assert_eq!(verified.period.verification_result.as_deref(), Some("pass"));

    let created = worker::backup_verification_sweep::sweep_once(&pool)
        .await
        .expect("overdue sweep");
    assert_eq!(created, 2, "one missed and one restore_missed follow-up");

    let missed_rows = list_followups(&pool, seeded.org_id, missed_client).await;
    assert_eq!(missed_rows.len(), 1);
    assert_eq!(missed_rows[0].failure_kind, "missed");
    assert_eq!(missed_rows[0].period_key, missed.period_key);
    assert!(missed_rows[0].ticket_id.is_some());
    assert_eq!(missed_rows[0].status, "open");

    let restore_rows = list_followups(&pool, seeded.org_id, restore_client).await;
    assert_eq!(restore_rows.len(), 1);
    assert_eq!(restore_rows[0].failure_kind, "restore_missed");
    assert!(restore_rows[0].ticket_id.is_some());
    assert_eq!(restore_rows[0].status, "open");

    let on_time_rows = list_followups(&pool, seeded.org_id, on_time_client).await;
    assert!(on_time_rows.is_empty(), "an on-time period is not swept");
    let _ = on_time;

    // Replay opens nothing new and allocates no second ticket.
    let ticket_count_before: i64 = {
        let mut tx = pool.begin().await.expect("begin count");
        core_db::set_org(&mut tx, seeded.org_id)
            .await
            .expect("set_org");
        let count: i64 = sqlx::query_scalar!(
            "SELECT count(*)::bigint FROM tickets WHERE org_id = $1 AND client_id = $2",
            seeded.org_id,
            missed_client
        )
        .fetch_one(&mut *tx)
        .await
        .expect("ticket count")
        .unwrap_or(0);
        tx.commit().await.expect("commit count");
        count
    };
    assert_eq!(ticket_count_before, 1);
    let replay = worker::backup_verification_sweep::sweep_once(&pool)
        .await
        .expect("overdue sweep replay");
    assert_eq!(replay, 0, "replay creates no duplicate follow-up");
    assert_eq!(
        list_followups(&pool, seeded.org_id, missed_client)
            .await
            .len(),
        1
    );
    assert_eq!(
        list_followups(&pool, seeded.org_id, restore_client)
            .await
            .len(),
        1
    );
    let ticket_count_after: i64 = {
        let mut tx = pool.begin().await.expect("begin count");
        core_db::set_org(&mut tx, seeded.org_id)
            .await
            .expect("set_org");
        let count: i64 = sqlx::query_scalar!(
            "SELECT count(*)::bigint FROM tickets WHERE org_id = $1 AND client_id = $2",
            seeded.org_id,
            missed_client
        )
        .fetch_one(&mut *tx)
        .await
        .expect("ticket count")
        .unwrap_or(0);
        tx.commit().await.expect("commit count");
        count
    };
    assert_eq!(ticket_count_after, 1, "replay allocates no second ticket");

    // A later pass on each period resolves its follow-up.
    let late_verification = record_pass(
        &pool,
        seeded.org_id,
        missed.id,
        seeded.user_id,
        now + Duration::minutes(5),
    )
    .await;
    assert_eq!(late_verification.resolved_followups, 1);
    let restore_fix = {
        let mut tx = pool.begin().await.expect("begin restore");
        core_db::set_org(&mut tx, seeded.org_id)
            .await
            .expect("set_org");
        let outcome = core_db::backup_verification::record_result(
            &mut tx,
            seeded.org_id,
            restore_period.id,
            "restore",
            "pass",
            Some("Restore caught up after the miss"),
            Some("restore-sweep-evidence"),
            Some(seeded.user_id),
            now + Duration::minutes(10),
            None,
            "Backup verification result recorded",
            None,
        )
        .await
        .expect("record restore pass");
        tx.commit().await.expect("commit restore");
        outcome
    };
    assert_eq!(restore_fix.resolved_followups, 1);
    assert_eq!(
        list_followups(&pool, seeded.org_id, missed_client).await[0].status,
        "resolved"
    );
    assert_eq!(
        list_followups(&pool, seeded.org_id, restore_client).await[0].status,
        "resolved"
    );
}

#[tokio::test]
async fn schedule_sweep_records_missed_slot_with_inputs_and_timezone_without_replay() {
    let _serial = SWEEP_TEST_LOCK.lock().await;
    let pool = test_pool().await;
    let seeded = seed_org(&pool, "schedule-sweep").await;
    let client_id = seed_client(&pool, seeded.org_id, "Scheduled Miss Client").await;

    let now = Utc::now();
    let stored_slot = Utc
        .timestamp_opt((now - Duration::days(3)).timestamp(), 0)
        .single()
        .expect("whole-second slot");
    let schedule_id = Uuid::now_v7();
    let inputs = json!({
        "responsible_team": "Network operations",
        "backup_sources": "Veeam nightly",
        "restore_check_every_n": 4,
        "escalation_assignee_id": seeded.user_id.to_string(),
    });
    {
        let mut tx = pool.begin().await.expect("begin schedule");
        core_db::set_org(&mut tx, seeded.org_id)
            .await
            .expect("set_org");
        core_db::workflow_schedules::insert(
            &mut tx,
            schedule_id,
            seeded.org_id,
            seeded.user_id,
            &core_db::workflow_schedules::ScheduleFields {
                workflow_id: seeded.workflow_id,
                name: "Backup check America/New_York".into(),
                cadence: "daily".into(),
                time_of_day: NaiveTime::from_hms_opt(2, 30, 0).expect("time"),
                day_of_week: None,
                day_of_month: None,
                timezone: "America/New_York".into(),
                scope_kind: "subject".into(),
                scope_key: format!("subject:client:{client_id}"),
                subject_kind: Some("client".into()),
                subject_id: Some(client_id),
                enabled: true,
                next_run_at: stored_slot,
            },
        )
        .await
        .expect("schedule insert");
        core_db::workflow_schedules::set_inputs(&mut tx, seeded.org_id, schedule_id, &inputs)
            .await
            .expect("set inputs");
        tx.commit().await.expect("commit schedule");
    }

    let claimed = worker::workflow_schedule_sweep::sweep_once(&pool, 100)
        .await
        .expect("schedule sweep");
    assert_eq!(claimed, 1, "one stale schedule slot is claimed");

    let mut tx = pool.begin().await.expect("begin check");
    core_db::set_org(&mut tx, seeded.org_id)
        .await
        .expect("set_org");
    let schedule = core_db::workflow_schedules::get(&mut tx, seeded.org_id, schedule_id)
        .await
        .expect("schedule row");
    let ledger =
        core_db::workflow_schedules::list_slot_runs(&mut tx, seeded.org_id, schedule_id, 10)
            .await
            .expect("ledger");
    let periods =
        core_db::backup_verification::list_client_periods(&mut tx, seeded.org_id, client_id, 10)
            .await
            .expect("periods");
    tx.commit().await.expect("commit check");

    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0]["status"], json!("missed"));
    assert_eq!(ledger[0]["job_id"], serde_json::Value::Null);
    assert!(schedule.last_run_at.is_none(), "a missed slot is not a run");
    assert!(
        schedule.next_run_at > now,
        "schedule advances past the missed slot"
    );
    let spec = WorkflowScheduleSpec::new(
        "daily",
        "02:30",
        None,
        None,
        "America/New_York",
        "subject",
        Some("client"),
        Some(client_id),
    )
    .expect("spec");
    let tz: chrono_tz::Tz = spec.timezone.parse().expect("tz");
    let local_next = schedule.next_run_at.with_timezone(&tz);
    assert_eq!(local_next.format("%H:%M").to_string(), "02:30");

    assert_eq!(periods.len(), 1);
    assert_eq!(
        periods[0].period_key,
        stored_slot.format("%Y-%m-%d").to_string()
    );
    assert_eq!(periods[0].client_id, client_id);
    assert_eq!(periods[0].workflow_id, Some(seeded.workflow_id));
    assert_eq!(periods[0].verified_by, None);

    let followups = list_followups(&pool, seeded.org_id, client_id).await;
    assert_eq!(
        followups.len(),
        2,
        "missed verification + missed restore due"
    );
    assert!(followups
        .iter()
        .any(|f| f.failure_kind == "missed" && f.ticket_id.is_some()));
    assert!(followups
        .iter()
        .any(|f| f.failure_kind == "restore_missed" && f.ticket_id.is_some()));

    // Replaying the schedule sweep claims nothing and creates no duplicate.
    let replay = worker::workflow_schedule_sweep::sweep_once(&pool, 100)
        .await
        .expect("schedule sweep replay");
    assert_eq!(replay, 0);
    assert_eq!(
        list_followups(&pool, seeded.org_id, client_id).await.len(),
        2
    );
}
