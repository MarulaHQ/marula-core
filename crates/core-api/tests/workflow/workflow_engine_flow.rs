//! HTTP flows for the workflow engine expansion (issue #525): manual runs
//! with typed inputs, side-effect-free simulation, schedule CRUD, and the
//! human-task inbox/complete/waive surface with permissions and RLS.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use serde_json::{json, Value};
use uuid::Uuid;

async fn boot() -> (AppState, axum::Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([52; 32]);
    })
    .await;
    let app = core_api::routes::build_router(state.clone());
    (state, app)
}

async fn me(app: &axum::Router, token: &str) -> (Uuid, Uuid) {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    (
        body["org_id"].as_str().unwrap().parse().unwrap(),
        body["user_id"].as_str().unwrap().parse().unwrap(),
    )
}

fn scheduled_doc() -> Value {
    json!({
        "version": core_domain::workflow_document::DOCUMENT_VERSION,
        "inputs": [
            { "key": "period", "type": "text", "required": true },
            { "key": "notify", "type": "boolean", "default": false }
        ],
        "nodes": [
            { "id": "stop", "node_type": "flow.stop", "params": {} }
        ]
    })
}

#[tokio::test]
async fn scheduled_workflow_authoring_manual_run_simulation_and_schedules() {
    let (state, app) = boot().await;
    let slug = format!("engine-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Engine Co", &slug).await;
    let (org_id, _) = me(&app, &token).await;

    // Create a scheduled org-wide workflow with typed inputs.
    let response = send(
        &app,
        Method::POST,
        "/api/v1/workflows/documents",
        Some(&token),
        Some(json!({
            "name": "Month close",
            "trigger_event": "trigger.schedule",
            "subject_kind": "organization",
            "definition": scheduled_doc()
        })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let created = body_json(response).await;
    let workflow_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(created["execution_mode"], json!("deterministic"));
    assert_eq!(created["uses_ai"], json!(false));

    // Simulation validates inputs and records no workflow run.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/simulate"),
        Some(&token),
        Some(json!({ "inputs": { "period": "2026-01" } })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let sim = body_json(response).await;
    assert_eq!(sim["mode"], json!("deterministic"));
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let run_count = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM workflow_runs WHERE org_id = $1 AND rule_id = $2",
        org_id,
        workflow_id
    )
    .fetch_one(&mut *tx)
    .await
    .expect("count runs")
    .unwrap_or(0);
    tx.commit().await.expect("commit");
    assert_eq!(run_count, 0, "simulation has no run side effects");

    // Manual run rejects a missing required input before queueing.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&token),
        Some(json!({ "inputs": {} })),
    )
    .await;
    assert_eq!(response.status(), 422, "missing required input is refused");

    // Manual run with valid inputs queues one workflow.resume start job.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&token),
        Some(json!({ "inputs": { "period": "2026-01" } })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let run = body_json(response).await;
    let job_id: Uuid = run["job_id"].as_str().expect("job id").parse().unwrap();
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let row = sqlx::query!("SELECT kind, payload FROM jobs WHERE id = $1", job_id)
        .fetch_one(&mut *tx)
        .await
        .expect("job");
    let (kind, payload) = (row.kind, row.payload);
    tx.commit().await.expect("commit");
    assert_eq!(kind, core_domain::workflow_runs::WORKFLOW_RESUME_JOB);
    assert_eq!(payload["op"], json!("start"));
    assert_eq!(payload["trigger_kind"], json!("manual"));
    assert_eq!(payload["inputs"]["period"], json!("2026-01"));

    // A scheduled run has no operator to fill required inputs, so schedule
    // creation refuses a document whose required input has no default. Give
    // this workflow's period input a default before attaching the schedule.
    let mut schedule_doc = scheduled_doc();
    schedule_doc["inputs"][0]["default"] = json!("2026-01");
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{workflow_id}"),
        Some(&token),
        Some(json!({ "definition": schedule_doc })),
    )
    .await;
    assert_eq!(response.status(), 200, "adding a default validates");

    // Schedule create: one per workflow+scope, validated shape.
    let schedule_body = json!({
        "workflow_id": workflow_id,
        "name": "Daily close",
        "cadence": "daily",
        "time_of_day": "08:00",
        "timezone": "UTC"
    });
    let response = send(
        &app,
        Method::POST,
        "/api/v1/workflows/schedules",
        Some(&token),
        Some(schedule_body.clone()),
    )
    .await;
    assert_eq!(response.status(), 200);
    let schedule = body_json(response).await;
    let schedule_id: Uuid = schedule["schedule"]["id"]
        .as_str()
        .expect("schedule id")
        .parse()
        .unwrap();
    assert_eq!(schedule["schedule"]["scope_kind"], json!("organization"));
    let next_run = schedule["schedule"]["next_run_at"].as_str().unwrap();
    assert!(chrono::DateTime::parse_from_rfc3339(next_run).is_ok());

    // Duplicate scope is a typed 409, not a second schedule.
    let response = send(
        &app,
        Method::POST,
        "/api/v1/workflows/schedules",
        Some(&token),
        Some(schedule_body),
    )
    .await;
    assert_eq!(response.status(), 409);

    // Replacing the document cannot drop a default an enabled schedule needs.
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{workflow_id}"),
        Some(&token),
        Some(json!({ "definition": scheduled_doc() })),
    )
    .await;
    assert_eq!(
        response.status(),
        422,
        "an enabled schedule refuses a replacement with an unsatisfied required input"
    );

    // Disable + rename is audited and moves next_run_at only when needed.
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/schedules/{schedule_id}"),
        Some(&token),
        Some(json!({ "name": "Paused close", "enabled": false })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let updated = body_json(response).await;
    assert_eq!(updated["schedule"]["enabled"], json!(false));
    assert_eq!(updated["schedule"]["name"], json!("Paused close"));

    // Ledger read is empty before the sweep runs.
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/schedules/{schedule_id}/runs"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["runs"], json!([]));

    // Another org cannot see the schedule (RLS → 404).
    let other_slug = format!("engine-other-{}", Uuid::now_v7().simple());
    let other = register_org_token(&app, "Other Co", &other_slug).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/schedules/{schedule_id}"),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
}

#[tokio::test]
async fn human_task_inbox_complete_waive_and_scope() {
    let (state, app) = boot().await;
    let slug = format!("tasks-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Tasks Co", &slug).await;
    let (org_id, user_id) = me(&app, &token).await;

    // Seed one run and two open tasks assigned to the caller, one overdue.
    let now = Utc::now();
    let run_id = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let run = core_db::workflow_runs::insert_run(
            &mut tx,
            org_id,
            &core_db::workflow_runs::NewRun {
                rule_id: None,
                rule_name: "Tasks flow".into(),
                rule_version: 1,
                rule_definition: scheduled_doc(),
                catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
                trigger: core_domain::workflow_runs::RunTrigger::Manual,
                trigger_event_id: None,
                trigger_job_id: None,
                trigger_user_id: Some(user_id),
                owner_user_id: Some(user_id),
                subject_kind: Some("organization".into()),
                subject_id: None,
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
        tx.commit().await.expect("commit run");
        run.id
    };
    let task_ids = [Uuid::now_v7(), Uuid::now_v7()];
    for (index, task_id) in task_ids.iter().enumerate() {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        core_db::workflow_tasks::insert_task(
            &mut tx,
            *task_id,
            &core_db::workflow_tasks::NewTask {
                org_id,
                run_id,
                rule_id: None,
                node_id: format!("task-{index}"),
                iteration: 0,
                title: format!("Task {index}"),
                instructions: Some("Finish the work".into()),
                assignee_kind: "user".into(),
                assignee_user_id: Some(user_id),
                assignee_role: None,
                subject_kind: Some("organization".into()),
                subject_id: None,
                client_id: None,
                due_at: if index == 0 {
                    Some(now - Duration::hours(1))
                } else {
                    Some(now + Duration::hours(2))
                },
                expires_at: now + Duration::days(1),
                form: json!([]),
                checklist: json!([]),
                evidence: json!({ "requireNote": true, "minAttachments": 0 }),
            },
        )
        .await
        .expect("task");
        tx.commit().await.expect("commit task");
    }

    let response = send(
        &app,
        Method::GET,
        "/api/v1/workflow-tasks?status=open",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let inbox = body_json(response).await;
    assert_eq!(inbox["tasks"].as_array().map(Vec::len), Some(2));
    assert_eq!(inbox["overdue_count"], json!(1));

    // Completing requires the evidence note.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&token),
        Some(json!({ "files": [] })),
    )
    .await;
    assert_eq!(response.status(), 422, "evidence note is required");

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&token),
        Some(json!({ "note": "Done", "fields": {}, "files": [] })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let completed = body_json(response).await;
    assert_eq!(completed["task"]["status"], json!("completed"));
    assert_eq!(
        completed["task"]["completed_by"],
        json!(user_id.to_string())
    );

    // A second completion is a typed conflict; the resume job was queued once.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&token),
        Some(json!({ "note": "Again", "fields": {}, "files": [] })),
    )
    .await;
    assert_eq!(response.status(), 409);

    // Waive requires a reason.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/waive", task_ids[1]),
        Some(&token),
        Some(json!({ "reason": "   " })),
    )
    .await;
    assert_eq!(response.status(), 422);
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/waive", task_ids[1]),
        Some(&token),
        Some(json!({ "reason": "client cancelled" })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let waived = body_json(response).await;
    assert_eq!(waived["task"]["status"], json!("waived"));
    assert_eq!(waived["task"]["waiver_reason"], json!("client cancelled"));

    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let jobs = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND kind = $2",
        org_id,
        core_domain::workflow_runs::WORKFLOW_RESUME_JOB
    )
    .fetch_one(&mut *tx)
    .await
    .expect("jobs count")
    .unwrap_or(0);
    tx.commit().await.expect("commit");
    assert_eq!(jobs, 2, "one resume job per completed/waived task");

    // Another org cannot read or complete the task.
    let other_slug = format!("tasks-other-{}", Uuid::now_v7().simple());
    let other = register_org_token(&app, "Other Tasks", &other_slug).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{}", task_ids[1]),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
}
