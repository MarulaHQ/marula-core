//! Patch-window prep default workflow flows (issue #416).
//!
//! Covers the shipped template metadata, per-client schedule inputs and
//! timezone, ad-hoc manual window start, conflict acknowledgement, honest
//! notification delivery state and duplicate-free replay, record-linked risk
//! review, lined-up project tasks, outcome history, required-step prep state,
//! and permission / restricted-client / org isolation.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use chrono_tz::America::New_York;
use core_api::state::AppState;
use core_domain::workflow_runs::{RunStatus, RunTrigger};
use serde_json::{json, Value};
use uuid::Uuid;

const INTERNAL_TOKEN: &str = "patch-window-internal-token";
const PASSWORD: &str = "correct-horse-battery";

async fn boot() -> (AppState, axum::Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([61; 32]);
        config.internal_token = Some(INTERNAL_TOKEN.to_string());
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
    let token = register_org_token(app, "Patch Co", &slug).await;
    let (org_id, user_id) = me(app, &token).await;
    (token, org_id, user_id)
}

async fn create_client(app: &axum::Router, token: &str, name: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/clients",
        Some(token),
        Some(json!({ "name": name, "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(response.status(), 200, "client create");
    body_json(response).await["id"]
        .as_str()
        .expect("client id")
        .parse()
        .unwrap()
}

async fn create_contact(app: &axum::Router, token: &str, client_id: Uuid, email: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/contacts"),
        Some(token),
        Some(json!({ "name": "IT Manager", "email": email })),
    )
    .await;
    assert_eq!(response.status(), 200, "contact create");
    body_json(response).await["id"]
        .as_str()
        .expect("contact id")
        .parse()
        .unwrap()
}

async fn board_id(state: &AppState, org_id: Uuid) -> Uuid {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let id: Uuid = sqlx::query_scalar(
        "SELECT id FROM boards WHERE org_id = $1 ORDER BY is_default DESC, created_at LIMIT 1",
    )
    .bind(org_id)
    .fetch_one(&mut *tx)
    .await
    .expect("board");
    tx.commit().await.expect("commit");
    id
}

async fn create_ticket(
    app: &axum::Router,
    token: &str,
    board: Uuid,
    client_id: Uuid,
    title: &str,
    priority: &str,
) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/tickets",
        Some(token),
        Some(json!({
            "board_id": board,
            "title": title,
            "priority": priority,
            "client_id": client_id,
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "ticket create");
    body_json(response).await["id"]
        .as_str()
        .expect("ticket id")
        .parse()
        .unwrap()
}

async fn create_appointment(
    app: &axum::Router,
    token: &str,
    client_id: Uuid,
    title: &str,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/appointments",
        Some(token),
        Some(json!({
            "title": title,
            "client_id": client_id,
            "starts_at": starts_at,
            "ends_at": ends_at,
        })),
    )
    .await;
    assert_eq!(response.status(), 201, "appointment create");
    body_json(response).await["id"]
        .as_str()
        .expect("appointment id")
        .parse()
        .unwrap()
}

async fn workflow_from_template(app: &axum::Router, token: &str, name: &str) -> (Uuid, Value) {
    let response = send(
        app,
        Method::POST,
        "/api/v1/workflows/templates/patch-window-prep/use",
        Some(token),
        Some(json!({ "name": name })),
    )
    .await;
    assert_eq!(response.status(), 200, "template use");
    let body = body_json(response).await;
    assert_eq!(body["template_key"], json!("patch-window-prep"));
    assert_eq!(body["subject_kind"], json!("client"));
    assert_eq!(body["trigger_event"], json!("trigger.schedule"));
    (
        body["id"].as_str().unwrap().parse().unwrap(),
        body["definition"].clone(),
    )
}

async fn create_schedule(
    app: &axum::Router,
    token: &str,
    workflow_id: Uuid,
    client_id: Uuid,
    name: &str,
    timezone: &str,
    inputs: Value,
) -> Value {
    let response = send(
        app,
        Method::POST,
        "/api/v1/workflows/schedules",
        Some(token),
        Some(json!({
            "workflow_id": workflow_id,
            "name": name,
            "cadence": "monthly",
            "time_of_day": "09:00",
            "day_of_month": 1,
            "timezone": timezone,
            "scope_kind": "subject",
            "subject_kind": "client",
            "subject_id": client_id,
            "inputs": inputs,
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "schedule create");
    body_json(response).await
}

#[allow(clippy::too_many_arguments)]
async fn seed_run(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    workflow_id: Uuid,
    definition: &Value,
    client_id: Uuid,
    slot: Option<DateTime<Utc>>,
    inputs: Value,
) -> Uuid {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let run = core_db::workflow_runs::insert_run(
        &mut tx,
        org_id,
        &core_db::workflow_runs::NewRun {
            rule_id: Some(workflow_id),
            rule_name: "Patch-window prep".into(),
            rule_version: 1,
            rule_definition: definition.clone(),
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: if slot.is_some() {
                RunTrigger::Schedule
            } else {
                RunTrigger::Manual
            },
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(user_id),
            owner_user_id: Some(user_id),
            subject_kind: Some("client".into()),
            subject_id: Some(client_id),
            inputs,
            schedule_id: None,
            schedule_slot: slot,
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

async fn seam_node(
    app: &axum::Router,
    org_id: Uuid,
    actor: Uuid,
    node_id: &str,
    params: Value,
    context: Value,
) -> axum::response::Response {
    send(
        app,
        Method::POST,
        "/api/internal/workflow/node",
        Some(INTERNAL_TOKEN),
        Some(json!({
            "org_id": org_id,
            "actor_user_id": actor,
            "node_id": node_id,
            "params": params,
            "context": context,
        })),
    )
    .await
}

async fn client_view(app: &axum::Router, token: &str, client_id: Uuid) -> Value {
    let response = send(
        app,
        Method::GET,
        &format!("/api/v1/workflows/patch-window/clients/{client_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "client patch-window view");
    body_json(response).await
}

#[tokio::test]
async fn template_schedule_window_prep_notice_work_and_outcome_flow() {
    let (state, app) = boot().await;
    let (token, org_id, user_id) = fresh_org(&app, "patch-flow").await;

    // Shipped template metadata and paused default install.
    let response = send(
        &app,
        Method::GET,
        "/api/v1/workflows/templates/patch-window-prep",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let template = body_json(response).await;
    assert_eq!(template["key"], json!("patch-window-prep"));
    assert_eq!(template["subject_kind"], json!("client"));
    assert_eq!(template["trigger_kind"], json!("schedule"));
    assert_eq!(template["execution_mode"], json!("deterministic"));
    assert_eq!(template["install_by_default"], json!(true));
    assert_eq!(template["external_side_effects"], json!(true));
    assert!(template["steps"].as_array().is_some_and(|s| !s.is_empty()));
    let seeded = template["installed"]
        .as_array()
        .expect("installed")
        .iter()
        .find(|i| i["lifecycle_state"] == json!("paused"))
        .expect("paused default install");
    assert_eq!(seeded["enabled"], json!(false));

    let client = create_client(&app, &token, "Patch Client").await;
    let contact = create_contact(&app, &token, client, "it@patch.example").await;
    let (workflow_id, definition) =
        workflow_from_template(&app, &token, "Patch-window prep flow").await;

    // Schedule with typed inputs and an IANA timezone; each input optional.
    let schedule_inputs = json!({
        "lead_time_hours": 48,
        "duration_hours": 2,
        "scope": "Acme HQ workstations",
        "responsible_user_id": user_id.to_string(),
        "responsible_team": "Network operations",
        "notify_contact_ids": contact.to_string(),
        "maintenance_note": "Change freeze ends Friday",
        "send_notice": true,
        "followup_on_incomplete": true,
    });
    let created = create_schedule(
        &app,
        &token,
        workflow_id,
        client,
        "Monthly patch window",
        "America/New_York",
        schedule_inputs.clone(),
    )
    .await;
    let schedule = &created["schedule"];
    assert_eq!(schedule["subject_id"], json!(client.to_string()));
    assert_eq!(schedule["timezone"], json!("America/New_York"));
    assert_eq!(schedule["inputs"]["lead_time_hours"], json!(48));
    let next_run: DateTime<Utc> =
        DateTime::parse_from_rfc3339(schedule["next_run_at"].as_str().unwrap())
            .unwrap()
            .with_timezone(&Utc);
    let local = next_run.with_timezone(&New_York);
    assert_eq!(local.format("%H:%M").to_string(), "09:00");
    assert_eq!(local.day().to_string(), "1");

    let empty_client = create_client(&app, &token, "Defaults Client").await;
    let empty = create_schedule(
        &app,
        &token,
        workflow_id,
        empty_client,
        "Defaults schedule",
        "UTC",
        json!({}),
    )
    .await;
    assert_eq!(
        empty["schedule"]["inputs"],
        json!({
            "lead_time_hours": 72,
            "duration_hours": 2,
            "scope": "Client-wide patch window",
            "responsible_team": "operations",
            "send_notice": true,
            "followup_on_incomplete": true,
        })
    );
    let bad_inputs_client = create_client(&app, &token, "Bad Inputs Client").await;
    let response = send(
        &app,
        Method::POST,
        "/api/v1/workflows/schedules",
        Some(&token),
        Some(json!({
            "workflow_id": workflow_id,
            "name": "Bad inputs",
            "cadence": "monthly",
            "time_of_day": "09:00",
            "day_of_month": 1,
            "timezone": "UTC",
            "scope_kind": "subject",
            "subject_kind": "client",
            "subject_id": bad_inputs_client,
            "inputs": { "not_an_input": 1 },
        })),
    )
    .await;
    assert_eq!(response.status(), 422, "unknown schedule input refused");

    // A window conflict and an open high-priority ticket are linked records.
    let slot = Utc.with_ymd_and_hms(2030, 1, 1, 14, 0, 0).unwrap();
    let window_start = slot + Duration::hours(48);
    let window_end = window_start + Duration::hours(2);
    let board = board_id(&state, org_id).await;
    let risk_ticket = create_ticket(&app, &token, board, client, "Open P1 outage", "p1").await;
    let appointment = create_appointment(
        &app,
        &token,
        client,
        "Quarterly maintenance visit",
        window_start + Duration::minutes(30),
        window_start + Duration::minutes(90),
    )
    .await;
    let run_id = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        client,
        Some(slot),
        schedule_inputs.clone(),
    )
    .await;
    // Seed one open workflow task so prep state is observable.
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        core_db::workflow_tasks::insert_task(
            &mut tx,
            Uuid::now_v7(),
            &core_db::workflow_tasks::NewTask {
                org_id,
                run_id,
                rule_id: Some(workflow_id),
                node_id: "confirm_window".into(),
                iteration: 0,
                title: "Confirm the patch window schedule".into(),
                instructions: None,
                assignee_kind: "starter".into(),
                assignee_user_id: Some(user_id),
                assignee_role: None,
                subject_kind: Some("client".into()),
                subject_id: Some(client),
                client_id: Some(client),
                due_at: None,
                expires_at: Utc::now() + Duration::days(7),
                form: json!([]),
                checklist: json!([]),
                evidence: json!({}),
            },
        )
        .await
        .expect("task insert");
        tx.commit().await.expect("commit task");
    }
    let context = json!({
        "run_id": run_id,
        "subject_kind": "client",
        "subject_id": client,
        "inputs": {
            "lead_time_hours": 48,
            "duration_hours": 2,
            "timezone": "UTC",
            "scope": "Acme HQ workstations",
            "responsible_user_id": user_id,
            "responsible_team": "Network operations",
            "notify_contact_ids": contact,
            "notify_emails": "ops@patch.example",
            "maintenance_note": "Change freeze ends Friday",
            "followup_on_incomplete": true,
        },
        "event_type": "workflow.schedule",
    });
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.open",
        json!({}),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200, "open window");
    let opened = body_json(response).await["output"].clone();
    let window_id: Uuid = opened["windowId"].as_str().unwrap().parse().unwrap();
    assert_eq!(opened["windowKey"], json!("2030-01-01T14:00"));
    assert_eq!(opened["hasConflicts"], json!(true));
    assert_eq!(opened["conflictCount"], json!(1));
    assert_eq!(opened["conflicts"][0]["id"], json!(appointment.to_string()));
    assert_eq!(opened["risks"][0]["id"], json!(risk_ticket.to_string()));
    assert!(opened["riskSummary"]
        .as_str()
        .unwrap()
        .contains("Open P1 outage"));
    let work_start: DateTime<Utc> =
        DateTime::parse_from_rfc3339(opened["workDueAt"].as_str().unwrap())
            .unwrap()
            .with_timezone(&Utc);
    assert!(
        work_start < window_end,
        "prep work is due before the window ends"
    );
    let _ = window_end;

    // Replaying open returns the same window without minting a second row.
    let replay = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.open",
        json!({}),
        context.clone(),
    )
    .await;
    assert_eq!(replay.status(), 200);
    assert_eq!(
        body_json(replay).await["output"]["windowId"],
        json!(window_id.to_string())
    );

    // Confirmation over a conflict requires the explicit acknowledgement.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.confirm",
        json!({ "windowId": window_id, "conflictAcknowledged": false, "notes": "Looks fine" }),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 409, "unacknowledged conflict is refused");
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.confirm",
        json!({ "windowId": window_id, "conflictAcknowledged": true, "notes": "Continuing with maintenance visit noted" }),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200);
    let confirmed = body_json(response).await;
    assert_eq!(confirmed["output"]["confirmed"], json!(true));
    assert_eq!(confirmed["output"]["conflictAcknowledged"], json!(true));

    // Without a configured transport the notice is recorded as held, never sent.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.notify",
        json!({ "windowId": window_id }),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200);
    let held = body_json(response).await["output"].clone();
    assert_eq!(held["state"], json!("held"));
    assert_eq!(held["queued"], json!(0));
    assert_eq!(held["held"], json!(2));

    // Configure an email transport and replay: the notice queues once and
    // replaying returns already_queued with one ledger row per recipient.
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        core_db::settings::upsert_org_setting(
            &mut tx,
            org_id,
            core_domain::settings::EMAIL_TRANSPORT,
            &json!("smtp"),
            user_id,
        )
        .await
        .expect("setting");
        core_db::byok::upsert_secret(
            &mut tx,
            Uuid::now_v7(),
            org_id,
            "mail.smtp",
            b"sealed-secret-bytes",
            Some(user_id),
        )
        .await
        .expect("byok");
        tx.commit().await.expect("commit transport");
    }
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.notify",
        json!({ "windowId": window_id }),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200);
    let queued = body_json(response).await["output"].clone();
    assert_eq!(queued["state"], json!("queued"));
    assert_eq!(queued["queued"], json!(2));
    assert_eq!(queued["failed"], json!(0));
    let replay = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.notify",
        json!({ "windowId": window_id }),
        context.clone(),
    )
    .await;
    assert_eq!(replay.status(), 200);
    let replayed = body_json(replay).await["output"].clone();
    assert_eq!(replayed["state"], json!("queued"));
    let recipients = replayed["recipients"].as_array().unwrap();
    assert!(recipients
        .iter()
        .all(|r| r["status"] == json!("already_queued")));

    // Risk review records notes and links against the window.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.reviewRisks",
        json!({
            "windowId": window_id,
            "notes": "Maintenance visit overlaps; technician aware",
            "links": format!("ticket/{risk_ticket}; appointment/{appointment}")
        }),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200);
    let reviewed = body_json(response).await;
    assert_eq!(reviewed["output"]["risksReviewed"], json!(true));
    assert_eq!(reviewed["output"]["riskCount"], json!(1));

    // Work lines up in a real project with tasks due before the window,
    // assigned to the responsible technician, and replay adds no duplicate.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.lineUpWork",
        json!({ "windowId": window_id }),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200);
    let lined = body_json(response).await["output"].clone();
    let project_id: Uuid = lined["projectId"].as_str().unwrap().parse().unwrap();
    let task_ids = lined["taskIds"].as_array().expect("task ids").clone();
    assert_eq!(task_ids.len(), 2);
    assert_eq!(lined["created"], json!(true));
    let replay = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.lineUpWork",
        json!({ "windowId": window_id }),
        context.clone(),
    )
    .await;
    assert_eq!(replay.status(), 200);
    assert_eq!(body_json(replay).await["output"]["created"], json!(false));
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let tasks = core_db::projects::list_tasks(
            &mut *tx,
            org_id,
            project_id,
            core_db::projects::TaskFilter {
                phase_id: None,
                status: None,
                assignee_id: None,
                milestone: None,
                limit: 20,
                offset: 0,
            },
        )
        .await
        .expect("list tasks");
        assert_eq!(tasks.len(), 2, "replay did not duplicate prep tasks");
        for task in &tasks {
            assert_eq!(task.assignee_id, Some(user_id));
            assert!(task.due_at.is_some_and(|due| due < window_end));
            assert_eq!(task.role_key.as_deref(), Some("Network operations"));
        }
        tx.commit().await.expect("commit");
    }

    // Client view shows the upcoming window with prep state and recipients.
    let view = client_view(&app, &token, client).await;
    assert_eq!(view["client_name"], json!("Patch Client"));
    assert_eq!(view["upcoming"].as_array().map(Vec::len), Some(1));
    let upcoming = &view["upcoming"][0];
    assert_eq!(upcoming["id"], json!(window_id.to_string()));
    assert_eq!(upcoming["has_conflicts"], json!(true));
    assert_eq!(upcoming["conflict_acknowledged"], json!(true));
    assert_eq!(upcoming["notice_state"], json!("queued"));
    assert_eq!(upcoming["notifications"].as_array().map(Vec::len), Some(2));
    assert_eq!(upcoming["prep_state"]["total"], json!(1));
    assert_eq!(upcoming["prep_state"]["open"], json!(1));
    assert_eq!(upcoming["prep_state"]["ready"], json!(false));

    // Record the outcome: incomplete opens one follow-up task and replays cleanly.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.recordOutcome",
        json!({
            "windowId": window_id,
            "outcome": "blocked",
            "notes": "Remote access was unavailable during the window",
            "evidence": "change CHG-44",
            "followUpNeeded": false
        }),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200);
    let outcome = body_json(response).await["output"].clone();
    assert_eq!(outcome["outcome"], json!("blocked"));
    assert_eq!(outcome["followUpNeeded"], json!(true));
    let follow_up_id: Uuid = outcome["followUpTaskId"].as_str().unwrap().parse().unwrap();
    let replay = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.recordOutcome",
        json!({
            "windowId": window_id,
            "outcome": "blocked",
            "notes": "Remote access was unavailable during the window",
            "evidence": "change CHG-44"
        }),
        context.clone(),
    )
    .await;
    assert_eq!(replay.status(), 200);
    assert_eq!(
        body_json(replay).await["output"]["followUpTaskId"],
        json!(follow_up_id.to_string())
    );
    let other = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.recordOutcome",
        json!({
            "windowId": window_id,
            "outcome": "went_ahead",
            "notes": "Different outcome after record",
            "evidence": "x"
        }),
        context.clone(),
    )
    .await;
    assert_eq!(other.status(), 409, "outcome cannot be rewritten");
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM project_tasks WHERE org_id = $1 AND project_id = $2",
        )
        .bind(org_id)
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .expect("count tasks");
        assert_eq!(count, 3, "two prep tasks plus one follow-up task");
        tx.commit().await.expect("commit");
    }
    let view = client_view(&app, &token, client).await;
    assert_eq!(view["upcoming"].as_array().map(Vec::len), Some(0));
    assert_eq!(view["last_outcome"]["outcome"], json!("blocked"));
    assert_eq!(
        view["last_outcome"]["outcome_evidence"],
        json!("change CHG-44")
    );
    assert_eq!(view["history"].as_array().map(Vec::len), Some(1));
    assert_eq!(view["last_outcome"]["follow_up_needed"], json!(true));

    // Manual ad-hoc window start with explicit range and no follow-up input.
    let manual_inputs = json!({
        "window_start": "2031-06-01T10:00:00Z",
        "window_end": "2031-06-01T12:00:00Z",
        "scope": "Branch office servers",
        "responsible_team": "operations",
        "followup_on_incomplete": false
    });
    let manual_run = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        client,
        None,
        manual_inputs.clone(),
    )
    .await;
    let manual_ctx = json!({
        "run_id": manual_run,
        "subject_kind": "client",
        "subject_id": client,
        "inputs": manual_inputs,
        "event_type": "workflow.manual",
    });
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.open",
        json!({}),
        manual_ctx.clone(),
    )
    .await;
    assert_eq!(response.status(), 200);
    let manual = body_json(response).await["output"].clone();
    assert_eq!(manual["windowStart"], json!("2031-06-01T10:00:00+00:00"));
    assert_eq!(manual["windowEnd"], json!("2031-06-01T12:00:00+00:00"));
    assert_eq!(manual["windowKey"], json!("2031-06-01T10:00"));
    let manual_id: Uuid = manual["windowId"].as_str().unwrap().parse().unwrap();
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "patchWindow.recordOutcome",
        json!({
            "windowId": manual_id,
            "outcome": "cancelled",
            "notes": "Client asked to defer",
            "evidence": "email 2031-05-30"
        }),
        manual_ctx.clone(),
    )
    .await;
    assert_eq!(response.status(), 200);
    let cancelled = body_json(response).await["output"].clone();
    assert_eq!(cancelled["followUpNeeded"], json!(false));
    assert_eq!(cancelled["followUpTaskId"], Value::Null);

    // Another org cannot read this client's windows or act on its window.
    let (other_token, _, _) = fresh_org(&app, "patch-flow-other").await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/patch-window/clients/{client}"),
        Some(&other_token),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
}

