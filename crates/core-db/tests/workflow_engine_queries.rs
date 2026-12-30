//! Workflow engine expansion persistence tests (issue #525): schedule slot
//! claiming, ledger idempotency, missed-slot skipping, human-task inbox and
//! atomic completion, and RLS scope.
//!
//! Slot discipline: this suite owns fixed-UUID slots 91450–91479 only.

mod common;

use chrono::{NaiveTime, TimeZone, Utc};
use common::{fixed_uuid, org_tx, test_db, TestDb};
use core_db::workflow_tasks::{TaskInboxFilter, TaskInboxViewer};
use core_domain::automations::AutomationSubjectKind;
use core_domain::workflow_document::DOCUMENT_VERSION;
use core_domain::workflow_runs::{RunStatus, RunTrigger};
use core_domain::workflow_tasks::TaskStatus;
use serde_json::{json, Value};
use uuid::Uuid;

async fn seed_org(db: &TestDb, n: u64, slug: &str) -> Uuid {
    let org = fixed_uuid(n);
    let mut tx = org_tx(&db.app, org).await;
    core_db::orgs::insert_org(&mut *tx, org, "Engine Co", slug, "ENG")
        .await
        .expect("org");
    core_db::orgs::seed_default_roles(&mut tx, org)
        .await
        .expect("roles");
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
        &format!("{label}-{n}@engine.test"),
        label,
        "argon2hash",
        "UTC",
    )
    .await
    .expect("user");
    tx.commit().await.expect("commit user");
    user
}

fn scheduled_document() -> Value {
    json!({
        "version": DOCUMENT_VERSION,
        "nodes": [{ "id": "stop", "node_type": "flow.stop", "params": {} }]
    })
}

async fn seed_scheduled_workflow(db: &TestDb, org: Uuid, author: Uuid, rule: Uuid) -> Uuid {
    let mut tx = org_tx(&db.app, org).await;
    core_db::automations::insert_workflow_with_filter(
        &mut *tx,
        rule,
        org,
        Some(author),
        "Scheduled close",
        "trigger.schedule",
        AutomationSubjectKind::Organization,
        json!({}),
        scheduled_document(),
    )
    .await
    .expect("workflow");
    tx.commit().await.expect("commit workflow");
    rule
}

fn naive(h: u32) -> NaiveTime {
    NaiveTime::from_hms_opt(h, 0, 0).expect("time")
}

