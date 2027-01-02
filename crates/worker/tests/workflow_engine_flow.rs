//! End-to-end executor flows for the workflow engine expansion (issue #525):
//! human.task parks/resumes/waives/expires, works inside flow.foreach, and a
//! scheduled start is refused when no valid schedule exists.
//!
//! Database selection follows the worker suite contract:
//! MARULA_TEST_DATABASE_URL or DATABASE_URL, schema reset ONCE per process.

use core_db::queue::ClaimedJob;
use core_db::{automations, orgs, users};
use core_domain::automations::AutomationSubjectKind;
use core_domain::workflow_document::{WorkflowCursor, DOCUMENT_VERSION};
use core_domain::workflow_runs::RunStatus;
use core_domain::workflow_tasks::TaskStatus;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;
use worker::effects::{EffectOutcome, RecordingEffectApi};
use worker::workflow::{process_resume_job, JobOutcome};

const SLOT: u128 = 0xC0DE_5525_0000_0000_0000_0000_0000_0000;

async fn test_pool() -> PgPool {
    static BOOTSTRAP: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let url = BOOTSTRAP
        .get_or_init(|| async {
            let url = std::env::var("MARULA_TEST_DATABASE_URL")
                .or_else(|_| std::env::var("DATABASE_URL"))
                .expect("set MARULA_TEST_DATABASE_URL (or DATABASE_URL)");
            let admin = core_db::connect(&url).await.expect("connect");
            sqlx::query(
                "DO $$ BEGIN DROP SCHEMA IF EXISTS ops CASCADE; \
                 DROP SCHEMA IF EXISTS public CASCADE; END $$",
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

struct LegacyStepRow {
    step_index: i32,
    node_id: String,
}

struct Fixture {
    org: Uuid,
    author: Uuid,
    rule: Uuid,
}

async fn seed(pool: &PgPool, slot: u128, trigger_event: &str, definition: Value) -> Fixture {
    let org = Uuid::from_u128(SLOT + slot * 10u128);
    let author = Uuid::from_u128(SLOT + slot * 10u128 + 1);
    let rule = Uuid::from_u128(SLOT + slot * 10u128 + 2);
    let slug = format!("engine-{slot}");
    let mut conn = pool.acquire().await.expect("connection");
    orgs::insert_org(&mut *conn, org, "Engine Co", &slug, "ENG")
        .await
        .expect("org");
    orgs::seed_default_roles(&mut conn, org)
        .await
        .expect("roles");
    users::create_user(
        &mut *conn,
        author,
        org,
        &format!("author@{slug}.test"),
        "Author",
        "argon2hash",
        "UTC",
    )
    .await
    .expect("user");
    automations::insert_workflow_with_filter(
        &mut *conn,
        rule,
        org,
        Some(author),
        "Engine flow",
        trigger_event,
        AutomationSubjectKind::Organization,
        json!({}),
        definition,
    )
    .await
    .expect("rule");
    Fixture { org, author, rule }
}

fn doc(nodes: Value, edges: Value) -> Value {
    json!({
        "version": DOCUMENT_VERSION,
        "nodes": nodes,
        "edges": edges,
        "loop_max_depth": 2
    })
}

fn human_task_doc(on_expiry: &str) -> Value {
    doc(
        json!([
            {
                "id": "task",
                "node_type": "human.task",
                "params": {
                    "title": "Do the work",
                    "assignee": { "kind": "starter" },
                    "expiresIn": "24h",
                    "onExpiry": on_expiry,
                    "evidence": { "requireNote": true, "minAttachments": 0 }
                }
            },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ]),
        json!([{ "from": "task", "to": "stop" }]),
    )
}

async fn enqueue(pool: &PgPool, job: &ClaimedJob) {
    sqlx::query!(
        "INSERT INTO jobs (id, org_id, kind, payload, status, attempts, max_attempts, updated_at) \
         VALUES ($1, $2, $3, $4, 'running', $5, $6, now())",
        job.id,
        job.org_id,
        job.kind.as_str(),
        job.payload,
        job.attempts,
        job.max_attempts
    )
    .execute(pool)
    .await
    .expect("queue row");
}

fn job(org: Uuid, payload: Value) -> ClaimedJob {
    ClaimedJob {
        id: Uuid::now_v7(),
        org_id: org,
        kind: core_domain::workflow_runs::WORKFLOW_RESUME_JOB.to_string(),
        payload,
        attempts: 1,
        max_attempts: 5,
        claimed_by: "workflow-engine-suite".to_string(),
    }
}

async fn start_manual(pool: &PgPool, fx: &Fixture, inputs: Value) -> Uuid {
    let effects = RecordingEffectApi::new(EffectOutcome::Applied);
    let start = job(
        fx.org,
        json!({
            "op": "start",
            "rule_id": fx.rule,
            "trigger_kind": "manual",
            "starter_user_id": fx.author,
            "subject_kind": "organization",
            "inputs": inputs,
            "event": {},
            "event_type": "workflow.manual",
            "event_entity": "organization"
        }),
    );
    enqueue(pool, &start).await;
    let result = process_resume_job(pool, &effects, &start).await;
    assert!(
        matches!(result.outcome, JobOutcome::Done),
        "start settles: {}",
        result.error
    );
    sqlx::query_scalar!(
        "SELECT id FROM workflow_runs WHERE org_id = $1 AND rule_id = $2 \
         ORDER BY created_at DESC LIMIT 1",
        fx.org,
        fx.rule
    )
    .fetch_one(pool)
    .await
    .expect("run id")
}

async fn resume(pool: &PgPool, fx: &Fixture, run_id: Uuid) -> JobOutcome {
    let effects = RecordingEffectApi::new(EffectOutcome::Applied);
    let wake = job(fx.org, json!({ "op": "resume", "run_id": run_id }));
    enqueue(pool, &wake).await;
    let result = process_resume_job(pool, &effects, &wake).await;
    assert!(
        matches!(result.outcome, JobOutcome::Done),
        "resume settles: {}",
        result.error
    );
    result.outcome
}

async fn latest_run_status(pool: &PgPool, org: Uuid, rule: Uuid) -> (Uuid, String) {
    let row = sqlx::query!(
        "SELECT id, status FROM workflow_runs WHERE org_id = $1 AND rule_id = $2 \
         ORDER BY created_at DESC, id DESC LIMIT 1",
        org,
        rule
    )
    .fetch_one(pool)
    .await
    .expect("latest run");
    (row.id, row.status)
}

#[tokio::test]
async fn human_task_parks_completes_waives_and_expires() {
    let pool = test_pool().await;

    // Complete path.
    let fx = seed(&pool, 1, "ticket.created", human_task_doc("fail")).await;
    let run_id = start_manual(&pool, &fx, json!({})).await;
    let (_, status) = latest_run_status(&pool, fx.org, fx.rule).await;
    assert_eq!(status, "waiting", "the human task parks the run");
    let task = core_db::workflow_tasks::get_task_for_node(
        &mut pool.acquire().await.expect("conn"),
        fx.org,
        run_id,
        "task",
        0,
    )
    .await
    .expect("task created");
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.assignee_user_id, Some(fx.author));
    // Completing without the required note is rejected by the domain rule;
    // the worker reports the completion through the API, so here we write the
    // completed row directly and prove the resume continues the run.
    core_db::workflow_tasks::complete_task(
        &mut pool.acquire().await.expect("conn"),
        fx.org,
        task.id,
        fx.author,
        Some("done"),
        &json!({}),
        &json!([]),
        chrono::Utc::now(),
    )
    .await
    .expect("complete");
    resume(&pool, &fx, run_id).await;
    let (_, status) = latest_run_status(&pool, fx.org, fx.rule).await;
    assert_eq!(status, "succeeded");

    // Waive path.
    let fx_w = seed(&pool, 2, "ticket.created", human_task_doc("continue")).await;
    let run_w = start_manual(&pool, &fx_w, json!({})).await;
    let task_w = core_db::workflow_tasks::get_task_for_node(
        &mut pool.acquire().await.expect("conn"),
        fx_w.org,
        run_w,
        "task",
        0,
    )
    .await
    .expect("task");
    core_db::workflow_tasks::waive_task(
        &mut pool.acquire().await.expect("conn"),
        fx_w.org,
        task_w.id,
        fx_w.author,
        "not needed",
        chrono::Utc::now(),
    )
    .await
    .expect("waive");
    resume(&pool, &fx_w, run_w).await;
    let (_, status) = latest_run_status(&pool, fx_w.org, fx_w.rule).await;
    assert_eq!(status, "succeeded");

    // Expiry path: onExpiry fail terminates the run and records the task.
    let fx_e = seed(&pool, 3, "ticket.created", human_task_doc("fail")).await;
    let run_e = start_manual(&pool, &fx_e, json!({})).await;
    let task_e = core_db::workflow_tasks::get_task_for_node(
        &mut pool.acquire().await.expect("conn"),
        fx_e.org,
        run_e,
        "task",
        0,
    )
    .await
    .expect("task");
    sqlx::query!(
        "UPDATE workflow_tasks SET expires_at = now() - interval '1 hour' WHERE id = $1",
        task_e.id
    )
    .execute(&pool)
    .await
    .expect("expire setup");
    resume(&pool, &fx_e, run_e).await;
    let (_, status) = latest_run_status(&pool, fx_e.org, fx_e.rule).await;
    assert_eq!(status, "failed");
    let expired = core_db::workflow_tasks::get_task(
        &mut pool.acquire().await.expect("conn"),
        fx_e.org,
        task_e.id,
    )
    .await
    .expect("task after expiry");
    assert_eq!(expired.status, TaskStatus::Expired);
}

#[tokio::test]
async fn human_task_iterates_inside_foreach_with_one_task_per_item() {
    let pool = test_pool().await;
    let fx = seed(
        &pool,
        4,
        "ticket.created",
        doc(
            json!([
                { "id": "items", "node_type": "value.literal", "params": { "value": ["a", "b"] } },
                {
                    "id": "f",
                    "node_type": "flow.foreach",
                    "params": {
                        "collection": { "$ref": { "from": "nodes", "node": "items", "path": "value" } },
                        "maxItems": 10
                    }
                },
                {
                    "id": "task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Item {item}",
                        "assignee": { "kind": "starter" },
                        "expiresIn": "24h"
                    }
                },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ]),
            json!([
                { "from": "items", "to": "f" },
                { "from": "f", "to": "task", "label": "body" },
                { "from": "task", "to": "stop" },
                { "from": "f", "to": "stop" }
            ]),
        ),
    )
    .await;
    let mut run_id = start_manual(&pool, &fx, json!({})).await;
    for iteration in 0..2 {
        let task = core_db::workflow_tasks::get_task_for_node(
            &mut pool.acquire().await.expect("conn"),
            fx.org,
            run_id,
            "task",
            iteration,
        )
        .await
        .unwrap_or_else(|e| panic!("task {iteration} exists: {e}"));
        assert_eq!(task.status, TaskStatus::Open);
        core_db::workflow_tasks::complete_task(
            &mut pool.acquire().await.expect("conn"),
            fx.org,
            task.id,
            fx.author,
            Some("ok"),
            &json!({}),
            &json!([]),
            chrono::Utc::now(),
        )
        .await
        .expect("complete item");
        resume(&pool, &fx, run_id).await;
        let (next_id, _) = latest_run_status(&pool, fx.org, fx.rule).await;
        run_id = next_id;
    }
    let (_, status) = latest_run_status(&pool, fx.org, fx.rule).await;
    assert_eq!(status, "succeeded");
    let count = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM workflow_tasks WHERE org_id = $1 AND node_id = 'task'",
        fx.org
    )
    .fetch_one(&pool)
    .await
    .expect("task count")
    .unwrap_or(0);
    assert_eq!(count, 2, "one task per foreach item");
}

#[tokio::test]
async fn scheduled_start_is_refused_without_a_valid_schedule() {
    let pool = test_pool().await;
    let fx = seed(
        &pool,
        5,
        "trigger.schedule",
        doc(
            json!([{ "id": "stop", "node_type": "flow.stop", "params": {} }]),
            json!([]),
        ),
    )
    .await;
    let effects = RecordingEffectApi::new(EffectOutcome::Applied);
    let orphan = job(
        fx.org,
        json!({
            "op": "start",
            "rule_id": fx.rule,
            "trigger_kind": "schedule",
            "subject_kind": "organization",
            "event": {},
            "event_type": "trigger.schedule"
        }),
    );
    enqueue(&pool, &orphan).await;
    let result = process_resume_job(&pool, &effects, &orphan).await;
    assert_eq!(result.outcome, JobOutcome::Dead);
    assert!(result.error.contains("schedule_id"), "{}", result.error);

    // A real schedule row makes the scheduled start valid.
    let schedule_id = Uuid::now_v7();
    let mut tx = pool.begin().await.expect("tx");
    core_db::workflow_schedules::insert(
        &mut tx,
        schedule_id,
        fx.org,
        fx.author,
        &core_db::workflow_schedules::ScheduleFields {
            workflow_id: fx.rule,
            name: "Daily".into(),
            cadence: "daily".into(),
            time_of_day: chrono::NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
            day_of_week: None,
            day_of_month: None,
            timezone: "UTC".into(),
            scope_kind: "organization".into(),
            scope_key: "org".into(),
            subject_kind: None,
            subject_id: None,
            enabled: true,
            next_run_at: chrono::Utc::now() + chrono::Duration::hours(1),
        },
    )
    .await
    .expect("schedule");
    tx.commit().await.expect("commit");
    let slot = chrono::Utc::now();
    let valid = job(
        fx.org,
        json!({
            "op": "start",
            "rule_id": fx.rule,
            "trigger_kind": "schedule",
            "schedule_id": schedule_id,
            "schedule_slot": slot.to_rfc3339(),
            "subject_kind": "organization",
            "event": {},
            "event_type": "trigger.schedule"
        }),
    );
    enqueue(&pool, &valid).await;
    let result = process_resume_job(&pool, &effects, &valid).await;
    assert_eq!(result.outcome, JobOutcome::Done, "{}", result.error);
    let (run_id, status) = latest_run_status(&pool, fx.org, fx.rule).await;
    assert_eq!(status, "succeeded");
    let row =
        core_db::workflow_runs::get_run(&mut pool.acquire().await.expect("conn"), fx.org, run_id)
            .await
            .expect("run");
    assert_eq!(row.schedule_id, Some(schedule_id));
    assert_eq!(row.status, RunStatus::Succeeded);
}

#[tokio::test]
async fn human_task_wake_lets_a_following_delay_park() {
    let pool = test_pool().await;
    let fx = seed(
        &pool,
        6,
        "ticket.created",
        doc(
            json!([
                {
                    "id": "task",
                    "node_type": "human.task",
                    "params": {
                        "title": "Do the work",
                        "assignee": { "kind": "starter" },
                        "expiresIn": "24h",
                        "evidence": { "requireNote": true, "minAttachments": 0 }
                    }
                },
                { "id": "delay", "node_type": "flow.delay", "params": { "duration": "1h" } },
                { "id": "stop", "node_type": "flow.stop", "params": {} }
            ]),
            json!([
                { "from": "task", "to": "delay" },
                { "from": "delay", "to": "stop" }
            ]),
        ),
    )
    .await;
    let run_id = start_manual(&pool, &fx, json!({})).await;
    let task = core_db::workflow_tasks::get_task_for_node(
        &mut pool.acquire().await.expect("conn"),
        fx.org,
        run_id,
        "task",
        0,
    )
    .await
    .expect("task");
    core_db::workflow_tasks::complete_task(
        &mut pool.acquire().await.expect("conn"),
        fx.org,
        task.id,
        fx.author,
        Some("done"),
        &json!({}),
        &json!([]),
        chrono::Utc::now(),
    )
    .await
    .expect("complete");

    resume(&pool, &fx, run_id).await;
    let (child_id, status) = latest_run_status(&pool, fx.org, fx.rule).await;
    assert_eq!(
        status, "waiting",
        "a delay after a task wake must park instead of completing immediately"
    );
    assert_ne!(child_id, run_id, "the wake created a continuation");
    let child =
        core_db::workflow_runs::get_run(&mut pool.acquire().await.expect("conn"), fx.org, child_id)
            .await
            .expect("continuation");
    assert!(child.wake_at.is_some(), "the delay recorded its wake time");
}

#[tokio::test]
async fn replayed_human_task_wake_recovers_its_running_continuation() {
    let pool = test_pool().await;
    let fx = seed(&pool, 7, "ticket.created", human_task_doc("fail")).await;
    let parent_id = start_manual(&pool, &fx, json!({})).await;
    let task = core_db::workflow_tasks::get_task_for_node(
        &mut pool.acquire().await.expect("conn"),
        fx.org,
        parent_id,
        "task",
        0,
    )
    .await
    .expect("task");
    core_db::workflow_tasks::complete_task(
        &mut pool.acquire().await.expect("conn"),
        fx.org,
        task.id,
        fx.author,
        Some("done"),
        &json!({}),
        &json!([]),
        chrono::Utc::now(),
    )
    .await
    .expect("complete");

    let wake = job(fx.org, json!({ "op": "resume", "run_id": parent_id }));
    enqueue(&pool, &wake).await;
    // Crash window: the first attempt created the continuation and stopped
    // before executing it or settling its job.
    let child = {
        let mut tx = pool.begin().await.expect("tx");
        let child =
            core_db::workflow_runs::begin_resumed(&mut tx, fx.org, parent_id, Some(wake.id))
                .await
                .expect("first continuation");
        tx.commit().await.expect("commit");
        child
    };

    let effects = RecordingEffectApi::new(EffectOutcome::Applied);
    let result = process_resume_job(&pool, &effects, &wake).await;
    assert!(
        matches!(result.outcome, JobOutcome::Done),
        "replayed wake settles: {}",
        result.error
    );
    let finished =
        core_db::workflow_runs::get_run(&mut pool.acquire().await.expect("conn"), fx.org, child.id)
            .await
            .expect("continuation");
    assert_eq!(
        finished.status,
        RunStatus::Succeeded,
        "the replayed wake finishes the existing continuation"
    );
    let children: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM workflow_runs WHERE org_id = $1 AND resumed_from = $2",
        fx.org,
        parent_id
    )
    .fetch_one(&pool)
    .await
    .expect("count")
    .unwrap_or(0);
    assert_eq!(children, 1, "a replay never mints a second continuation");
}

