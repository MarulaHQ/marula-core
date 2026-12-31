//! HTTP + DB flows for the new-client onboarding default workflow (#409).
//!
//! Purpose: starting the `new-client-onboarding` template for an existing
//! client and for a brand-new client (created through the normal client path
//! with idempotent replay), refusing a second active run, gating human task
//! completion and waivers on evidence/reason, and permission/RLS refusals.
//!
//! Non-purpose: the worker's execution of every node (covered by the template
//! unit tests, simulation and the Playwright flow), and the template gallery.
//!
//! Test-only SQL uses runtime `sqlx::query` / `query_scalar` on purpose: these
//! assertions are local to the flow and must not add `.sqlx` offline-cache
//! entries (which would require `cargo sqlx prepare`).

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use core_domain::workflow_runs::WORKFLOW_RESUME_JOB;
use serde_json::{json, Value};
use uuid::Uuid;

async fn boot() -> (AppState, axum::Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([74; 32]);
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

async fn fresh_org(app: &axum::Router, prefix: &str) -> (String, Uuid, Uuid) {
    let slug = format!("{prefix}-{}", Uuid::now_v7().simple());
    let token = register_org_token(app, "Onboarding Co", &slug).await;
    let (org_id, user_id) = me(app, &token).await;
    (token, org_id, user_id)
}

async fn use_onboarding_template(app: &axum::Router, token: &str) -> (Uuid, Value) {
    let response = send(
        app,
        Method::POST,
        "/api/v1/workflows/templates/new-client-onboarding/use",
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), 200, "use template");
    let body = body_json(response).await;
    let id: Uuid = body["id"].as_str().expect("workflow id").parse().unwrap();
    (id, body)
}