#[tokio::test]
async fn schedule_claims_fire_once_skip_missed_and_preserve_ledger() {
    let db = test_db().await;
    let org = seed_org(&db, 91450, "engine-sched-a").await;
    let org2 = seed_org(&db, 91451, "engine-sched-b").await;
    let author = seed_user(&db, org, 91452, "author").await;
    let author2 = seed_user(&db, org2, 91453, "author").await;
    let rule = seed_scheduled_workflow(&db, org, author, fixed_uuid(91454)).await;
    let rule2 = seed_scheduled_workflow(&db, org2, author2, fixed_uuid(91455)).await;

    let current_slot = Utc.with_ymd_and_hms(2026, 1, 15, 8, 0, 0).unwrap();
    let now = Utc.with_ymd_and_hms(2026, 1, 15, 9, 0, 0).unwrap();
    let missed_slot = Utc.with_ymd_and_hms(2026, 1, 13, 8, 0, 0).unwrap();
    let sched_a = fixed_uuid(91456);
    let sched_b = fixed_uuid(91457);

    {
        let mut tx = org_tx(&db.app, org).await;
        core_db::workflow_schedules::insert(
            &mut tx,
            sched_a,
            org,
            author,
            &core_db::workflow_schedules::ScheduleFields {
                workflow_id: rule,
                name: "Daily close".into(),
                cadence: "daily".into(),
                time_of_day: naive(8),
                day_of_week: None,
                day_of_month: None,
                timezone: "UTC".into(),
                scope_kind: "organization".into(),
                scope_key: "org".into(),
                subject_kind: None,
                subject_id: None,
                enabled: true,
                next_run_at: current_slot,
            },
        )
        .await
        .expect("schedule a");
        tx.commit().await.expect("commit");
    }
    {
        let mut tx = org_tx(&db.app, org2).await;
        core_db::workflow_schedules::insert(
            &mut tx,
            sched_b,
            org2,
            author2,
            &core_db::workflow_schedules::ScheduleFields {
                workflow_id: rule2,
                name: "Missed close".into(),
                cadence: "daily".into(),
                time_of_day: naive(8),
                day_of_week: None,
                day_of_month: None,
                timezone: "UTC".into(),
                scope_kind: "organization".into(),
                scope_key: "org".into(),
                subject_kind: None,
                subject_id: None,
                enabled: true,
                next_run_at: missed_slot,
            },
        )
        .await
        .expect("schedule b");
        tx.commit().await.expect("commit");
    }

    // Claim on the admin pool (the worker sweep's cross-org pool).
    let mut tx = db.admin.begin().await.expect("tx");
    let claimed = core_db::workflow_schedules::claim_due(&mut tx, now, 100)
        .await
        .expect("claim");
    tx.commit().await.expect("commit claim");
    let a = claimed
        .iter()
        .find(|slot| slot.schedule.id == sched_a)
        .expect("current slot claimed");
    assert!(a.fires, "a slot late but before the next occurrence fires");
    assert!(a.job_id.is_some(), "a fired slot enqueues one resume job");
    assert_eq!(
        a.next_run_at,
        Utc.with_ymd_and_hms(2026, 1, 16, 8, 0, 0).unwrap()
    );
    let b = claimed
        .iter()
        .find(|slot| slot.schedule.id == sched_b)
        .expect("missed slot claimed");
    assert!(
        !b.fires,
        "a slot behind a later occurrence is missed, not replayed"
    );
    assert!(b.job_id.is_none(), "a missed slot enqueues no job");
    assert_eq!(
        b.next_run_at,
        Utc.with_ymd_and_hms(2026, 1, 16, 8, 0, 0).unwrap()
    );

    // A second sweep at the same instant claims nothing and writes no
    // second ledger row.
    let mut tx = db.admin.begin().await.expect("tx");
    let again = core_db::workflow_schedules::claim_due(&mut tx, now, 100)
        .await
        .expect("claim again");
    tx.commit().await.expect("commit again");
    assert!(again.is_empty(), "the advanced next_run_at is not due");

    let mut tx = org_tx(&db.app, org).await;
    let ledger = core_db::workflow_schedules::list_slot_runs(&mut tx, org, sched_a, 10)
        .await
        .expect("ledger");
    assert_eq!(ledger.len(), 1, "one ledger row per slot");
    assert_eq!(ledger[0]["status"], json!("started"));
    assert!(ledger[0]["job_id"].as_str().is_some());
    // The queue row is the existing resume job kind.
    let job_id = a.job_id.expect("job id");
    let (kind, subject_kind): (String, Option<String>) =
        sqlx::query_as("SELECT kind, payload->>'subject_kind' FROM jobs WHERE id = $1")
            .bind(job_id)
            .fetch_one(&mut *tx)
            .await
            .expect("job");
    assert_eq!(kind, core_domain::workflow_runs::WORKFLOW_RESUME_JOB);
    assert_eq!(subject_kind.as_deref(), Some("organization"));
    // RLS: another org cannot read the schedule.
    let mut tx2 = org_tx(&db.app, org2).await;
    assert!(
        core_db::workflow_schedules::get(&mut tx2, org2, sched_a)
            .await
            .is_err(),
        "schedule is org-scoped under RLS"
    );
}

async fn seed_run(db: &TestDb, org: Uuid, author: Uuid, rule: Uuid) -> Uuid {
    let mut tx = org_tx(&db.app, org).await;
    let run = core_db::workflow_runs::insert_run(
        &mut tx,
        org,
        &core_db::workflow_runs::NewRun {
            rule_id: Some(rule),
            rule_name: "Tasks".into(),
            rule_version: 1,
            rule_definition: scheduled_document(),
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: RunTrigger::Manual,
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(author),
            owner_user_id: Some(author),
            subject_kind: Some("organization".into()),
            subject_id: None,
            inputs: json!({}),
            schedule_id: None,
            schedule_slot: None,
            resumed_from: None,
            resume_cursor: None,
        },
        RunStatus::Running,
    )
    .await
    .expect("run");
    tx.commit().await.expect("commit run");
    run.id
}