/// Creates the running run plus the first succeeded step a pre-0294 worker
/// left behind (recovery NULL), then replays its start job so `run_one_node`
/// recovers that step.
async fn legacy_replayed_start(
    pool: &PgPool,
    fx: &Fixture,
    definition: &Value,
    node_type: &str,
    output: Option<Value>,
) -> (Uuid, JobOutcome) {
    let start = job(
        fx.org,
        json!({
            "op": "start",
            "rule_id": fx.rule,
            "trigger_kind": "manual",
            "starter_user_id": fx.author,
            "subject_kind": "organization",
            "inputs": {},
            "event": {},
            "event_type": "workflow.manual",
            "event_entity": "organization"
        }),
    );
    enqueue(pool, &start).await;
    let run_id = {
        let mut tx = pool.begin().await.expect("tx");
        let run = core_db::workflow_runs::insert_run(
            &mut tx,
            fx.org,
            &core_db::workflow_runs::NewRun {
                rule_id: Some(fx.rule),
                rule_name: "Engine flow".into(),
                rule_version: 1,
                rule_definition: definition.clone(),
                catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
                trigger: core_domain::workflow_runs::RunTrigger::Manual,
                trigger_event_id: None,
                trigger_job_id: Some(start.id),
                trigger_user_id: Some(fx.author),
                owner_user_id: Some(fx.author),
                subject_kind: Some("organization".into()),
                subject_id: None,
                inputs: json!({}),
                schedule_id: None,
                schedule_slot: None,
                resumed_from: None,
                resume_cursor: Some(serde_json::to_value(WorkflowCursor::start()).expect("cursor")),
            },
            RunStatus::Running,
        )
        .await
        .expect("legacy run");
        let step = core_db::workflow_runs::insert_step(
            &mut tx,
            fx.org,
            run.id,
            &core_db::workflow_runs::NewStep {
                step_index: 0,
                node_id: node_type.to_string(),
                node_label: node_type.to_string(),
                attempt: 1,
                iteration: None,
                input: json!({}),
            },
        )
        .await
        .expect("legacy step");
        core_db::workflow_runs::finish_step(
            &mut tx,
            fx.org,
            step.id,
            core_domain::workflow_runs::StepStatus::Succeeded,
            output,
            None,
            None,
            None,
        )
        .await
        .expect("finish legacy step");
        tx.commit().await.expect("commit");
        run.id
    };
    let effects = RecordingEffectApi::new(EffectOutcome::Applied);
    let result = process_resume_job(pool, &effects, &start).await;
    (run_id, result.outcome)
}