async fn enable_workflow(app: &axum::Router, token: &str, id: Uuid) {
    let response = send(
        app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{id}"),
        Some(token),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(response.status(), 200, "enable onboarding workflow");
}

async fn create_client(app: &axum::Router, token: &str, name: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/clients",
        Some(token),
        Some(json!({
            "name": name,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "create client");
    let body = body_json(response).await;
    body["id"].as_str().expect("client id").parse().unwrap()
}

async fn count_rows(state: &AppState, org_id: Uuid, sql: &str, bind_text: Option<&str>) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = match bind_text {
        Some(text) => sqlx::query_scalar(sql)
            .bind(org_id)
            .bind(text)
            .fetch_one(&mut *tx)
            .await
            .expect("count"),
        None => sqlx::query_scalar(sql)
            .bind(org_id)
            .fetch_one(&mut *tx)
            .await
            .expect("count"),
    };
    tx.commit().await.expect("commit");
    count
}

async fn invite_technician(app: &axum::Router, owner: &str, slug: &str) -> String {
    let email = format!("tech-{slug}@onboarding.test");
    let response = send(
        app,
        Method::POST,
        "/api/v1/org/users",
        Some(owner),
        Some(json!({
            "email": email,
            "display_name": "Technician",
            "role": "technician",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "invite technician");
    let invite = body_json(response).await;
    let setup_token = invite["invite"]["setup_token"]
        .as_str()
        .expect("setup token")
        .to_string();
    let accept = send(
        app,
        Method::POST,
        "/api/v1/org/users/accept-invite",
        None,
        Some(json!({
            "token": setup_token,
            "password": "correct-horse-battery",
        })),
    )
    .await;
    assert_eq!(accept.status(), 200, "accept invite");
    body_json(accept).await["access_token"]
        .as_str()
        .expect("technician token")
        .to_string()
}

#[tokio::test]
async fn existing_client_start_refuses_duplicate_active_and_checks_permissions() {
    let (state, app) = boot().await;
    let slug = format!("onboard-existing-{}", Uuid::now_v7().simple());
    let (owner, org_id, user_id) = fresh_org(&app, &slug).await;

    // Registration seeds the default template installed paused with lineage.
    let response = send(
        &app,
        Method::GET,
        "/api/v1/workflows/documents",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let documents = body_json(response).await;
    let seeded = documents["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|d| d["template_key"] == json!("new-client-onboarding"))
        .expect("new-client-onboarding is seeded by default");
    assert_eq!(seeded["lifecycle_state"], json!("paused"));
    assert_eq!(seeded["enabled"], json!(false));

    let client_id = create_client(&app, &owner, "Existing Onboarding Client").await;
    let (workflow_id, created) = use_onboarding_template(&app, &owner).await;
    assert_eq!(created["template_key"], json!("new-client-onboarding"));
    assert_eq!(created["subject_kind"], json!("client"));
    assert_eq!(created["lifecycle_state"], json!("draft"));
    assert_eq!(created["definition"]["allow_new_subject"], json!(true));
    assert_eq!(
        created["definition"]["duplicate_policy"],
        json!("refuse_active")
    );
    enable_workflow(&app, &owner, workflow_id).await;

    // Start for an existing client: no client is created, the job carries
    // the subject id and a client snapshot.
    let before = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM clients WHERE org_id = $1",
        None,
    )
    .await;
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "client",
            "subject_id": client_id,
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "existing client start");
    let run = body_json(response).await;
    assert_eq!(run["subject_kind"], json!("client"));
    assert_eq!(run["subject_id"], json!(client_id.to_string()));
    let job_id: Uuid = run["job_id"].as_str().expect("job id").parse().unwrap();
    let after = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM clients WHERE org_id = $1",
        None,
    )
    .await;
    assert_eq!(
        before, after,
        "starting for an existing client creates no client"
    );
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let job = sqlx::query("SELECT kind, payload FROM jobs WHERE id = $1")
        .bind(job_id)
        .fetch_one(&mut *tx)
        .await
        .expect("job");
    use sqlx::Row as _;
    assert_eq!(job.get::<String, _>("kind"), WORKFLOW_RESUME_JOB);
    let payload = job.get::<Value, _>("payload");
    assert_eq!(payload["op"], json!("start"));
    assert_eq!(payload["trigger_kind"], json!("manual"));
    assert_eq!(payload["subject_kind"], json!("client"));
    assert_eq!(payload["subject_id"], json!(client_id.to_string()));
    assert_eq!(payload["starter_user_id"], json!(user_id.to_string()));
    assert_eq!(
        payload["event"]["subject"]["client_id"],
        json!(client_id.to_string())
    );
    tx.commit().await.expect("commit");

    // An active run for the same client makes a second start a typed 409.
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        core_db::workflow_runs::insert_run(
            &mut tx,
            org_id,
            &core_db::workflow_runs::NewRun {
                rule_id: Some(workflow_id),
                rule_name: "New-client onboarding".into(),
                rule_version: 1,
                rule_definition: created["definition"].clone(),
                catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
                trigger: core_domain::workflow_runs::RunTrigger::Manual,
                trigger_event_id: None,
                trigger_job_id: Some(job_id),
                trigger_user_id: Some(user_id),
                owner_user_id: Some(user_id),
                subject_kind: Some("client".into()),
                subject_id: Some(client_id),
                inputs: json!({}),
                schedule_id: None,
                schedule_slot: None,
                resumed_from: None,
                resume_cursor: None,
            },
            core_domain::workflow_runs::RunStatus::Running,
        )
        .await
        .expect("active run");
        tx.commit().await.expect("commit run");
    }
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "client",
            "subject_id": client_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 409, "a second active run is refused");

    // A technician lacks admin:edit, so starting the workflow is refused and
    // nothing is queued.
    let tech = invite_technician(&app, &owner, &slug).await;
    let jobs_before = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND kind = $2",
        Some(WORKFLOW_RESUME_JOB),
    )
    .await;
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&tech),
        Some(json!({
            "subject_kind": "client",
            "subject_id": client_id,
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        403,
        "technician cannot start an admin workflow"
    );
    let jobs_after = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND kind = $2",
        Some(WORKFLOW_RESUME_JOB),
    )
    .await;
    assert_eq!(jobs_before, jobs_after);
}

#[tokio::test]
async fn new_client_start_creates_client_once_with_idempotency_replay() {
    let (state, app) = boot().await;
    let slug = format!("onboard-new-{}", Uuid::now_v7().simple());
    let (owner, org_id, user_id) = fresh_org(&app, &slug).await;
    let (workflow_id, _created) = use_onboarding_template(&app, &owner).await;
    enable_workflow(&app, &owner, workflow_id).await;

    // Without an idempotency key or without new_client_name the start is
    // refused before queueing or creating anything.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "client",
            "inputs": { "new_client_name": "No Key Client" },
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        422,
        "new client start needs an idempotency key"
    );
    let key = Uuid::now_v7().to_string();
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "client",
            "inputs": {},
            "idempotency_key": key,
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        422,
        "new client start needs new_client_name"
    );
    let clients_after_refusals = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM clients WHERE org_id = $1",
        None,
    )
    .await;
    assert_eq!(clients_after_refusals, 0);

    let name = format!("Brand New Client {}", Uuid::now_v7().simple());
    let payload = json!({
        "subject_kind": "client",
        "inputs": {
            "new_client_name": name,
            "new_client_notes": "Created through the onboarding workflow",
        },
        "idempotency_key": key,
    });
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(payload.clone()),
    )
    .await;
    assert_eq!(response.status(), 200, "new client start");
    let first = body_json(response).await;
    let client_id: Uuid = first["subject_id"]
        .as_str()
        .expect("new client id")
        .parse()
        .unwrap();
    assert_eq!(first["subject_kind"], json!("client"));
    let job_id = first["job_id"].clone();

    // The client exists through the normal creation path: row, lifecycle
    // event, audit detail and outbox event.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let row = sqlx::query(
        "SELECT name, notes, lifecycle_state FROM clients WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(client_id)
    .fetch_one(&mut *tx)
    .await
    .expect("created client");
    use sqlx::Row as _;
    assert_eq!(row.get::<String, _>("name"), name);
    assert_eq!(
        row.get::<Option<String>, _>("notes").as_deref(),
        Some("Created through the onboarding workflow")
    );
    assert_eq!(row.get::<String, _>("lifecycle_state"), "active");
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM audit_events WHERE org_id = $1 AND action = 'client.created' AND entity_id = $2 AND detail->>'via_workflow_start' = 'true'",
    )
    .bind(org_id)
    .bind(client_id.to_string())
    .fetch_one(&mut *tx)
    .await
    .expect("audit count");
    assert_eq!(audits, 1);
    let outbox: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM outbox_events WHERE org_id = $1 AND event_type = 'client.created' AND entity_id = $2",
    )
    .bind(org_id)
    .bind(client_id.to_string())
    .fetch_one(&mut *tx)
    .await
    .expect("outbox count");
    assert_eq!(outbox, 1);
    let job = sqlx::query("SELECT kind, payload FROM jobs WHERE id = $1")
        .bind(job_id.as_str().unwrap().parse::<Uuid>().unwrap())
        .fetch_one(&mut *tx)
        .await
        .expect("job");
    tx.commit().await.expect("commit");
    assert_eq!(job.get::<String, _>("kind"), WORKFLOW_RESUME_JOB);
    let job_payload = job.get::<Value, _>("payload");
    assert_eq!(job_payload["subject_id"], json!(client_id.to_string()));
    assert_eq!(job_payload["starter_user_id"], json!(user_id.to_string()));
    assert_eq!(
        job_payload["event"]["subject"]["id"],
        json!(client_id.to_string())
    );
    assert_eq!(
        job_payload["event"]["inputs"]["new_client_name"],
        json!(name)
    );

    // Replaying the same key and payload returns the same run and creates no
    // second client or job.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(payload),
    )
    .await;
    assert_eq!(response.status(), 200, "idempotent replay");
    let replay = body_json(response).await;
    assert_eq!(replay["subject_id"], first["subject_id"]);
    assert_eq!(replay["job_id"], first["job_id"]);
    let clients = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM clients WHERE org_id = $1",
        None,
    )
    .await;
    assert_eq!(clients, 1, "replay creates no second client");
    let jobs = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND kind = $2",
        Some(WORKFLOW_RESUME_JOB),
    )
    .await;
    assert_eq!(jobs, 1, "replay queues no second job");
    let outbox = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM outbox_events WHERE org_id = $1 AND event_type = 'client.created'",
        None,
    )
    .await;
    assert_eq!(outbox, 1, "replay emits no second client.created event");

    // The same key with a different payload is a typed conflict.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "client",
            "inputs": { "new_client_name": format!("Different {}", Uuid::now_v7().simple()) },
            "idempotency_key": key,
        })),
    )
    .await;
    assert_eq!(response.status(), 409, "reused key with different payload");
}