#[tokio::test]
async fn restricted_client_and_permissions_are_enforced() {
    let (state, app) = boot().await;
    let (token, org_id, owner_id) = fresh_org(&app, "patch-perm").await;
    let open_client = create_client(&app, &token, "Open Patch Client").await;
    let restricted_client = create_client(&app, &token, "Restricted Patch Client").await;
    let other_user_id = Uuid::now_v7();
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        sqlx::query("UPDATE clients SET restricted_to = $1::jsonb WHERE org_id = $2 AND id = $3")
            .bind(json!([other_user_id]))
            .bind(org_id)
            .bind(restricted_client)
            .execute(&mut *tx)
            .await
            .expect("restrict client");
        tx.commit().await.expect("commit");
    }
    let (workflow_id, definition) =
        workflow_from_template(&app, &token, "Patch-window prep permissions").await;
    for (client, start) in [
        (open_client, "2032-01-10T10:00:00Z"),
        (restricted_client, "2032-02-10T10:00:00Z"),
    ] {
        let inputs =
            json!({ "window_start": start, "window_end": start.replace("10:00", "12:00") });
        let run_id = seed_run(
            &state,
            org_id,
            owner_id,
            workflow_id,
            &definition,
            client,
            None,
            inputs.clone(),
        )
        .await;
        let response = seam_node(
            &app,
            org_id,
            owner_id,
            "patchWindow.open",
            json!({}),
            json!({
                "run_id": run_id,
                "subject_kind": "client",
                "subject_id": client,
                "inputs": inputs,
                "event_type": "workflow.manual",
            }),
        )
        .await;
        assert_eq!(response.status(), 200, "owner opens the window");
    }
    client_view(&app, &token, restricted_client).await;

    // A technician holds clients:view but is not in the restricted list.
    let tech_email = format!("tech-{}@patch.test", Uuid::now_v7().simple());
    let tech_id = Uuid::now_v7();
    let password_hash = core_api::auth::password::hash_async(PASSWORD.to_string())
        .await
        .expect("hash");
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        core_db::users::create_user(
            &mut *tx,
            tech_id,
            org_id,
            &tech_email,
            "Technician",
            &password_hash,
            "UTC",
        )
        .await
        .expect("user");
        let role_id: Uuid =
            sqlx::query_scalar("SELECT id FROM roles WHERE org_id = $1 AND builtin = 'technician'")
                .bind(org_id)
                .fetch_one(&mut *tx)
                .await
                .expect("role");
        core_db::users::assign_role(&mut *tx, tech_id, role_id)
            .await
            .expect("assign");
        tx.commit().await.expect("commit");
    }
    let response = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "email": tech_email, "password": PASSWORD })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let tech_token = body_json(response).await["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/patch-window/clients/{restricted_client}"),
        Some(&tech_token),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "restricted client view is hidden");
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/patch-window/clients/{open_client}"),
        Some(&tech_token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "open client remains visible");

    // The technician cannot call the patch-window seam actions.
    let response = seam_node(
        &app,
        org_id,
        tech_id,
        "patchWindow.open",
        json!({}),
        json!({
            "run_id": Uuid::now_v7(),
            "subject_kind": "client",
            "subject_id": open_client,
            "inputs": {},
        }),
    )
    .await;
    assert_eq!(response.status(), 403, "action requires admin:edit");
}