#[allow(clippy::too_many_arguments)]
async fn seed_task(
    db: &TestDb,
    org: Uuid,
    run: Uuid,
    rule: Uuid,
    id: Uuid,
    node: &str,
    assignee: Option<Uuid>,
    due_at: Option<chrono::DateTime<Utc>>,
) {
    let mut tx = org_tx(&db.app, org).await;
    core_db::workflow_tasks::insert_task(
        &mut tx,
        id,
        &core_db::workflow_tasks::NewTask {
            org_id: org,
            run_id: run,
            rule_id: Some(rule),
            node_id: node.into(),
            iteration: 0,
            title: format!("Task {node}"),
            instructions: Some("Do the thing".into()),
            assignee_kind: if assignee.is_some() { "user" } else { "any" }.into(),
            assignee_user_id: assignee,
            assignee_role: None,
            subject_kind: Some("organization".into()),
            subject_id: None,
            client_id: None,
            due_at,
            expires_at: Utc::now() + chrono::Duration::hours(24),
            form: json!([]),
            checklist: json!([]),
            evidence: json!({}),
        },
    )
    .await
    .expect("task");
    tx.commit().await.expect("commit task");
}

#[tokio::test]
async fn human_tasks_are_assignment_scoped_and_completion_is_atomic() {
    let db = test_db().await;
    let org = seed_org(&db, 91460, "engine-task-a").await;
    let org2 = seed_org(&db, 91461, "engine-task-b").await;
    let author = seed_user(&db, org, 91462, "author").await;
    let other = seed_user(&db, org, 91463, "other").await;
    let rule = seed_scheduled_workflow(&db, org, author, fixed_uuid(91464)).await;
    let run = seed_run(&db, org, author, rule).await;
    let now = Utc::now();

    let mine = fixed_uuid(91465);
    let someone_else = fixed_uuid(91466);
    let overdue = fixed_uuid(91467);
    seed_task(
        &db,
        org,
        run,
        rule,
        mine,
        "mine",
        Some(author),
        Some(now + chrono::Duration::hours(2)),
    )
    .await;
    seed_task(
        &db,
        org,
        run,
        rule,
        overdue,
        "overdue",
        Some(author),
        Some(now - chrono::Duration::hours(2)),
    )
    .await;
    seed_task(
        &db,
        org,
        run,
        rule,
        someone_else,
        "other",
        Some(other),
        None,
    )
    .await;

    let viewer = TaskInboxViewer {
        user_id: author,
        role_names: vec![],
        sees_all_clients: true,
    };
    let filter = TaskInboxFilter {
        limit: 50,
        ..Default::default()
    };
    let mut tx = org_tx(&db.app, org).await;
    let inbox = core_db::workflow_tasks::list_inbox(&mut tx, org, &viewer, &filter)
        .await
        .expect("inbox");
    assert_eq!(inbox.len(), 2, "only the caller's assigned tasks");
    assert!(inbox.iter().all(|t| t.id != someone_else));
    let overdue_count = core_db::workflow_tasks::overdue_count(&mut tx, org, &viewer)
        .await
        .expect("overdue count");
    assert_eq!(overdue_count, 1);

    // Complete once; the second racing/completed attempt moves nothing.
    let first = core_db::workflow_tasks::complete_task(
        &mut tx,
        org,
        mine,
        author,
        Some("done"),
        &json!({}),
        &json!([]),
        now,
    )
    .await
    .expect("first complete");
    assert_eq!(first.status, TaskStatus::Completed);
    let second = core_db::workflow_tasks::complete_task(
        &mut tx,
        org,
        mine,
        author,
        Some("again"),
        &json!({}),
        &json!([]),
        now,
    )
    .await;
    assert!(
        second.is_err(),
        "a completed task cannot be double-completed"
    );

    // Waiver records the reason and also only moves an open task.
    let waived = core_db::workflow_tasks::waive_task(
        &mut tx,
        org,
        overdue,
        author,
        "client confirmed offline",
        now,
    )
    .await
    .expect("waive");
    assert_eq!(waived.status, TaskStatus::Waived);
    assert_eq!(
        waived.waiver_reason.as_deref(),
        Some("client confirmed offline")
    );
    tx.commit().await.expect("commit");

    // RLS: the other org sees none of these tasks.
    let mut tx2 = org_tx(&db.app, org2).await;
    let other_viewer = TaskInboxViewer {
        user_id: author,
        role_names: vec![],
        sees_all_clients: true,
    };
    let none = core_db::workflow_tasks::list_inbox(&mut tx2, org2, &other_viewer, &filter)
        .await
        .expect("other org inbox");
    assert!(none.is_empty());
    assert!(core_db::workflow_tasks::get_task(&mut tx2, org2, mine)
        .await
        .is_err());
}

