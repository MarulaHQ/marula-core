//! Patch-window persistence tests (issue #416): idempotent window opening,
//! conflict/risk snapshots, notification recipient rows with unique replay
//! keys, work and outcome recording, prep-state counts, and org RLS
//! isolation for both tables.

mod common;

use chrono::{Duration, TimeZone, Utc};
use common::{fixed_uuid, org_tx, test_db, TestDb};
use core_domain::automations::AutomationSubjectKind;
use core_domain::workflow_templates;
use serde_json::json;
use uuid::Uuid;

async fn seed_org(db: &TestDb, n: u64, slug: &str) -> Uuid {
    let org = fixed_uuid(n);
    let mut tx = org_tx(&db.app, org).await;
    core_db::orgs::insert_org(&mut *tx, org, "Patch Co", slug, "PWP")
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
        &format!("{label}-{n}@patch.test"),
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
    let document = workflow_templates::get("patch-window-prep")
        .expect("patch-window-prep template ships")
        .document;
    let mut tx = org_tx(&db.app, org).await;
    core_db::automations::insert_workflow_with_filter(
        &mut *tx,
        rule,
        org,
        Some(author),
        "Patch-window prep",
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

fn new_window(
    org: Uuid,
    workflow: Uuid,
    client: Uuid,
    actor: Uuid,
    key: &str,
    start: chrono::DateTime<Utc>,
) -> core_db::patch_window::NewPatchWindow {
    core_db::patch_window::NewPatchWindow {
        id: Uuid::now_v7(),
        org_id: org,
        workflow_id: Some(workflow),
        run_id: None,
        client_id: client,
        window_key: key.into(),
        slot: None,
        window_start: start,
        window_end: start + Duration::hours(2),
        timezone: "America/New_York".into(),
        lead_time_hours: 48,
        scope: Some("Acme HQ workstations".into()),
        site_ids: json!([]),
        responsible_user_id: Some(actor),
        responsible_team: Some("Network operations".into()),
        maintenance_note: Some("Change freeze ends Friday".into()),
        conflicts: json!([{ "kind": "appointment", "id": Uuid::now_v7(), "title": "Site visit" }]),
        risks: json!([]),
        has_conflicts: true,
        created_by: Some(actor),
    }
}

#[tokio::test]
async fn windows_notifications_outcome_and_rls() {
    let db = test_db().await;
    let org = seed_org(&db, 96300, "patch-queries-a").await;
    let org2 = seed_org(&db, 96301, "patch-queries-b").await;
    let author = seed_user(&db, org, 96302, "author").await;
    let actor = seed_user(&db, org, 96303, "tech").await;
    let workflow = seed_workflow(&db, org, author, 96304).await;
    let client = seed_client(&db, org, 96305, "Acme Patch").await;
    let start = Utc.with_ymd_and_hms(2099, 1, 10, 10, 0, 0).unwrap();

    // Opening is idempotent by workflow + client + window key.
    let first = new_window(org, workflow, client, actor, "2099-01-10T10:00", start);
    let (window, created) = {
        let mut tx = org_tx(&db.app, org).await;
        let result = core_db::patch_window::open_window(&mut tx, &first)
            .await
            .expect("open window");
        tx.commit().await.expect("commit open");
        result
    };
    assert!(created);
    assert_eq!(window.window_key, "2099-01-10T10:00");
    assert!(window.has_conflicts);
    let replay = {
        let mut tx = org_tx(&db.app, org).await;
        let result = core_db::patch_window::open_window(
            &mut tx,
            &new_window(org, workflow, client, actor, "2099-01-10T10:00", start),
        )
        .await
        .expect("replay open");
        tx.commit().await.expect("commit replay");
        result
    };
    assert!(!replay.1, "replay returns the existing window");
    assert_eq!(replay.0.id, window.id);

    // Notification rows are unique per window + email and keep the real state.
    let email_message_id = fixed_uuid(96350);
    {
        let mut tx = org_tx(&db.app, org).await;
        sqlx::query(
            "INSERT INTO email_messages (id, org_id, direction, rfc_message_id, from_address,
                                         scan_status, transport)
             VALUES ($1, $2, 'outbound', '<patch-window-96350@test>', 'noreply@patch.test',
                     'clean', 'smtp/test')",
        )
        .bind(email_message_id)
        .bind(org)
        .execute(&mut *tx)
        .await
        .expect("email message for queued notification");
        let row = core_db::patch_window::upsert_notification(
            &mut tx,
            Uuid::now_v7(),
            org,
            window.id,
            None,
            "it@patch.example",
            "held",
            None,
            Some("email_transport_not_configured"),
        )
        .await
        .expect("held notification");
        assert_eq!(row.status, "held");
        let queued = core_db::patch_window::upsert_notification(
            &mut tx,
            Uuid::now_v7(),
            org,
            window.id,
            None,
            "it@patch.example",
            "queued",
            Some(email_message_id),
            None,
        )
        .await
        .expect("queued notification");
        assert_eq!(
            queued.id, row.id,
            "same recipient row is updated, not duplicated"
        );
        let rows = core_db::patch_window::list_window_notifications(&mut tx, org, window.id)
            .await
            .expect("list notifications");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "queued");
        tx.commit().await.expect("commit notifications");
    }

    // Outcome recording stores notes, evidence, actor and time.
    let recorded_at = Utc.with_ymd_and_hms(2099, 1, 10, 12, 0, 0).unwrap();
    let done = {
        let mut tx = org_tx(&db.app, org).await;
        let row = core_db::patch_window::record_outcome(
            &mut tx,
            org,
            window.id,
            "blocked",
            "Remote access was unavailable",
            Some("change CHG-44"),
            true,
            None,
            actor,
            recorded_at,
        )
        .await
        .expect("record outcome");
        tx.commit().await.expect("commit outcome");
        row
    };
    assert_eq!(done.outcome.as_deref(), Some("blocked"));
    assert_eq!(done.outcome_evidence.as_deref(), Some("change CHG-44"));
    assert_eq!(done.outcome_recorded_by, Some(actor));
    assert_eq!(done.outcome_recorded_at, Some(recorded_at));
    assert_eq!(done.status, "completed");

    // Prep state counts the run's workflow tasks.
    {
        let mut tx = org_tx(&db.app, org).await;
        let client_run = core_db::workflow_runs::insert_run(
            &mut tx,
            org,
            &core_db::workflow_runs::NewRun {
                rule_id: Some(workflow),
                rule_name: "Patch-window prep".into(),
                rule_version: 1,
                rule_definition: json!({}),
                catalogue_version: "1.1.0".into(),
                trigger: core_domain::workflow_runs::RunTrigger::Manual,
                trigger_event_id: None,
                trigger_job_id: None,
                trigger_user_id: Some(actor),
                owner_user_id: Some(author),
                subject_kind: Some("client".into()),
                subject_id: Some(client),
                inputs: json!({}),
                schedule_id: None,
                schedule_slot: None,
                resumed_from: None,
                resume_cursor: None,
            },
            core_domain::workflow_runs::RunStatus::Running,
        )
        .await
        .expect("run");
        assert_eq!(client_run.id, client_run.id);
        for (node, status_done) in [("confirm_window", true), ("review_task", false)] {
            let task = core_db::workflow_tasks::insert_task(
                &mut tx,
                Uuid::now_v7(),
                &core_db::workflow_tasks::NewTask {
                    org_id: org,
                    run_id: client_run.id,
                    rule_id: Some(workflow),
                    node_id: node.into(),
                    iteration: 0,
                    title: node.into(),
                    instructions: None,
                    assignee_kind: "starter".into(),
                    assignee_user_id: Some(actor),
                    assignee_role: None,
                    subject_kind: Some("client".into()),
                    subject_id: Some(client),
                    client_id: Some(client),
                    due_at: None,
                    expires_at: recorded_at + Duration::days(7),
                    form: json!([]),
                    checklist: json!([]),
                    evidence: json!({}),
                },
            )
            .await
            .expect("task");
            if status_done {
                core_db::workflow_tasks::complete_task(
                    &mut tx,
                    org,
                    task.id,
                    actor,
                    Some("Confirmed"),
                    &json!({}),
                    &json!([]),
                    Utc::now(),
                )
                .await
                .expect("complete task");
            }
        }
        let prep = core_db::patch_window::prep_state(&mut tx, org, client_run.id)
            .await
            .expect("prep state");
        assert_eq!(prep["total"], json!(2));
        assert_eq!(prep["open"], json!(1));
        assert_eq!(prep["completed"], json!(1));
        assert_eq!(prep["ready"], json!(false));
        tx.commit().await.expect("commit prep");
    }

    // Org RLS: the other org cannot see the window or its notifications.
    {
        let mut tx = org_tx(&db.app, org2).await;
        assert!(
            core_db::patch_window::get_window(&mut tx, org2, window.id)
                .await
                .is_err(),
            "window is hidden from another org"
        );
        let rows = core_db::patch_window::list_window_notifications(&mut tx, org2, window.id)
            .await
            .expect("list notifications");
        assert!(
            rows.is_empty(),
            "notification rows are hidden from another org"
        );
        let client_windows = core_db::patch_window::list_client_windows(&mut tx, org2, client, 10)
            .await
            .expect("list client windows");
        assert!(client_windows.is_empty());
        tx.commit().await.expect("commit rls");
        let _ = Utc.with_ymd_and_hms(2020, 1, 1, 0, 0, 0).unwrap();
    }
}
