//! Live-database worker tests for patch-window schedules (issue #416).
//!
//! Covers the per-client schedule firing one prep run with its typed inputs
//! (lead time, timezone, responsible team/contacts), timezone/DST slot math,
//! missed slots recorded and skipped without a backlog, and replay producing
//! no duplicate ledger row or queue job.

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
                     Postgres for the patch-window sweep test",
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
    core_db::orgs::insert_org(&mut *tx, org_id, "Patch Worker Co", &slug, "PWP")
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
        &format!("owner-{}@patch-worker.test", org_id.simple()),
        "Owner",
        "argon2hash",
        "UTC",
    )
    .await
    .expect("user");
    let document = workflow_templates::get("patch-window-prep")
        .expect("patch-window-prep template ships")
        .document;
    core_db::automations::insert_workflow_with_filter(
        &mut *tx,
        workflow_id,
        org_id,
        Some(user_id),
        "Patch-window prep",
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

async fn seed_schedule(
    pool: &PgPool,
    seeded: &Seeded,
    client_id: Uuid,
    next_run_at: chrono::DateTime<Utc>,
    inputs: &serde_json::Value,
) -> Uuid {
    let schedule_id = Uuid::now_v7();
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
            name: "Patch window America/New_York".into(),
            cadence: "daily".into(),
            time_of_day: NaiveTime::from_hms_opt(9, 0, 0).expect("time"),
            day_of_week: None,
            day_of_month: None,
            timezone: "America/New_York".into(),
            scope_kind: "subject".into(),
            scope_key: format!("subject:client:{client_id}"),
            subject_kind: Some("client".into()),
            subject_id: Some(client_id),
            enabled: true,
            next_run_at,
        },
    )
    .await
    .expect("schedule insert");
    core_db::workflow_schedules::set_inputs(&mut tx, seeded.org_id, schedule_id, inputs)
        .await
        .expect("set inputs");
    tx.commit().await.expect("commit schedule");
    schedule_id
}

async fn ledger(pool: &PgPool, org_id: Uuid, schedule_id: Uuid) -> Vec<serde_json::Value> {
    let mut tx = pool.begin().await.expect("begin ledger");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let rows = core_db::workflow_schedules::list_slot_runs(&mut tx, org_id, schedule_id, 10)
        .await
        .expect("ledger");
    tx.commit().await.expect("commit ledger");
    rows
}

async fn queued_jobs(pool: &PgPool, org_id: Uuid, dedupe_prefix: &str) -> i64 {
    let mut tx = pool.begin().await.expect("begin jobs");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND dedupe_key LIKE $2",
    )
    .bind(org_id)
    .bind(format!("{dedupe_prefix}%"))
    .fetch_one(&mut *tx)
    .await
    .expect("job count");
    tx.commit().await.expect("commit jobs");
    count
}