#[tokio::test]
async fn run_list_hides_restricted_client_subjects_before_paging() {
    // Slots 91470-91479.
    let db = test_db().await;
    let org = seed_org(&db, 91470, "engine-scope").await;
    let viewer = seed_user(&db, org, 91471, "viewer").await;
    let other = seed_user(&db, org, 91472, "other").await;
    let open_client = fixed_uuid(91473);
    let viewer_client = fixed_uuid(91474);
    let hidden_client = fixed_uuid(91475);
    {
        let mut tx = org_tx(&db.app, org).await;
        for (id, name) in [
            (open_client, "Open Client"),
            (viewer_client, "Viewer Client"),
            (hidden_client, "Hidden Client"),
        ] {
            core_db::clients::create_client(&mut *tx, org, id, name, None)
                .await
                .expect("client");
        }
        sqlx::query("UPDATE clients SET restricted_to = $1::jsonb WHERE id = $2")
            .bind(json!([viewer]))
            .bind(viewer_client)
            .execute(&mut *tx)
            .await
            .expect("restrict viewer client");
        sqlx::query("UPDATE clients SET restricted_to = $1::jsonb WHERE id = $2")
            .bind(json!([other]))
            .bind(hidden_client)
            .execute(&mut *tx)
            .await
            .expect("restrict hidden client");
        tx.commit().await.expect("commit clients");
    }

    for (client, n) in [
        (open_client, 91476),
        (viewer_client, 91477),
        (hidden_client, 91478),
    ] {
        let mut tx = org_tx(&db.app, org).await;
        let run = core_db::workflow_runs::NewRun {
            rule_id: None,
            rule_name: "Client workflow".into(),
            rule_version: 1,
            rule_definition: scheduled_document(),
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: RunTrigger::Manual,
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(viewer),
            owner_user_id: Some(viewer),
            subject_kind: Some("client".into()),
            subject_id: Some(client),
            inputs: json!({ "client": fixed_uuid(n) }),
            schedule_id: None,
            schedule_slot: None,
            resumed_from: None,
            resume_cursor: None,
        };
        core_db::workflow_runs::insert_run(&mut tx, org, &run, RunStatus::Running)
            .await
            .expect("run");
        tx.commit().await.expect("commit run");
    }

    let mut tx = org_tx(&db.app, org).await;
    let viewer_scope = core_db::workflow_runs::RunVisibility {
        viewer_id: viewer,
        sees_every_client: false,
    };
    let visible = core_db::workflow_runs::list_runs(
        &mut tx,
        org,
        &core_db::workflow_runs::RunFilter {
            visibility: Some(viewer_scope.clone()),
            ..Default::default()
        },
        100,
    )
    .await
    .expect("visible runs");
    assert_eq!(visible.len(), 2, "restricted client run is excluded");
    assert!(
        visible
            .iter()
            .all(|r| r.run.subject_id != Some(hidden_client)),
        "hidden client run never reaches the page"
    );

    // The subject_id filter honors the same visibility rule.
    let filtered = core_db::workflow_runs::list_runs(
        &mut tx,
        org,
        &core_db::workflow_runs::RunFilter {
            subject_id: Some(hidden_client),
            visibility: Some(viewer_scope),
            ..Default::default()
        },
        100,
    )
    .await
    .expect("filtered runs");
    assert!(filtered.is_empty(), "filter cannot bypass client scope");

    // Owner/Admin sees every client's runs.
    let all = core_db::workflow_runs::list_runs(
        &mut tx,
        org,
        &core_db::workflow_runs::RunFilter {
            visibility: Some(core_db::workflow_runs::RunVisibility {
                viewer_id: viewer,
                sees_every_client: true,
            }),
            ..Default::default()
        },
        100,
    )
    .await
    .expect("all runs");
    assert_eq!(all.len(), 3);
}
