//! Backup verification default workflow flows (issue #414).
//!
//! Covers the per-client schedule with typed inputs and timezone, typed result
//! capture (pass, fail, not_verified) with notes/evidence/actor, the restore
//! cadence and carry-forward rule, failure and missed follow-up idempotency,
//! resolution on a later pass, the client history and team queue reads, and
//! restricted-client visibility. Runs through the real core-api router.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use chrono::{DateTime, TimeZone, Utc};
use chrono_tz::America::New_York;
use core_api::state::AppState;
use core_domain::workflow_runs::{RunStatus, RunTrigger};
use serde_json::{json, Value};
use uuid::Uuid;

const INTERNAL_TOKEN: &str = "backup-verification-internal-token";
const PASSWORD: &str = "correct-horse-battery";

async fn boot() -> (AppState, axum::Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([58; 32]);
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
    let token = register_org_token(app, "Backup Co", &slug).await;
    let (org_id, user_id) = me(app, &token).await;
    (token, org_id, user_id)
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
    assert_eq!(response.status(), 200, "client create must succeed");
    body_json(response).await["id"]
        .as_str()
        .expect("client id")
        .parse()
        .expect("client uuid")
}

async fn workflow_from_template(app: &axum::Router, token: &str, name: &str) -> (Uuid, Value) {
    let response = send(
        app,
        Method::POST,
        "/api/v1/workflows/templates/backup-verification/use",
        Some(token),
        Some(json!({ "name": name })),
    )
    .await;
    assert_eq!(response.status(), 200, "template use must succeed");
    let body = body_json(response).await;
    assert_eq!(body["template_key"], json!("backup-verification"));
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
            "cadence": "daily",
            "time_of_day": "08:30",
            "timezone": timezone,
            "scope_kind": "subject",
            "subject_kind": "client",
            "subject_id": client_id,
            "inputs": inputs,
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "schedule create must succeed");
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
    slot: DateTime<Utc>,
    inputs: Value,
) -> Uuid {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let run = core_db::workflow_runs::insert_run(
        &mut tx,
        org_id,
        &core_db::workflow_runs::NewRun {
            rule_id: Some(workflow_id),
            rule_name: "Backup verification".into(),
            rule_version: 1,
            rule_definition: definition.clone(),
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: RunTrigger::Schedule,
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(user_id),
            owner_user_id: Some(user_id),
            subject_kind: Some("client".into()),
            subject_id: Some(client_id),
            inputs,
            schedule_id: None,
            schedule_slot: Some(slot),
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

#[allow(clippy::too_many_arguments)]
async fn open_period(
    app: &axum::Router,
    org_id: Uuid,
    user_id: Uuid,
    run_id: Uuid,
    client_id: Uuid,
    inputs: Value,
    period_key: &str,
    due_at: &str,
) -> Value {
    let response = seam_node(
        app,
        org_id,
        user_id,
        "backupVerification.open",
        json!({ "periodKey": period_key, "dueAt": due_at }),
        json!({
            "run_id": run_id,
            "subject_kind": "client",
            "subject_id": client_id,
            "inputs": inputs,
            "event_type": "workflow.schedule",
        }),
    )
    .await;
    assert_eq!(response.status(), 200, "open period must succeed");
    let body = body_json(response).await;
    assert_eq!(body["status"], json!("applied"));
    body["output"].clone()
}

#[allow(clippy::too_many_arguments)]
async fn record_result(
    app: &axum::Router,
    org_id: Uuid,
    user_id: Uuid,
    run_id: Uuid,
    client_id: Uuid,
    inputs: Value,
    params: Value,
) -> axum::response::Response {
    seam_node(
        app,
        org_id,
        user_id,
        "backupVerification.record",
        params,
        json!({
            "run_id": run_id,
            "subject_kind": "client",
            "subject_id": client_id,
            "inputs": inputs,
            "event_type": "workflow.schedule",
        }),
    )
    .await
}

async fn client_history(app: &axum::Router, token: &str, client_id: Uuid) -> Value {
    let response = send(
        app,
        Method::GET,
        &format!("/api/v1/workflows/backup-verification/clients/{client_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "client history must succeed");
    body_json(response).await
}

async fn queue(app: &axum::Router, token: &str) -> Value {
    let response = send(
        app,
        Method::GET,
        "/api/v1/workflows/backup-verification/queue",
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "queue must succeed");
    body_json(response).await
}

async fn add_user_with_role(
    state: &AppState,
    org_id: Uuid,
    builtin: Option<&str>,
    custom_role_id: Option<Uuid>,
    label: &str,
) -> (Uuid, String, String) {
    let email = format!("{label}-{}@backup.test", Uuid::now_v7().simple());
    let password_hash = core_api::auth::password::hash_async(PASSWORD.to_string())
        .await
        .expect("hash");
    let user_id = Uuid::now_v7();
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    core_db::users::create_user(
        &mut *tx,
        user_id,
        org_id,
        &email,
        label,
        &password_hash,
        "UTC",
    )
    .await
    .expect("user insert");
    let role_id = match custom_role_id {
        Some(id) => id,
        None => sqlx::query_scalar!(
            "SELECT id FROM roles WHERE org_id = $1 AND builtin = $2",
            org_id,
            builtin.expect("builtin role")
        )
        .fetch_one(&mut *tx)
        .await
        .expect("builtin role exists"),
    };
    core_db::users::assign_role(&mut *tx, user_id, role_id)
        .await
        .expect("role assign");
    tx.commit().await.expect("commit user");
    (user_id, email, PASSWORD.to_string())
}

async fn login(app: &axum::Router, email: &str, password: &str) -> String {
    let response = send(
        app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(response.status(), 200, "login must succeed");
    body_json(response).await["access_token"]
        .as_str()
        .expect("token")
        .to_string()
}

#[tokio::test]
async fn template_schedule_inputs_timezone_and_result_capture_flow() {
    let (state, app) = boot().await;
    let (token, org_id, user_id) = fresh_org(&app, "backup-capture").await;

    // The shipped template is in the catalogue with complete metadata and is
    // installed by default, paused because it has side effects.
    let response = send(
        &app,
        Method::GET,
        "/api/v1/workflows/templates/backup-verification",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let template = body_json(response).await;
    assert_eq!(template["key"], json!("backup-verification"));
    assert_eq!(template["version"], json!(1));
    assert_eq!(template["subject_kind"], json!("client"));
    assert_eq!(template["trigger_kind"], json!("schedule"));
    assert_eq!(template["trigger_event"], json!("trigger.schedule"));
    assert_eq!(template["execution_mode"], json!("deterministic"));
    assert_eq!(template["install_by_default"], json!(true));
    assert_eq!(template["external_side_effects"], json!(true));
    assert!(template["steps"].as_array().is_some_and(|s| !s.is_empty()));
    assert!(template["inputs"].as_array().is_some_and(|i| i.len() >= 5));
    let seeded = template["installed"]
        .as_array()
        .expect("installed array")
        .iter()
        .find(|i| i["lifecycle_state"] == json!("paused"))
        .expect("default install is seeded paused");
    assert_eq!(seeded["enabled"], json!(false));

    let client = create_client(&app, &token, "Capture Client").await;
    let empty_client = create_client(&app, &token, "Defaults Client").await;
    let (workflow_id, definition) =
        workflow_from_template(&app, &token, "Backup verification capture").await;

    // Schedule with configured inputs and a timezone: next_run_at lands at
    // 08:30 in the schedule's own zone.
    let inputs = json!({
        "responsible_team": "Network operations",
        "backup_sources": "Veeam nightly + M365 mailbox",
        "restore_check_every_n": 2,
        "escalation_assignee_id": user_id.to_string(),
    });
    let created = create_schedule(
        &app,
        &token,
        workflow_id,
        client,
        "Daily backup check",
        "America/New_York",
        inputs.clone(),
    )
    .await;
    let schedule = &created["schedule"];
    assert_eq!(schedule["scope_kind"], json!("subject"));
    assert_eq!(schedule["subject_kind"], json!("client"));
    assert_eq!(schedule["subject_id"], json!(client.to_string()));
    assert_eq!(schedule["timezone"], json!("America/New_York"));
    assert_eq!(schedule["inputs"], inputs);
    let next_run: DateTime<Utc> =
        DateTime::parse_from_rfc3339(schedule["next_run_at"].as_str().expect("next_run_at"))
            .expect("valid RFC3339")
            .with_timezone(&Utc);
    let local = next_run.with_timezone(&New_York);
    assert_eq!(local.format("%H:%M").to_string(), "08:30");
    assert!(next_run > Utc::now());

    // A schedule created with `{}` still validates because every input is
    // optional and carries a default where the flow needs one.
    let empty = create_schedule(
        &app,
        &token,
        workflow_id,
        empty_client,
        "Defaults check",
        "UTC",
        json!({}),
    )
    .await;
    assert_eq!(
        empty["schedule"]["inputs"],
        json!({
            "responsible_team": "operations",
            "backup_sources": "Primary backup set",
            "restore_check_every_n": 4
        })
    );

    // Unknown keys and bad timezones are refused.
    let bad_inputs_client = create_client(&app, &token, "Bad Inputs Client").await;
    let response = send(
        &app,
        Method::POST,
        "/api/v1/workflows/schedules",
        Some(&token),
        Some(json!({
            "workflow_id": workflow_id,
            "name": "Bad inputs",
            "cadence": "daily",
            "time_of_day": "08:30",
            "timezone": "UTC",
            "scope_kind": "subject",
            "subject_kind": "client",
            "subject_id": bad_inputs_client,
            "inputs": { "not_an_input": 1 },
        })),
    )
    .await;
    assert_eq!(response.status(), 422);
    let bad_zone_client = create_client(&app, &token, "Bad Zone Client").await;
    let response = send(
        &app,
        Method::POST,
        "/api/v1/workflows/schedules",
        Some(&token),
        Some(json!({
            "workflow_id": workflow_id,
            "name": "Bad zone",
            "cadence": "daily",
            "time_of_day": "08:30",
            "timezone": "Mars/Olympus",
            "scope_kind": "subject",
            "subject_kind": "client",
            "subject_id": bad_zone_client,
            "inputs": {},
        })),
    )
    .await;
    assert_eq!(response.status(), 422);

    // Schedules list exposes the typed inputs for the client surface.
    let response = send(
        &app,
        Method::GET,
        &format!(
            "/api/v1/workflows/schedules?workflow_id={workflow_id}&subject_kind=client&subject_id={client}"
        ),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let listed = body_json(response).await;
    let rows = listed["schedules"].as_array().expect("schedules");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["inputs"]["restore_check_every_n"], json!(2));

    // Open the period through the workflow action seam and record a pass with
    // evidence and an explicit actor/completion time.
    let slot = Utc.with_ymd_and_hms(2030, 1, 15, 13, 30, 0).unwrap();
    let run_id = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        client,
        slot,
        inputs.clone(),
    )
    .await;
    let opened = open_period(
        &app,
        org_id,
        user_id,
        run_id,
        client,
        inputs.clone(),
        "2026-11-01",
        "2099-01-01T00:00:00Z",
    )
    .await;
    let period_id = opened["periodId"].as_str().expect("periodId").to_string();
    assert_eq!(opened["periodKey"], json!("2026-11-01"));
    assert_eq!(
        opened["restoreDue"],
        json!(true),
        "first period is restore-due"
    );
    assert_eq!(opened["previousRestoreAt"], Value::Null);

    let recorded = record_result(
        &app,
        org_id,
        user_id,
        run_id,
        client,
        inputs.clone(),
        json!({
            "kind": "verification",
            "result": "pass",
            "notes": "Nightly backups completed for both sources",
            "evidence": "https://backup.example.test/jobs/42",
            "periodId": period_id,
            "completedBy": user_id.to_string(),
            "completedAt": "2026-11-01T09:45:00Z",
        }),
    )
    .await;
    assert_eq!(recorded.status(), 200);
    let recorded = body_json(recorded).await;
    assert_eq!(recorded["output"]["kind"], json!("verification"));
    assert_eq!(recorded["output"]["result"], json!("pass"));
    assert_eq!(recorded["output"]["followUpId"], Value::Null);
    assert_eq!(recorded["output"]["ticketId"], Value::Null);
    assert_eq!(recorded["output"]["resolvedFollowUps"], json!(0));

    let history = client_history(&app, &token, client).await;
    assert_eq!(history["client_name"], json!("Capture Client"));
    assert_eq!(
        history["last_verification"]["verification_result"],
        json!("pass")
    );
    assert_eq!(
        history["last_verification"]["verification_notes"],
        json!("Nightly backups completed for both sources")
    );
    assert_eq!(
        history["last_verification"]["verification_evidence"],
        json!("https://backup.example.test/jobs/42")
    );
    assert_eq!(
        history["last_verification"]["verified_by"],
        json!(user_id.to_string())
    );
    assert_eq!(
        history["last_verification"]["verified_at"],
        json!("2026-11-01T09:45:00Z")
    );
    assert_eq!(history["last_restore_at"], Value::Null);
    assert_eq!(history["open_followups"], json!(0));
    assert_eq!(history["periods"].as_array().map(Vec::len), Some(1));

    // Restore result records the actor, evidence and timestamp; the stored
    // last restore becomes visible on history.
    let restore = record_result(
        &app,
        org_id,
        user_id,
        run_id,
        client,
        inputs.clone(),
        json!({
            "kind": "restore",
            "result": "pass",
            "notes": "Restored mailbox export and opened sample messages",
            "evidence": "restore-run-2026-11-01",
            "periodId": period_id,
            "completedBy": user_id.to_string(),
            "completedAt": "2026-11-01T11:00:00Z",
        }),
    )
    .await;
    assert_eq!(restore.status(), 200);
    let restore = body_json(restore).await;
    assert_eq!(restore["output"]["kind"], json!("restore"));
    assert_eq!(restore["output"]["result"], json!("pass"));
    let history = client_history(&app, &token, client).await;
    assert_eq!(history["last_restore_at"], json!("2026-11-01T11:00:00Z"));
    assert_eq!(history["periods"][0]["restore_result"], json!("pass"));

    // Another org cannot see the history or the queue rows.
    let (other_token, _, _) = fresh_org(&app, "backup-capture-other").await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/backup-verification/clients/{client}"),
        Some(&other_token),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
    assert_eq!(queue(&app, &other_token).await["total"], json!(0));

    // not_verified is stored honestly and opens no follow-up.
    let run2 = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        client,
        slot + chrono::Duration::days(1),
        inputs.clone(),
    )
    .await;
    let opened2 = open_period(
        &app,
        org_id,
        user_id,
        run2,
        client,
        inputs.clone(),
        "2026-11-02",
        "2099-01-02T00:00:00Z",
    )
    .await;
    assert_eq!(
        opened2["restoreDue"],
        json!(false),
        "every-2 cadence skips the second period"
    );
    let period2 = opened2["periodId"].as_str().unwrap().to_string();
    let response = record_result(
        &app,
        org_id,
        user_id,
        run2,
        client,
        inputs.clone(),
        json!({
            "kind": "verification",
            "result": "not_verified",
            "notes": "Backup console was unreachable during the window",
            "evidence": "console timeout at 09:00",
            "periodId": period2,
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let not_verified = body_json(response).await;
    assert_eq!(not_verified["output"]["result"], json!("not_verified"));
    assert_eq!(not_verified["output"]["followUpId"], Value::Null);
    assert_eq!(not_verified["output"]["ticketId"], Value::Null);
    // CompletedBy omitted defaults to the acting user.
    let history = client_history(&app, &token, client).await;
    let period = history["periods"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["period_key"] == json!("2026-11-02"))
        .expect("period 2 in history");
    assert_eq!(period["verification_result"], json!("not_verified"));
    assert_eq!(period["verified_by"], json!(user_id.to_string()));
    assert_eq!(
        period["verification_notes"],
        json!("Backup console was unreachable during the window")
    );
}

#[tokio::test]
async fn restore_cadence_carry_forward_failure_dedupe_and_missed_resolve_flow() {
    let (state, app) = boot().await;
    let (token, org_id, user_id) = fresh_org(&app, "backup-cadence").await;
    let client = create_client(&app, &token, "Cadence Client").await;
    let pending_client = create_client(&app, &token, "Pending Restore Client").await;
    let (workflow_id, definition) =
        workflow_from_template(&app, &token, "Backup verification cadence").await;
    let default_inputs = json!({});
    let slot = Utc.with_ymd_and_hms(2030, 2, 1, 8, 0, 0).unwrap();

    // Default cadence is every four periods: period 1 is due, 2-4 are not,
    // and period 5 is due again once period 1's restore passed.
    let run1 = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        client,
        slot,
        default_inputs.clone(),
    )
    .await;
    let p1 = open_period(
        &app,
        org_id,
        user_id,
        run1,
        client,
        default_inputs.clone(),
        "2026-11-01",
        "2099-01-01T00:00:00Z",
    )
    .await;
    assert_eq!(p1["restoreDue"], json!(true));
    let p1_id = p1["periodId"].as_str().unwrap().to_string();

    let response = record_result(
        &app,
        org_id,
        user_id,
        run1,
        client,
        default_inputs.clone(),
        json!({
            "kind": "verification",
            "result": "pass",
            "notes": "Verified",
            "evidence": "job-1",
            "periodId": p1_id,
        }),
    )
    .await;
    assert_eq!(response.status(), 200);

    // Opening period 2 while the due restore is unresolved carries the
    // restore requirement forward instead of skipping it.
    let run2 = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        client,
        slot + chrono::Duration::days(1),
        default_inputs.clone(),
    )
    .await;
    let p2 = open_period(
        &app,
        org_id,
        user_id,
        run2,
        client,
        default_inputs.clone(),
        "2026-11-02",
        "2099-01-02T00:00:00Z",
    )
    .await;
    assert_eq!(
        p2["restoreDue"],
        json!(true),
        "an unresolved due restore cannot be skipped"
    );

    // Complete the restore on period 1; period 2's already-opened row stays
    // due, so complete it too before checking the cadence skip.
    for (run_id, period_id) in [
        (run1, p1_id.as_str()),
        (run2, p2["periodId"].as_str().unwrap()),
    ] {
        let response = record_result(
            &app,
            org_id,
            user_id,
            run_id,
            client,
            default_inputs.clone(),
            json!({
                "kind": "restore",
                "result": "pass",
                "notes": "Restore verified",
                "evidence": "restore-proof",
                "periodId": period_id,
            }),
        )
        .await;
        assert_eq!(response.status(), 200);
    }

    for (index, expected_due) in [(3u32, false), (4, false), (5, true), (6, false)] {
        let run = seed_run(
            &state,
            org_id,
            user_id,
            workflow_id,
            &definition,
            client,
            slot + chrono::Duration::days(index as i64),
            default_inputs.clone(),
        )
        .await;
        let opened = open_period(
            &app,
            org_id,
            user_id,
            run,
            client,
            default_inputs.clone(),
            &format!("2026-11-{index:02}"),
            &format!("2099-11-{index:02}T00:00:00Z"),
        )
        .await;
        assert_eq!(
            opened["restoreDue"],
            json!(expected_due),
            "period {index} restore cadence"
        );
        if expected_due {
            // Restore failed opens one restore_failed follow-up, idempotent
            // across repeats, and a later pass resolves it.
            let period_id = opened["periodId"].as_str().unwrap().to_string();
            let fail = record_result(
                &app,
                org_id,
                user_id,
                run,
                client,
                default_inputs.clone(),
                json!({
                    "kind": "restore",
                    "result": "fail",
                    "notes": "Restore failed on mailbox database",
                    "evidence": "restore-error-log",
                    "periodId": period_id,
                }),
            )
            .await;
            assert_eq!(fail.status(), 200);
            let failed = body_json(fail).await;
            let followup = failed["output"]["followUpId"].clone();
            let ticket = failed["output"]["ticketId"].clone();
            assert!(followup.is_string());
            assert!(ticket.is_string());
            let repeat = record_result(
                &app,
                org_id,
                user_id,
                run,
                client,
                default_inputs.clone(),
                json!({
                    "kind": "restore",
                    "result": "fail",
                    "notes": "Repeat report of the same failed restore",
                    "evidence": "restore-error-log",
                    "periodId": period_id,
                }),
            )
            .await;
            assert_eq!(repeat.status(), 200);
            let repeated = body_json(repeat).await;
            assert_eq!(repeated["output"]["followUpId"], followup);
            assert_eq!(repeated["output"]["ticketId"], ticket);

            let response = record_result(
                &app,
                org_id,
                user_id,
                run,
                client,
                default_inputs.clone(),
                json!({
                    "kind": "restore",
                    "result": "pass",
                    "notes": "Restore retried and verified",
                    "evidence": "restore-proof-2",
                    "periodId": period_id,
                }),
            )
            .await;
            assert_eq!(response.status(), 200);
            let resolved = body_json(response).await;
            assert_eq!(resolved["output"]["resolvedFollowUps"], json!(1));
        }
    }

    // A configured every-2 cadence: period 1 due, restore pass, period 2 not
    // due, period 3 due.
    let configured = json!({ "restore_check_every_n": 2 });
    let run_a = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        pending_client,
        slot,
        configured.clone(),
    )
    .await;
    let a1 = open_period(
        &app,
        org_id,
        user_id,
        run_a,
        pending_client,
        configured.clone(),
        "2026-12-01",
        "2099-12-01T00:00:00Z",
    )
    .await;
    assert_eq!(a1["restoreDue"], json!(true));
    let response = record_result(
        &app,
        org_id,
        user_id,
        run_a,
        pending_client,
        configured.clone(),
        json!({
            "kind": "restore",
            "result": "pass",
            "notes": "Restore verified",
            "evidence": "restore-proof",
            "periodId": a1["periodId"],
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    for (key, due) in [("2026-12-02", false), ("2026-12-03", true)] {
        let run = seed_run(
            &state,
            org_id,
            user_id,
            workflow_id,
            &definition,
            pending_client,
            slot + chrono::Duration::days(1),
            configured.clone(),
        )
        .await;
        let opened = open_period(
            &app,
            org_id,
            user_id,
            run,
            pending_client,
            configured.clone(),
            key,
            "2099-12-03T00:00:00Z",
        )
        .await;
        assert_eq!(opened["restoreDue"], json!(due), "{key} cadence");
    }

    // Failure follow-up on a verification result: one ticket, repeat-safe,
    // visible in the queue and resolved by a later pass on the period.
    let fail_client = create_client(&app, &token, "Failure Client").await;
    let fail_run = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        fail_client,
        slot,
        default_inputs.clone(),
    )
    .await;
    let fail_period = open_period(
        &app,
        org_id,
        user_id,
        fail_run,
        fail_client,
        default_inputs.clone(),
        "2026-11-10",
        "2099-11-10T00:00:00Z",
    )
    .await;
    let fail_period_id = fail_period["periodId"].as_str().unwrap().to_string();
    let fail_body = json!({
        "kind": "verification",
        "result": "fail",
        "notes": "Backup job failed twice",
        "evidence": "https://backup.example.test/jobs/99",
        "periodId": fail_period_id,
    });
    let first = record_result(
        &app,
        org_id,
        user_id,
        fail_run,
        fail_client,
        default_inputs.clone(),
        fail_body.clone(),
    )
    .await;
    assert_eq!(first.status(), 200);
    let first = body_json(first).await;
    let followup_id = first["output"]["followUpId"].clone();
    let ticket_id = first["output"]["ticketId"].clone();
    assert!(
        followup_id.is_string(),
        "a verification fail opens a follow-up"
    );
    assert!(ticket_id.is_string(), "the follow-up links a real ticket");

    let repeat = record_result(
        &app,
        org_id,
        user_id,
        fail_run,
        fail_client,
        default_inputs.clone(),
        fail_body.clone(),
    )
    .await;
    assert_eq!(repeat.status(), 200);
    let repeated = body_json(repeat).await;
    assert_eq!(repeated["output"]["followUpId"], followup_id);
    assert_eq!(repeated["output"]["ticketId"], ticket_id);

    let history = client_history(&app, &token, fail_client).await;
    assert_eq!(history["open_followups"], json!(1));
    assert_eq!(
        history["followups"].as_array().map(Vec::len),
        Some(1),
        "dedupe leaves exactly one follow-up for the client/period/kind"
    );
    assert_eq!(
        history["followups"][0]["failure_kind"],
        json!("verification_failed")
    );
    assert_eq!(history["followups"][0]["status"], json!("open"));

    let queue_body = queue(&app, &token).await;
    let row = queue_body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["client_id"] == json!(fail_client.to_string()))
        .expect("failing client is in the queue");
    assert_eq!(row["state"], json!("failing"));

    // A later pass resolves the open follow-up instead of leaving it open.
    let pass = record_result(
        &app,
        org_id,
        user_id,
        fail_run,
        fail_client,
        default_inputs.clone(),
        json!({
            "kind": "verification",
            "result": "pass",
            "notes": "Backup reran successfully and was verified",
            "evidence": "https://backup.example.test/jobs/100",
            "periodId": fail_period_id,
        }),
    )
    .await;
    assert_eq!(pass.status(), 200);
    let pass = body_json(pass).await;
    assert_eq!(pass["output"]["resolvedFollowUps"], json!(1));
    let history = client_history(&app, &token, fail_client).await;
    assert_eq!(history["open_followups"], json!(0));
    assert_eq!(history["followups"][0]["status"], json!("resolved"));
    assert!(history["followups"][0]["resolved_at"].is_string());
    assert!(
        queue(&app, &token).await["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["client_id"] != json!(fail_client.to_string())),
        "resolved pass leaves the queue"
    );

    // Missed check: a past-due period without a result opens one `missed`
    // follow-up through the worker sweep, and a later pass resolves it.
    let missed_client = create_client(&app, &token, "Missed Client").await;
    let missed_run = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        missed_client,
        slot,
        default_inputs.clone(),
    )
    .await;
    let missed_period = open_period(
        &app,
        org_id,
        user_id,
        missed_run,
        missed_client,
        default_inputs.clone(),
        "2020-01-01",
        "2020-01-02T00:00:00Z",
    )
    .await;
    let missed_period_id = missed_period["periodId"].as_str().unwrap().to_string();
    let queue_body = queue(&app, &token).await;
    let overdue = queue_body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["client_id"] == json!(missed_client.to_string()))
        .expect("overdue client is in the queue");
    assert_eq!(overdue["state"], json!("overdue"));

    let now = Utc::now();
    let created = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let n = core_db::backup_verification::sweep_overdue_for_org(&mut tx, org_id, now, 100)
            .await
            .expect("sweep");
        tx.commit().await.expect("commit sweep");
        n
    };
    assert_eq!(created, 1, "one missed follow-up opens");
    let replay = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let n = core_db::backup_verification::sweep_overdue_for_org(&mut tx, org_id, now, 100)
            .await
            .expect("sweep replay");
        tx.commit().await.expect("commit sweep replay");
        n
    };
    assert_eq!(replay, 0, "a worker replay opens no duplicate follow-up");

    let history = client_history(&app, &token, missed_client).await;
    assert_eq!(history["followups"].as_array().map(Vec::len), Some(1));
    assert_eq!(history["followups"][0]["failure_kind"], json!("missed"));
    assert!(history["followups"][0]["ticket_id"].is_string());

    let missed_pass = record_result(
        &app,
        org_id,
        user_id,
        missed_run,
        missed_client,
        default_inputs.clone(),
        json!({
            "kind": "verification",
            "result": "pass",
            "notes": "Late check completed and verified",
            "evidence": "late-proof",
            "periodId": missed_period_id,
        }),
    )
    .await;
    assert_eq!(missed_pass.status(), 200);
    let missed_pass = body_json(missed_pass).await;
    assert_eq!(missed_pass["output"]["resolvedFollowUps"], json!(1));
    let history = client_history(&app, &token, missed_client).await;
    assert_eq!(history["followups"][0]["status"], json!("resolved"));
    // That period also required a restore; complete it so the later restore
    // miss sweep isolates the client under test.
    let missed_restore = record_result(
        &app,
        org_id,
        user_id,
        missed_run,
        missed_client,
        default_inputs.clone(),
        json!({
            "kind": "restore",
            "result": "pass",
            "notes": "Late restore verified",
            "evidence": "late-restore-proof",
            "periodId": missed_period_id,
        }),
    )
    .await;
    assert_eq!(missed_restore.status(), 200);

    // Restore miss: verification passed but the due restore is missing past
    // due; the sweep opens one restore_missed follow-up and a restore pass
    // resolves it.
    let restore_missed_client = create_client(&app, &token, "Restore Missed Client").await;
    let restore_run = seed_run(
        &state,
        org_id,
        user_id,
        workflow_id,
        &definition,
        restore_missed_client,
        slot,
        default_inputs.clone(),
    )
    .await;
    let restore_period = open_period(
        &app,
        org_id,
        user_id,
        restore_run,
        restore_missed_client,
        default_inputs.clone(),
        "2020-02-01",
        "2020-02-02T00:00:00Z",
    )
    .await;
    let restore_period_id = restore_period["periodId"].as_str().unwrap().to_string();
    let verify_pass = record_result(
        &app,
        org_id,
        user_id,
        restore_run,
        restore_missed_client,
        default_inputs.clone(),
        json!({
            "kind": "verification",
            "result": "pass",
            "notes": "Backups ran",
            "evidence": "job-7",
            "periodId": restore_period_id,
        }),
    )
    .await;
    assert_eq!(verify_pass.status(), 200);
    let created = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let n = core_db::backup_verification::sweep_overdue_for_org(&mut tx, org_id, now, 100)
            .await
            .expect("restore miss sweep");
        tx.commit().await.expect("commit");
        n
    };
    assert_eq!(created, 1);
    let history = client_history(&app, &token, restore_missed_client).await;
    assert_eq!(history["followups"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        history["followups"][0]["failure_kind"],
        json!("restore_missed")
    );
    let restore_pass = record_result(
        &app,
        org_id,
        user_id,
        restore_run,
        restore_missed_client,
        default_inputs.clone(),
        json!({
            "kind": "restore",
            "result": "pass",
            "notes": "Restore completed late",
            "evidence": "restore-late-proof",
            "periodId": restore_period_id,
        }),
    )
    .await;
    assert_eq!(restore_pass.status(), 200);
    let restore_pass = body_json(restore_pass).await;
    assert_eq!(restore_pass["output"]["resolvedFollowUps"], json!(1));

    // Verify the ticket count for the failure client's single follow-up is 1
    // (a duplicate would create a second ticket).
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let followups: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM workflow_followups
          WHERE org_id = $1 AND client_id = $2 AND period_key = $3",
        org_id,
        fail_client,
        "2026-11-10"
    )
    .fetch_one(&mut *tx)
    .await
    .expect("followup count")
    .unwrap_or(0);
    tx.commit().await.expect("commit");
    assert_eq!(followups, 1);
}

#[tokio::test]
async fn restricted_client_is_hidden_from_history_and_team_queue() {
    let (state, app) = boot().await;
    let (token, org_id, owner_id) = fresh_org(&app, "backup-restricted").await;
    let open_client = create_client(&app, &token, "Open Backup Client").await;
    let restricted_client = create_client(&app, &token, "Restricted Backup Client").await;
    let other_user_id = Uuid::now_v7();

    // Restrict the client to someone else; create an active period that would
    // appear in the queue as failing.
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        sqlx::query!(
            "UPDATE clients SET restricted_to = $1::jsonb WHERE org_id = $2 AND id = $3",
            json!([other_user_id]),
            org_id,
            restricted_client
        )
        .execute(&mut *tx)
        .await
        .expect("restrict client");
        tx.commit().await.expect("commit restrict");
    }

    let (workflow_id, definition) =
        workflow_from_template(&app, &token, "Backup verification restricted").await;
    let slot = Utc.with_ymd_and_hms(2030, 3, 1, 8, 0, 0).unwrap();
    for (client, period_key) in [
        (open_client, "2026-11-01"),
        (restricted_client, "2026-11-01"),
    ] {
        let run_id = seed_run(
            &state,
            org_id,
            owner_id,
            workflow_id,
            &definition,
            client,
            slot,
            json!({}),
        )
        .await;
        let opened = open_period(
            &app,
            org_id,
            owner_id,
            run_id,
            client,
            json!({}),
            period_key,
            "2099-01-01T00:00:00Z",
        )
        .await;
        let response = record_result(
            &app,
            org_id,
            owner_id,
            run_id,
            client,
            json!({}),
            json!({
                "kind": "verification",
                "result": "fail",
                "notes": "Failed on purpose for visibility test",
                "evidence": "visibility-proof",
                "periodId": opened["periodId"],
            }),
        )
        .await;
        assert_eq!(response.status(), 200);
    }

    // Owner sees both clients.
    let owner_queue = queue(&app, &token).await;
    assert_eq!(owner_queue["rows"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        client_history(&app, &token, restricted_client).await["client_name"],
        json!("Restricted Backup Client")
    );

    // A technician holds clients:view but not the restricted client, so the
    // history answers 404 while the open client still resolves.
    let (_, tech_email, tech_password) =
        add_user_with_role(&state, org_id, Some("technician"), None, "tech").await;
    let tech_token = login(&app, &tech_email, &tech_password).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/backup-verification/clients/{restricted_client}"),
        Some(&tech_token),
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        404,
        "restricted client history is hidden"
    );
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/backup-verification/clients/{open_client}"),
        Some(&tech_token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);

    // A custom role with admin:view + clients:view but not owner/admin can
    // read the queue; restricted clients are filtered out of it.
    let viewer_role_id = Uuid::now_v7();
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        sqlx::query!(
            "INSERT INTO roles (id, org_id, name, builtin, permissions, is_system)
             VALUES ($1, $2, 'Backup Queue Viewer', NULL, $3, false)",
            viewer_role_id,
            org_id,
            json!([
                {"matrix": {"module": "admin", "action": "view"}},
                {"matrix": {"module": "clients", "action": "view"}},
            ])
        )
        .execute(&mut *tx)
        .await
        .expect("custom role");
        tx.commit().await.expect("commit role");
    }
    let (_, viewer_email, viewer_password) =
        add_user_with_role(&state, org_id, None, Some(viewer_role_id), "queue-viewer").await;
    let viewer_token = login(&app, &viewer_email, &viewer_password).await;
    let viewer_queue = queue(&app, &viewer_token).await;
    let clients: Vec<&str> = viewer_queue["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["client_id"].as_str().unwrap())
        .collect();
    assert!(
        clients.contains(&open_client.to_string().as_str()),
        "visible client stays in the queue"
    );
    assert!(
        !clients.contains(&restricted_client.to_string().as_str()),
        "restricted client is filtered from the queue"
    );
}