#[tokio::test]
async fn legacy_succeeded_step_without_recovery_continues_the_run() {
    let pool = test_pool().await;
    let definition = doc(
        json!([
            { "id": "first", "node_type": "value.literal", "params": { "value": "legacy" } },
            { "id": "second", "node_type": "value.literal", "params": { "value": "after" } },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ]),
        json!([
            { "from": "first", "to": "second" },
            { "from": "second", "to": "stop" }
        ]),
    );
    let fx = seed(&pool, 8, "ticket.created", definition.clone()).await;
    let (run_id, outcome) = legacy_replayed_start(
        &pool,
        &fx,
        &definition,
        "value.literal",
        Some(json!({ "value": "legacy" })),
    )
    .await;
    assert!(
        matches!(outcome, JobOutcome::Done),
        "legacy replay settles instead of stopping"
    );
    let run =
        core_db::workflow_runs::get_run(&mut pool.acquire().await.expect("conn"), fx.org, run_id)
            .await
            .expect("run");
    assert_eq!(run.status, RunStatus::Succeeded);
    let steps = sqlx::query_as!(
        LegacyStepRow,
        "SELECT step_index, node_id FROM workflow_run_steps \
         WHERE org_id = $1 AND run_id = $2 ORDER BY step_index, attempt",
        fx.org,
        run_id
    )
    .fetch_all(&pool)
    .await
    .expect("steps");
    let steps: Vec<(i32, String)> = steps
        .into_iter()
        .map(|step| (step.step_index, step.node_id))
        .collect();
    assert_eq!(
        steps,
        vec![
            (0, "value.literal".to_string()),
            (1, "value.literal".to_string()),
            (2, "flow.stop".to_string()),
        ],
        "the legacy step is recovered once and the remaining graph runs"
    );
}

#[tokio::test]
async fn succeeded_nonterminal_step_without_recovery_or_output_fails_clearly() {
    let pool = test_pool().await;
    let definition = doc(
        json!([
            { "id": "first", "node_type": "value.literal", "params": { "value": "legacy" } },
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ]),
        json!([{ "from": "first", "to": "stop" }]),
    );
    let fx = seed(&pool, 9, "ticket.created", definition.clone()).await;
    let (run_id, outcome) =
        legacy_replayed_start(&pool, &fx, &definition, "value.literal", None).await;
    assert!(
        matches!(outcome, JobOutcome::Done),
        "the failed run settles"
    );
    let run =
        core_db::workflow_runs::get_run(&mut pool.acquire().await.expect("conn"), fx.org, run_id)
            .await
            .expect("run");
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.error_code.as_deref(), Some("step_recovery_missing"));
    let count: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM workflow_run_steps WHERE org_id = $1 AND run_id = $2",
        fx.org,
        run_id
    )
    .fetch_one(&pool)
    .await
    .expect("step count")
    .unwrap_or(0);
    assert_eq!(count, 1, "no later step runs after a missing continuation");
}