#[tokio::test]
async fn human_task_gating_waiver_and_permission_refusals() {
    let (state, app) = boot().await;
    let slug = format!("onboard-tasks-{}", Uuid::now_v7().simple());
    let (owner, org_id, user_id) = fresh_org(&app, &slug).await;
    let client_id = create_client(&app, &owner, "Task Gating Client").await;
    let (workflow_id, created) = use_onboarding_template(&app, &owner).await;
    let template = core_domain::workflow_templates::get("new-client-onboarding").expect("template");
    assert_eq!(created["definition"], template.document);

    // Seed an active onboarding run and two starter-assigned tasks with the
    // shipped evidence rule (completion requires a note).
    let now = Utc::now();
    let run_id = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let run = core_db::workflow_runs::insert_run(
            &mut tx,
            org_id,
            &core_db::workflow_runs::NewRun {
                rule_id: Some(workflow_id),
                rule_name: "New-client onboarding".into(),
                rule_version: 1,
                rule_definition: template.document.clone(),
                catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
                trigger: core_domain::workflow_runs::RunTrigger::Manual,
                trigger_event_id: None,
                trigger_job_id: None,
                trigger_user_id: Some(user_id),
                owner_user_id: Some(user_id),
                subject_kind: Some("client".into()),
                subject_id: Some(client_id),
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
                rule_id: Some(workflow_id),
                node_id: if index == 0 {
                    "portal_task".into()
                } else {
                    "folders_task".into()
                },
                iteration: 0,
                title: if index == 0 {
                    "Prepare portal access".into()
                } else {
                    "Set up shared folders and credential structure".into()
                },
                instructions: Some("Finish the onboarding step.".into()),
                assignee_kind: "starter".into(),
                assignee_user_id: Some(user_id),
                assignee_role: None,
                subject_kind: Some("client".into()),
                subject_id: Some(client_id),
                client_id: Some(client_id),
                due_at: Some(now + Duration::days(2)),
                expires_at: now + Duration::days(7),
                form: json!([]),
                checklist: json!(["Record what was done"]),
                evidence: json!({ "requireNote": true, "minAttachments": 0 }),
            },
        )
        .await
        .expect("task");
        tx.commit().await.expect("commit task");
    }

    // Owner sees both tasks for the client in the normal inbox.
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks?status=open&subject_kind=client&subject_id={client_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let inbox = body_json(response).await;
    assert_eq!(inbox["tasks"].as_array().map(Vec::len), Some(2));

    // Completion without the required evidence note is refused.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&owner),
        Some(json!({ "files": [] })),
    )
    .await;
    assert_eq!(response.status(), 422, "evidence note is required");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&owner),
        Some(json!({ "note": "Portal invitations sent to the two agreed contacts." })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let completed = body_json(response).await;
    assert_eq!(completed["task"]["status"], json!("completed"));
    assert_eq!(
        completed["task"]["completed_by"],
        json!(user_id.to_string())
    );

    // A second completion is a typed conflict and does not queue another wake.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&owner),
        Some(json!({ "note": "Again" })),
    )
    .await;
    assert_eq!(response.status(), 409);

    // Waiver requires a non-blank reason and records the actor.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/waive", task_ids[1]),
        Some(&owner),
        Some(json!({ "reason": "   " })),
    )
    .await;
    assert_eq!(response.status(), 422, "waiver needs a reason");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/waive", task_ids[1]),
        Some(&owner),
        Some(json!({ "reason": "Client keeps documents in their own tenant" })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let waived = body_json(response).await;
    assert_eq!(waived["task"]["status"], json!("waived"));
    assert_eq!(
        waived["task"]["waiver_reason"],
        json!("Client keeps documents in their own tenant")
    );
    let jobs = count_rows(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND kind = $2",
        Some(WORKFLOW_RESUME_JOB),
    )
    .await;
    assert_eq!(jobs, 2, "one resume job per completed or waived task");

    // A technician is not entitled to the task and cannot complete it; the
    // same refusal applies to starting the admin workflow.
    let tech = invite_technician(&app, &owner, &slug).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{}", task_ids[0]),
        Some(&tech),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "non-assignee cannot see the task");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[1]),
        Some(&tech),
        Some(json!({ "note": "Not mine" })),
    )
    .await;
    assert_eq!(
        response.status(),
        403,
        "non-assignee cannot complete the task"
    );
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&tech),
        Some(json!({
            "subject_kind": "client",
            "subject_id": client_id,
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        403,
        "technician cannot start the workflow"
    );

    // Another org cannot see or act on the task (RLS).
    let other_slug = format!("onboard-other-{}", Uuid::now_v7().simple());
    let other = register_org_token(&app, "Other Co", &other_slug).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{}", task_ids[0]),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
}