#[tokio::test]
async fn schedule_sweep_fires_one_prep_run_with_inputs_and_dst_slot_math() {
    let _serial = SWEEP_TEST_LOCK.lock().await;
    let pool = test_pool().await;
    let seeded = seed_org(&pool, "patch-fire").await;
    let client_id = seed_client(&pool, seeded.org_id, "Scheduled Patch Client").await;

    let now = Utc::now();
    let stored_slot = Utc
        .timestamp_opt((now - Duration::seconds(10)).timestamp(), 0)
        .single()
        .expect("whole-second slot");
    let inputs = json!({
        "lead_time_hours": 48,
        "duration_hours": 3,
        "scope": "Acme HQ workstations",
        "responsible_user_id": seeded.user_id.to_string(),
        "responsible_team": "Network operations",
        "notify_emails": "it@patch.example",
        "maintenance_note": "Change freeze ends Friday",
        "send_notice": true,
        "followup_on_incomplete": true,
    });
    let schedule_id = seed_schedule(&pool, &seeded, client_id, stored_slot, &inputs).await;

    let claimed = worker::workflow_schedule_sweep::sweep_once(&pool, 100)
        .await
        .expect("schedule sweep");
    assert_eq!(claimed, 1, "the due current slot fires once");

    let mut tx = pool.begin().await.expect("begin check");
    core_db::set_org(&mut tx, seeded.org_id)
        .await
        .expect("set_org");
    let schedule = core_db::workflow_schedules::get(&mut tx, seeded.org_id, schedule_id)
        .await
        .expect("schedule row");
    let rows = core_db::workflow_schedules::list_slot_runs(&mut tx, seeded.org_id, schedule_id, 10)
        .await
        .expect("ledger");
    tx.commit().await.expect("commit check");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], json!("started"));
    assert!(rows[0]["job_id"].is_string());
    assert!(schedule.last_run_at.is_some());
    let tz: chrono_tz::Tz = "America/New_York".parse().expect("tz");
    assert_eq!(
        schedule
            .next_run_at
            .with_timezone(&tz)
            .format("%H:%M")
            .to_string(),
        "09:00",
        "the next slot keeps the wall-clock time in the schedule timezone"
    );
    assert_eq!(
        queued_jobs(&pool, seeded.org_id, "workflow.schedule:").await,
        1
    );

    let mut tx = pool.begin().await.expect("begin job check");
    core_db::set_org(&mut tx, seeded.org_id)
        .await
        .expect("set_org");
    let payload: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM jobs WHERE org_id = $1 AND dedupe_key = $2")
            .bind(seeded.org_id)
            .bind(format!(
                "workflow.schedule:{schedule_id}:{}",
                stored_slot.timestamp()
            ))
            .fetch_one(&mut *tx)
            .await
            .expect("job payload");
    tx.commit().await.expect("commit job check");
    assert_eq!(payload["trigger_kind"], json!("schedule"));
    assert_eq!(payload["subject_kind"], json!("client"));
    assert_eq!(payload["subject_id"], json!(client_id.to_string()));
    assert_eq!(payload["inputs"], inputs);
    assert_eq!(payload["schedule_slot"], json!(stored_slot.to_rfc3339()));

    // Replaying the sweep claims nothing and enqueues no second job.
    let replay = worker::workflow_schedule_sweep::sweep_once(&pool, 100)
        .await
        .expect("schedule sweep replay");
    assert_eq!(replay, 0, "replay claims no duplicate slot");
    assert_eq!(
        queued_jobs(&pool, seeded.org_id, "workflow.schedule:").await,
        1
    );
    assert_eq!(ledger(&pool, seeded.org_id, schedule_id).await.len(), 1);

    // Timezone/DST correctness for the stored spec: a daily 09:00
    // America/New_York schedule advances from EST (14:00 UTC) to EDT
    // (13:00 UTC) across the spring-forward date.
    let spec = WorkflowScheduleSpec::new(
        "daily",
        "09:00",
        None,
        None,
        "America/New_York",
        "subject",
        Some("client"),
        Some(client_id),
    )
    .expect("spec");
    let before_dst = Utc.with_ymd_and_hms(2027, 3, 13, 15, 0, 0).unwrap();
    let next =
        core_domain::workflow_schedules::next_run_after(&spec, before_dst).expect("next after");
    assert_eq!(
        next,
        Utc.with_ymd_and_hms(2027, 3, 14, 13, 0, 0).unwrap(),
        "after the spring-forward date the same local 09:00 is 13:00 UTC"
    );
}

#[tokio::test]
async fn missed_patch_window_slot_is_recorded_once_and_never_replayed() {
    let _serial = SWEEP_TEST_LOCK.lock().await;
    let pool = test_pool().await;
    let seeded = seed_org(&pool, "patch-missed").await;
    let client_id = seed_client(&pool, seeded.org_id, "Missed Patch Client").await;

    let now = Utc::now();
    let stored_slot = Utc
        .timestamp_opt((now - Duration::days(3)).timestamp(), 0)
        .single()
        .expect("whole-second slot");
    let schedule_id = seed_schedule(
        &pool,
        &seeded,
        client_id,
        stored_slot,
        &json!({ "lead_time_hours": 48, "responsible_team": "operations" }),
    )
    .await;

    let claimed = worker::workflow_schedule_sweep::sweep_once(&pool, 100)
        .await
        .expect("schedule sweep");
    assert_eq!(claimed, 1);

    let mut tx = pool.begin().await.expect("begin check");
    core_db::set_org(&mut tx, seeded.org_id)
        .await
        .expect("set_org");
    let schedule = core_db::workflow_schedules::get(&mut tx, seeded.org_id, schedule_id)
        .await
        .expect("schedule row");
    let rows = core_db::workflow_schedules::list_slot_runs(&mut tx, seeded.org_id, schedule_id, 10)
        .await
        .expect("ledger");
    tx.commit().await.expect("commit check");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], json!("missed"));
    assert_eq!(rows[0]["job_id"], serde_json::Value::Null);
    assert!(schedule.last_run_at.is_none(), "a missed slot is not a run");
    assert!(schedule.next_run_at > now);
    assert_eq!(
        queued_jobs(&pool, seeded.org_id, "workflow.schedule:").await,
        0
    );
    let mut tx = pool.begin().await.expect("begin windows");
    core_db::set_org(&mut tx, seeded.org_id)
        .await
        .expect("set_org");
    let windows = core_db::patch_window::list_client_windows(&mut tx, seeded.org_id, client_id, 10)
        .await
        .expect("windows");
    tx.commit().await.expect("commit windows");
    assert!(
        windows.is_empty(),
        "a missed slot never fakes a prep window"
    );

    let replay = worker::workflow_schedule_sweep::sweep_once(&pool, 100)
        .await
        .expect("schedule sweep replay");
    assert_eq!(
        replay, 0,
        "replaying the sweep adds no duplicate missed row"
    );
    assert_eq!(ledger(&pool, seeded.org_id, schedule_id).await.len(), 1);
    assert_eq!(
        queued_jobs(&pool, seeded.org_id, "workflow.schedule:").await,
        0
    );
}
