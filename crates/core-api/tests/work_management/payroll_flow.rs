//! Payroll export foundation HTTP flow (issue #526).
//!
//! Drives the real router against Postgres: providers, sealed write-only
//! connections, worker/pay-code mappings and health, read-only period preview
//! with excluded counts, the idempotent run ledger (create, idempotent replay,
//! key reuse refusal), held runs with itemised refusals, retry as a new
//! immutable run, API submission with a stub provider and idempotent
//! resubmit, authenticated artifact download with hash + audit/event rows,
//! permission gating, cross-org refusals and fail-closed corrupted
//! credentials.

use crate::common::{body_json, register_org, send, send_headers, test_state, test_state_with};
use axum::extract::ConnectInfo;
use axum::Router;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use serde_json::json;
use std::net::SocketAddr;
use tower::ServiceExt;
use uuid::Uuid;

async fn me_org_and_user(app: &Router, token: &str) -> (Uuid, Uuid) {
    let response = send(
        app,
        axum::http::Method::GET,
        "/api/v1/me",
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "me");
    let body = body_json(response).await;
    (
        Uuid::parse_str(body["org_id"].as_str().expect("org_id")).expect("org uuid"),
        Uuid::parse_str(body["user_id"].as_str().expect("user_id")).expect("user uuid"),
    )
}

async fn default_board(app: &Router, token: &str) -> String {
    let response = send(
        app,
        axum::http::Method::GET,
        "/api/v1/boards",
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "boards");
    let boards = body_json(response).await;
    boards
        .as_array()
        .expect("boards array")
        .iter()
        .find(|b| b["is_default"] == true)
        .expect("default board")["id"]
        .as_str()
        .expect("board id")
        .to_string()
}

async fn create_ticket(app: &Router, token: &str) -> Uuid {
    let board_id = default_board(app, token).await;
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/v1/tickets",
        Some(token),
        Some(json!({
            "board_id": board_id,
            "title": "Payroll fixture ticket",
            "priority": "p3",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "create ticket");
    let ticket = body_json(response).await;
    Uuid::parse_str(ticket["id"].as_str().expect("ticket id")).expect("ticket uuid")
}

#[allow(clippy::too_many_arguments)]
async fn insert_entry(
    state: &AppState,
    org_id: Uuid,
    ticket_id: Uuid,
    user_id: Uuid,
    started_at: chrono::DateTime<Utc>,
    minutes: i64,
    billable: bool,
    work_type: Option<&str>,
    approval_status: &str,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO time_entries
             (id, org_id, ticket_id, user_id, started_at, ended_at, minutes, billable,
              notes, work_type, approval_status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        id,
        org_id,
        ticket_id,
        user_id,
        started_at,
        started_at + Duration::minutes(minutes),
        minutes as i32,
        billable,
        "payroll test entry",
        work_type,
        approval_status,
    )
    .execute(&state.pool)
    .await
    .expect("insert time entry");
    id
}

async fn count_audit(state: &AppState, org_id: Uuid, action: &str) -> i64 {
    sqlx::query_scalar!(
        "SELECT count(*) FROM audit_events WHERE org_id = $1 AND action = $2",
        org_id,
        action,
    )
    .fetch_one(&state.pool)
    .await
    .expect("audit count")
    .unwrap_or(0)
}

async fn count_event(state: &AppState, org_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar!(
        "SELECT count(*) FROM outbox_events WHERE org_id = $1 AND event_type = $2",
        org_id,
        event_type,
    )
    .fetch_one(&state.pool)
    .await
    .expect("event count")
    .unwrap_or(0)
}

async fn invite_with_role(app: &Router, owner: &str, role: &str) -> String {
    let email = format!("{role}-{}@test.local", Uuid::now_v7().simple());
    let invite = body_json(
        send(
            app,
            axum::http::Method::POST,
            "/api/v1/org/users",
            Some(owner),
            Some(json!({
                "email": email,
                "display_name": role,
                "role": role,
            })),
        )
        .await,
    )
    .await;
    let setup_token = invite["invite"]["setup_token"]
        .as_str()
        .expect("setup token")
        .to_string();
    let accept = send(
        app,
        axum::http::Method::POST,
        "/api/v1/org/users/accept-invite",
        None,
        Some(json!({
            "token": setup_token,
            "password": "another-correct-horse",
        })),
    )
    .await;
    assert_eq!(accept.status(), 200, "accept invite");
    body_json(accept).await["access_token"]
        .as_str()
        .expect("access token")
        .to_string()
}

async fn invite_with_role_and_id(app: &Router, owner: &str, role: &str) -> (String, Uuid) {
    let token = invite_with_role(app, owner, role).await;
    let (_, user_id) = me_org_and_user(app, &token).await;
    (token, user_id)
}

/// Sends a request carrying a client-certificate fingerprint from the
/// loopback peer the middleware trusts (oneshot requests need ConnectInfo
/// inserted explicitly so the cert branch can see a trusted proxy).
async fn send_cert(
    app: &Router,
    method: axum::http::Method,
    uri: &str,
    fingerprint: &str,
    body: Option<serde_json::Value>,
) -> axum::response::Response {
    let builder = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("x-marula-client-cert", fingerprint);
    let mut request = match body {
        Some(value) => builder
            .header("content-type", "application/json")
            .body(axum::body::Body::from(value.to_string()))
            .unwrap(),
        None => builder.body(axum::body::Body::empty()).unwrap(),
    };
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 41000))));
    app.clone().oneshot(request).await.unwrap()
}

async fn create_stub_connection(app: &Router, owner: &str, settings: serde_json::Value) -> String {
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(owner),
        Some(json!({
            "provider_key": "stub_api",
            "label": "Stub API",
            "base_url": "http://stub.invalid",
            "settings": settings,
            "secrets": { "api_key": "sk-test-secret-value" },
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "create stub connection");
    body_json(response).await["id"]
        .as_str()
        .expect("stub connection id")
        .to_string()
}

async fn put_basic_stub_mappings(app: &Router, owner: &str, conn_id: &str, user_id: Uuid) {
    let worker = send(
        app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{user_id}"),
        Some(owner),
        Some(json!({ "provider_worker_id": "STUB-EMP-1" })),
    )
    .await;
    assert_eq!(worker.status(), 200, "worker mapping");
    let code = send(
        app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/remote"),
        Some(owner),
        Some(json!({ "provider_pay_code": "STUB-REMOTE" })),
    )
    .await;
    assert_eq!(code.status(), 200, "pay-code mapping");
}

#[tokio::test]
async fn payroll_export_foundation_end_to_end() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    let slug = format!("payroll-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);

    // --- providers ---------------------------------------------------------
    let providers = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/providers",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let keys: Vec<&str> = providers["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .map(|p| p["key"].as_str().expect("provider key"))
        .collect();
    assert!(keys.contains(&"generic_csv"), "generic csv provider ships");
    assert!(
        keys.contains(&"stub_api"),
        "dev build exposes the stub provider"
    );

    // --- file connection + mappings ---------------------------------------
    let create_conn = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "generic_csv",
            "label": "Generic CSV",
            "base_url": "https://payroll.example.test",
            "settings": { "include_notes": true },
        })),
    )
    .await;
    assert_eq!(create_conn.status(), 200, "create csv connection");
    let csv_conn = body_json(create_conn).await;
    let csv_conn_id = csv_conn["id"].as_str().expect("conn id").to_string();
    assert_eq!(csv_conn["provider_key"], json!("generic_csv"));
    assert_eq!(csv_conn["secrets_set"], json!([]));
    assert_eq!(csv_conn["secrets_unreadable"], json!(false));
    assert_eq!(csv_conn["mapping_version"], json!(0));

    // Duplicate connection per provider is a typed 409.
    let dup = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({ "provider_key": "generic_csv", "label": "Another" })),
    )
    .await;
    assert_eq!(dup.status(), 409, "duplicate connection refused");

    let put_worker = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{csv_conn_id}/worker-mappings/{owner_user_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "EMP-1", "provider_display_name": "Owner" })),
    )
    .await;
    assert_eq!(put_worker.status(), 200, "put worker mapping");
    let worker_mapping = body_json(put_worker).await;
    assert_eq!(worker_mapping["mapping_version"], json!(1));

    let put_code = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{csv_conn_id}/pay-code-mappings/remote"),
        Some(&owner),
        Some(json!({ "provider_pay_code": "PAY-REMOTE", "provider_label": "Remote work" })),
    )
    .await;
    assert_eq!(put_code.status(), 200, "put pay-code mapping");
    let code_mapping = body_json(put_code).await;
    assert_eq!(code_mapping["mapping_version"], json!(2));

    // --- preview with approved + excluded entries -------------------------
    let _approved_one = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        60,
        true,
        Some("remote"),
        "approved",
    )
    .await;
    let _approved_two = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started + Duration::minutes(5),
        30,
        true,
        Some("remote"),
        "approved",
    )
    .await;
    let _draft = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started + Duration::minutes(10),
        15,
        true,
        Some("remote"),
        "draft",
    )
    .await;
    let _submitted = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started + Duration::minutes(15),
        10,
        true,
        Some("remote"),
        "submitted",
    )
    .await;
    let _rejected = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started + Duration::minutes(20),
        20,
        true,
        Some("remote"),
        "rejected",
    )
    .await;

    let preview_url = format!(
        "/api/v1/org/payroll/preview?connection_id={csv_conn_id}&period_from={period_from}&period_to={period_to}"
    );
    let preview_resp = send(
        &app,
        axum::http::Method::GET,
        &preview_url,
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(preview_resp.status(), 200, "preview");
    let preview = body_json(preview_resp).await;
    assert_eq!(preview["dataset"]["total_minutes"], json!(90));
    assert_eq!(preview["dataset"]["total_entries"], json!(2));
    assert_eq!(
        preview["dataset"]["excluded_counts"]["draft"]["entries"],
        json!(1)
    );
    assert_eq!(
        preview["dataset"]["excluded_counts"]["draft"]["minutes"],
        json!(15)
    );
    assert_eq!(
        preview["dataset"]["excluded_counts"]["submitted"]["entries"],
        json!(1)
    );
    assert_eq!(
        preview["dataset"]["excluded_counts"]["submitted"]["minutes"],
        json!(10)
    );
    assert_eq!(
        preview["dataset"]["excluded_counts"]["rejected"]["entries"],
        json!(1)
    );
    assert_eq!(
        preview["dataset"]["excluded_counts"]["rejected"]["minutes"],
        json!(20)
    );
    assert_eq!(preview["dataset"]["timezone"], json!("UTC"));
    assert_eq!(preview["unmapped"]["unmapped_workers"], json!([]));
    assert_eq!(preview["unmapped"]["unmapped_pay_codes"], json!([]));
    assert_eq!(preview["dataset"]["worker_totals"][0]["minutes"], json!(90));

    // --- create run (file artifact), idempotent replay, key reuse ---------
    let create_body = json!({
        "connection_id": csv_conn_id,
        "period_from": period_from,
        "period_to": period_to,
        "idempotency_key": Uuid::now_v7().to_string(),
    });
    let run_resp = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/runs",
        Some(&owner),
        Some(create_body.clone()),
    )
    .await;
    assert_eq!(run_resp.status(), 200, "create run");
    let run_one = body_json(run_resp).await;
    let run_one_id = run_one["id"].as_str().expect("run id").to_string();
    assert_eq!(run_one["status"], json!("ready"));
    assert_eq!(run_one["run_version"], json!(1));
    assert_eq!(run_one["total_minutes"], json!(90));
    assert_eq!(run_one["total_entries"], json!(2));
    assert_eq!(run_one["has_artifact"], json!(true));
    assert_eq!(run_one["dataset"]["period_from"], json!(period_from));
    assert_eq!(run_one["dataset"]["period_to"], json!(period_to));
    let hash_one = run_one["content_hash"]
        .as_str()
        .expect("content hash")
        .to_string();
    assert_eq!(hash_one.len(), 64);
    assert!(run_one["mutation"]["seq"].is_i64());

    // Replay with the same key + same body returns the SAME run.
    let replay = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/runs",
        Some(&owner),
        Some(create_body.clone()),
    )
    .await;
    assert_eq!(replay.status(), 200, "replay create");
    let replay_body = body_json(replay).await;
    assert_eq!(replay_body["id"], json!(run_one_id));
    assert_eq!(replay_body["content_hash"], json!(hash_one));

    // Same key, different body is a typed 409, and no second run exists.
    let mut changed = create_body.clone();
    changed["period_to"] = json!((today + Duration::days(2)).to_string());
    let reused = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/runs",
        Some(&owner),
        Some(changed),
    )
    .await;
    assert_eq!(reused.status(), 409, "idempotency key reuse");
    let list_after = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(
        list_after["total"],
        json!(1),
        "double-click created one run"
    );

    // File-only provider refuses API submit.
    let submit_file = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{run_one_id}/submit"),
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(submit_file.status(), 409, "file provider has no API submit");

    // --- authenticated artifact download + hash + audit/event -------------
    let download = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/org/payroll/runs/{run_one_id}/artifact"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(download.status(), 200, "download artifact");
    assert_eq!(
        download
            .headers()
            .get("x-content-sha256")
            .and_then(|v| v.to_str().ok()),
        Some(hash_one.as_str())
    );
    let content_type = download
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        content_type.starts_with("text/csv"),
        "csv content type: {content_type}"
    );
    let bytes = axum::body::to_bytes(download.into_body(), 1024 * 1024)
        .await
        .expect("artifact bytes");
    let csv = String::from_utf8(bytes.to_vec()).expect("utf8 csv");
    assert!(csv.starts_with("worker_id,worker_name,worker_email,provider_worker_id,"));
    assert!(csv.contains("EMP-1"));
    assert!(csv.contains("PAY-REMOTE"));
    assert_eq!(csv.lines().count(), 3, "header + two approved entries");
    assert_eq!(
        core_payroll::artifact_sha256(&bytes),
        hash_one,
        "artifact bytes hash to the recorded content_hash"
    );
    // Downloading again yields the same deterministic bytes.
    let download_two = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/org/payroll/runs/{run_one_id}/artifact"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(download_two.status(), 200);
    let bytes_two = axum::body::to_bytes(download_two.into_body(), 1024 * 1024)
        .await
        .expect("artifact bytes");
    assert_eq!(bytes, bytes_two, "deterministic artifact bytes");
    assert_eq!(
        count_audit(&state, org_id, "payroll.export_downloaded").await,
        2
    );
    assert_eq!(
        count_event(&state, org_id, "payroll.export_downloaded").await,
        2
    );
    assert!(count_audit(&state, org_id, "payroll.export_created").await >= 1);
    assert_eq!(
        count_event(&state, org_id, "payroll.export_created").await,
        1
    );
    assert_eq!(
        count_audit(&state, org_id, "payroll.mapping_updated").await,
        2
    );
    assert_eq!(
        count_event(&state, org_id, "payroll.mapping_changed").await,
        2
    );

    // --- stub API connection: held refusal, retry as new run, submit ------
    let stub_conn = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/connections",
            Some(&owner),
            Some(json!({
                "provider_key": "stub_api",
                "label": "Stub API",
                "base_url": "http://stub.invalid",
                "secrets": { "api_key": "sk-test-secret-value" },
            })),
        )
        .await,
    )
    .await;
    let stub_conn_id = stub_conn["id"].as_str().expect("stub conn id").to_string();
    assert_eq!(stub_conn["secrets_set"], json!(["api_key"]));
    assert!(
        !stub_conn.to_string().contains("sk-test-secret-value"),
        "credential value must never be returned"
    );

    // Connection test passes with the stored credential.
    let test_conn = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/connections/{stub_conn_id}/test"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(test_conn.status(), 200, "test connection");
    let tested = body_json(test_conn).await;
    assert_eq!(tested["ok"], json!(true));
    assert_eq!(tested["status"], json!("connected"));

    // No mappings on the stub connection -> held with itemised refusal.
    let held = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": stub_conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let held_id = held["id"].as_str().expect("held run id").to_string();
    assert_eq!(held["status"], json!("held"));
    assert_eq!(held["error_code"], json!("mapping_incomplete"));
    assert_eq!(held["has_artifact"], json!(false));
    let refusal = &held["refusal"];
    assert_eq!(refusal["unmapped_workers"].as_array().unwrap().len(), 1);
    assert_eq!(
        refusal["unmapped_workers"][0]["user_id"],
        json!(owner_user_id.to_string())
    );
    assert_eq!(refusal["unmapped_workers"][0]["minutes"], json!(90));
    assert_eq!(refusal["unmapped_pay_codes"].as_array().unwrap().len(), 1);
    assert_eq!(
        refusal["unmapped_pay_codes"][0]["source_key"],
        json!("remote")
    );
    // Submitting a held run is refused, and there is no artifact to download.
    assert_eq!(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{held_id}/submit"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await
        .status(),
        409
    );
    assert_eq!(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{held_id}/artifact"),
            Some(&owner),
            None,
        )
        .await
        .status(),
        404
    );

    // Add mappings on the stub connection, then retry HELD -> new ready run.
    for (path, body) in [
        (
            format!(
                "/api/v1/org/payroll/connections/{stub_conn_id}/worker-mappings/{owner_user_id}"
            ),
            json!({ "provider_worker_id": "STUB-EMP-1" }),
        ),
        (
            format!("/api/v1/org/payroll/connections/{stub_conn_id}/pay-code-mappings/remote"),
            json!({ "provider_pay_code": "STUB-REMOTE" }),
        ),
    ] {
        let resp = send(
            &app,
            axum::http::Method::PUT,
            &path,
            Some(&owner),
            Some(body),
        )
        .await;
        assert_eq!(resp.status(), 200, "stub mapping put");
    }
    // Health no longer lists them as unmapped.
    let health = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/connections/{stub_conn_id}/mappings/health"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(health["unmapped_workers"], json!([]));
    let unmapped_codes: Vec<String> = health["unmapped_pay_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["key"].as_str().unwrap().to_string())
        .collect();
    assert!(!unmapped_codes.contains(&"remote".to_string()));

    let retried = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{held_id}/retry"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await,
    )
    .await;
    let retried_id = retried["id"].as_str().expect("retried run id").to_string();
    assert_eq!(retried["status"], json!("ready"));
    assert_eq!(retried["run_version"], json!(2));
    assert_eq!(retried["retry_of_run_id"], json!(held_id));
    assert_eq!(retried["previous_run_id"], json!(held_id));
    assert_eq!(retried["has_artifact"], json!(true));
    assert_eq!(retried["diff"]["changed_entries"], json!(0));
    assert_eq!(retried["diff"]["minutes_delta"], json!(0));
    // The held run is immutable: still held, still itemised.
    let held_again = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{held_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(held_again["status"], json!("held"));
    assert_eq!(
        held_again["refusal"]["unmapped_workers"][0]["minutes"],
        json!(90)
    );

    // Submit the ready API run -> succeeded with a provider reference.
    let submit_one = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{retried_id}/submit"),
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(submit_one.status(), 200, "submit run");
    let submitted = body_json(submit_one).await;
    assert_eq!(submitted["status"], json!("succeeded"));
    let reference = submitted["provider_reference"]
        .as_str()
        .expect("provider reference")
        .to_string();
    assert!(
        reference.starts_with("stub-"),
        "stub reference: {reference}"
    );
    assert_eq!(submitted["content_hash"], retried["content_hash"]);

    // A second submit with a fresh key never double-submits a succeeded run.
    let submit_two = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{retried_id}/submit"),
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(submit_two.status(), 200, "resubmit is a no-op");
    let submitted_again = body_json(submit_two).await;
    assert_eq!(submitted_again["status"], json!("succeeded"));
    assert_eq!(submitted_again["provider_reference"], json!(reference));
    assert!(count_event(&state, org_id, "payroll.export_state_changed").await >= 1);

    // --- re-export creates a new version and shows what changed -----------
    let _new_entry = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started + Duration::minutes(30),
        15,
        true,
        Some("remote"),
        "approved",
    )
    .await;
    let reexport = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": csv_conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let reexport_id = reexport["id"].as_str().expect("reexport id").to_string();
    assert_eq!(reexport["status"], json!("ready"));
    assert_eq!(reexport["run_version"], json!(2));
    assert_eq!(reexport["previous_run_id"], json!(run_one_id));
    assert_eq!(reexport["total_minutes"], json!(105));
    assert_eq!(reexport["diff"]["added_entries"], json!(1));
    assert_eq!(reexport["diff"]["minutes_delta"], json!(15));
    assert_eq!(reexport["diff"]["before_total_minutes"], json!(90));
    assert_eq!(reexport["diff"]["after_total_minutes"], json!(105));
    assert_ne!(reexport["content_hash"], json!(hash_one));
    // The sent run is untouched — immutable history.
    let run_one_again = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{run_one_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(run_one_again["total_minutes"], json!(90));
    assert_eq!(run_one_again["content_hash"], json!(hash_one));
    assert_eq!(
        run_one_again["dataset"]["entries"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // History is paged and filterable.
    let ready_page = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/runs?status=ready&limit=1&offset=0",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    // Ready: the original file run and the re-export. The retried run moved
    // to succeeded, the refused run stayed held.
    assert_eq!(ready_page["total"], json!(2));
    assert_eq!(ready_page["runs"].as_array().unwrap().len(), 1);
    assert_eq!(ready_page["limit"], json!(1));
    let held_page = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/runs?status=held",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(held_page["total"], json!(1));
    assert_eq!(held_page["runs"][0]["id"], json!(held_id));
    let bad_filter = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/org/payroll/runs?status=bogus",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(bad_filter.status(), 422, "invalid status filter refused");

    // --- permissions ------------------------------------------------------
    let technician = invite_with_role(&app, &owner, "technician").await;
    for (method, url) in [
        (
            axum::http::Method::GET,
            "/api/v1/org/payroll/providers".to_string(),
        ),
        (
            axum::http::Method::GET,
            "/api/v1/org/payroll/connections".to_string(),
        ),
        (
            axum::http::Method::GET,
            "/api/v1/org/payroll/runs".to_string(),
        ),
        (axum::http::Method::GET, preview_url.clone()),
        (
            axum::http::Method::GET,
            format!("/api/v1/org/payroll/runs/{run_one_id}/artifact"),
        ),
    ] {
        let resp = send(&app, method, &url, Some(&technician), None).await;
        assert_eq!(resp.status(), 403, "technician must be refused {url}");
    }

    // --- cross-org refusal ------------------------------------------------
    let slug_b = format!("payroll-b-{}", Uuid::now_v7().simple());
    let owner_b = register_org(&app, "Other Co", &slug_b).await["access_token"]
        .as_str()
        .expect("token b")
        .to_string();
    for url in [
        format!("/api/v1/org/payroll/runs/{run_one_id}"),
        format!("/api/v1/org/payroll/runs/{run_one_id}/artifact"),
        format!(
            "/api/v1/org/payroll/preview?connection_id={csv_conn_id}&period_from={period_from}&period_to={period_to}"
        ),
    ] {
        let resp = send(&app, axum::http::Method::GET, &url, Some(&owner_b), None).await;
        assert_eq!(resp.status(), 404, "cross-org read refused: {url}");
    }
    let cross_mapping = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{csv_conn_id}/worker-mappings/{owner_user_id}"),
        Some(&owner_b),
        Some(json!({ "provider_worker_id": "HIJACK" })),
    )
    .await;
    assert_eq!(cross_mapping.status(), 404, "cross-org write refused");

    // --- connection with history cannot be deleted ------------------------
    let delete_used = send(
        &app,
        axum::http::Method::DELETE,
        &format!("/api/v1/org/payroll/connections/{csv_conn_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        delete_used.status(),
        409,
        "history-bearing connection protected"
    );

    // --- re-key / malformed sealed credential fails closed ----------------
    // Corrupt the sealed document on the stub connection: listing must not
    // leak a value and mark it unreadable; test must refuse typed.
    sqlx::query!(
        "UPDATE payroll_provider_connections SET sealed_secrets = $3 WHERE org_id = $1 AND id = $2",
        org_id,
        Uuid::parse_str(&stub_conn_id).unwrap(),
        &[0_u8, 1, 2, 3, 4, 5, 6, 7][..],
    )
    .execute(&state.pool)
    .await
    .expect("corrupt sealed secret");
    let connections = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/connections",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let stub_view = connections
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == json!(stub_conn_id))
        .expect("stub connection listed");
    assert_eq!(stub_view["secrets_set"], json!([]));
    assert_eq!(stub_view["secrets_unreadable"], json!(true));
    let test_corrupt = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/connections/{stub_conn_id}/test"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        test_corrupt.status(),
        409,
        "unreadable credential fails closed"
    );
    // Replacing the credential repairs the connection.
    let repair = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{stub_conn_id}"),
        Some(&owner),
        Some(json!({ "secrets": { "api_key": "new-secret-value" } })),
    )
    .await;
    assert_eq!(repair.status(), 200, "replace credential");
    let repaired = body_json(repair).await;
    assert_eq!(repaired["secrets_set"], json!(["api_key"]));
    assert_eq!(repaired["secrets_unreadable"], json!(false));
    assert!(!repaired.to_string().contains("new-secret-value"));
    let _ = reexport_id;
}

#[tokio::test]
async fn payroll_api_key_scope_cannot_reach_payroll() {
    // The closed API-key scope vocabulary carries no payroll scope, and the
    // machine path gate refuses a payroll route for an ordinary ticket key.
    assert!(
        core_api::api_scopes::names().all(|name| !name.starts_with("payroll")),
        "API-key scope catalog must not carry a payroll scope by default"
    );
    let (state, app) = test_state().await;
    let slug = format!("payroll-key-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Key Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let _ = state;
    let resp = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/org/payroll/providers",
        Some(&owner),
        None,
    )
    .await;
    // Human owner with the default preset reaches it.
    assert_eq!(resp.status(), 200);

    // A mintable API key (tickets:read) authenticates against the API but
    // cannot reach any payroll route: the path gate refuses it before a
    // handler runs.
    let key_resp = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/api-keys",
        Some(&owner),
        Some(json!({
            "name": format!("payroll-key-{}", Uuid::now_v7().simple()),
            "scopes": ["tickets:read"],
        })),
    )
    .await;
    assert_eq!(key_resp.status(), 201, "create api key");
    let raw_key = body_json(key_resp).await["raw_key"]
        .as_str()
        .expect("raw key")
        .to_string();
    let key_call = send_headers(
        &app,
        axum::http::Method::GET,
        "/api/v1/org/payroll/providers",
        &[("x-api-key", raw_key.clone())],
        None,
    )
    .await;
    assert_eq!(
        key_call.status(),
        401,
        "an API key must not reach payroll exports"
    );
    // The key is still valid for the surface its scope covers.
    let tickets_call = send_headers(
        &app,
        axum::http::Method::GET,
        "/api/v1/tickets?limit=1",
        &[("x-api-key", raw_key.clone())],
        None,
    )
    .await;
    assert_eq!(tickets_call.status(), 200, "the key itself works");
    // Unit-level: both policy keys parse to their permissions, but no
    // mintable API-key scope grants them.
    assert_eq!(
        core_api::routes::service_accounts::permission_from_key("payroll:read"),
        Some(core_domain::policy::Permission::ViewPayrollExports)
    );
    assert_eq!(
        core_api::routes::service_accounts::permission_from_key("payroll:manage"),
        Some(core_domain::policy::Permission::ManagePayrollExports)
    );
}

#[tokio::test]
async fn payroll_uncertain_submission_stays_submitted_and_resends_same_run() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    let slug = format!("payroll-uncertain-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Uncertain Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        60,
        true,
        Some("remote"),
        "approved",
    )
    .await;

    let conn_id =
        create_stub_connection(&app, &owner, json!({ "fixture_mode": "fail_network" })).await;
    put_basic_stub_mappings(&app, &owner, &conn_id, owner_user_id).await;
    let run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let run_id = run["id"].as_str().expect("run id").to_string();
    let run_version = run["mutation"]["version"]
        .as_i64()
        .expect("run mutation version");
    assert_eq!(run["status"], json!("ready"));

    let submit_url = format!("/api/v1/org/payroll/runs/{run_id}/submit");
    let request_key = Uuid::now_v7().to_string();

    // A stale version is rejected in phase 1 before the provider call, so the
    // run stays ready and no export attempt starts.
    let stale = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({
            "idempotency_key": Uuid::now_v7().to_string(),
            "version": 0,
        })),
    )
    .await;
    assert_eq!(stale.status(), 409, "stale version rejected before submit");
    let still_ready = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{run_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(still_ready["status"], json!("ready"));
    assert_eq!(still_ready["error_code"], json!(null));

    // Network timeout: acceptance unknown -> 503, run stays submitted with
    // the error recorded, no provider reference, and the request key is not
    // burned by a stored response.
    let first = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": request_key, "version": run_version })),
    )
    .await;
    assert_eq!(first.status(), 503, "unknown acceptance is 503");
    let after_network = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{run_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(after_network["status"], json!("submitted"));
    assert_eq!(after_network["error_code"], json!("network_failed"));
    assert_eq!(after_network["provider_reference"], json!(null));
    assert!(count_audit(&state, org_id, "payroll.export_submission_uncertain").await >= 1);

    // The same key resends the same run under the same provider idempotency
    // key (the run id) instead of conflicting on a stored response.
    let second = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": request_key, "version": run_version })),
    )
    .await;
    assert_eq!(
        second.status(),
        503,
        "same key and version can be resent after an uncertain outcome"
    );

    // Provider unavailable is also an unknown-acceptance outcome.
    let patch = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "settings": { "fixture_mode": "fail_transient" } })),
    )
    .await;
    assert_eq!(patch.status(), 200, "switch fixture mode");
    let third = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": request_key, "version": run_version })),
    )
    .await;
    assert_eq!(third.status(), 503, "provider unavailable stays uncertain");
    let after_unavailable = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{run_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(after_unavailable["status"], json!("submitted"));
    assert_eq!(
        after_unavailable["error_code"],
        json!("provider_unavailable")
    );

    // A definitive rejection while the run is still uncertain must not consume
    // the reserved sequence or mark the run failed; the same key and version
    // can still complete successfully afterwards.
    let patch = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "settings": { "fixture_mode": "fail_rejected" } })),
    )
    .await;
    assert_eq!(patch.status(), 200, "switch fixture to rejected");
    let rejected = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": request_key, "version": run_version })),
    )
    .await;
    assert_eq!(
        rejected.status(),
        200,
        "rejection while uncertain returns the submitted run"
    );
    let after_rejected = body_json(rejected).await;
    assert_eq!(after_rejected["status"], json!("submitted"));
    assert_eq!(
        after_rejected["error_code"],
        json!("provider_unavailable"),
        "the uncertain error is preserved"
    );
    assert_eq!(
        after_rejected["mutation"]["version"],
        json!(run_version),
        "a non-terminal response leaves the reserved sequence unwritten"
    );

    // Once the provider answers, the same run succeeds with the same key.
    let patch = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "settings": { "fixture_mode": "succeed" } })),
    )
    .await;
    assert_eq!(patch.status(), 200, "switch fixture to succeed");
    let fourth = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": request_key, "version": run_version })),
    )
    .await;
    assert_eq!(fourth.status(), 200, "resend succeeds");
    let succeeded = body_json(fourth).await;
    assert_eq!(succeeded["status"], json!("succeeded"));
    assert_eq!(
        succeeded["mutation"]["version"],
        json!(run_version + 1),
        "resuming the reservation does not allocate another version"
    );
    assert!(succeeded["provider_reference"]
        .as_str()
        .is_some_and(|r| r.starts_with("stub-")));

    // Definitive rejection still fails and retries as a NEW run (new provider
    // idempotency key), never as a resubmit of the failed run.
    let patch = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "settings": { "fixture_mode": "fail_rejected" } })),
    )
    .await;
    assert_eq!(patch.status(), 200, "switch fixture to rejected");
    let second_run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let failed_id = second_run["id"]
        .as_str()
        .expect("second run id")
        .to_string();
    let failed_submit = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{failed_id}/submit"),
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(
        failed_submit.status(),
        200,
        "definitive rejection returns failed run"
    );
    let failed = body_json(failed_submit).await;
    assert_eq!(failed["status"], json!("failed"));
    assert_eq!(failed["error_code"], json!("provider_rejected"));
    let retry = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{failed_id}/retry"),
            Some(&owner),
            Some(json!({
                "idempotency_key": Uuid::now_v7().to_string(),
                "version": failed["mutation"]["version"],
            })),
        )
        .await,
    )
    .await;
    assert_eq!(retry["status"], json!("ready"));
    assert_ne!(retry["id"], json!(failed_id));
    assert_eq!(retry["retry_of_run_id"], json!(failed_id));
    assert_eq!(retry["mutation"]["version"], json!(1));
}

#[tokio::test]
async fn payroll_overlapping_same_key_submit_is_rejected_while_in_flight() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    let slug = format!("payroll-overlap-same-key-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Same Key Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        60,
        true,
        Some("remote"),
        "approved",
    )
    .await;

    let conn_id =
        create_stub_connection(&app, &owner, json!({ "fixture_mode": "fail_rejected" })).await;
    put_basic_stub_mappings(&app, &owner, &conn_id, owner_user_id).await;
    let run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let run_id = run["id"].as_str().expect("run id").to_string();
    let version = run["mutation"]["version"]
        .as_i64()
        .expect("run mutation version");
    let submit_url = format!("/api/v1/org/payroll/runs/{run_id}/submit");
    let request_key = Uuid::now_v7().to_string();
    let gate = core_api::routes::payroll::fixture_provider().hold_submit(&run_id);

    let first_app = app.clone();
    let first_owner = owner.clone();
    let first_url = submit_url.clone();
    let first_key = request_key.clone();
    let first = tokio::spawn(async move {
        send(
            &first_app,
            axum::http::Method::POST,
            &first_url,
            Some(&first_owner),
            Some(json!({ "idempotency_key": first_key, "version": version })),
        )
        .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(5), gate.wait_entered())
        .await
        .expect("first submit reached the provider gate");

    let overlapping = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": request_key, "version": version })),
    )
    .await;
    assert_eq!(
        overlapping.status(),
        409,
        "a second submit with the same key is refused while the first is in flight"
    );
    let while_in_flight = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{run_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(
        while_in_flight["status"],
        json!("submitted"),
        "the overlap cannot fail the run while the first call is in flight"
    );
    assert_eq!(while_in_flight["error_code"], json!(null));

    gate.release();
    let first_response = first.await.expect("join first submit");
    assert_eq!(
        first_response.status(),
        200,
        "the first submission finishes with its definitive rejection"
    );
    let failed = body_json(first_response).await;
    assert_eq!(failed["status"], json!("failed"));
    assert_eq!(failed["error_code"], json!("provider_rejected"));

    let retry = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{run_id}/retry"),
        Some(&owner),
        Some(json!({
            "idempotency_key": Uuid::now_v7().to_string(),
            "version": failed["mutation"]["version"],
        })),
    )
    .await;
    assert_eq!(retry.status(), 200, "a settled rejection remains retryable");
    assert_eq!(body_json(retry).await["status"], json!("ready"));
}

#[tokio::test]
async fn payroll_expired_lease_resume_preserves_uncertain_outcome() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    let slug = format!("payroll-expired-lease-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Expired Lease Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        60,
        true,
        Some("remote"),
        "approved",
    )
    .await;

    let conn_id =
        create_stub_connection(&app, &owner, json!({ "fixture_mode": "fail_rejected" })).await;
    put_basic_stub_mappings(&app, &owner, &conn_id, owner_user_id).await;
    let run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let run_id = run["id"].as_str().expect("run id").to_string();
    let version = run["mutation"]["version"]
        .as_i64()
        .expect("run mutation version");
    let submit_url = format!("/api/v1/org/payroll/runs/{run_id}/submit");
    let request_key = Uuid::now_v7().to_string();
    let gate = core_api::routes::payroll::fixture_provider().hold_submit(&run_id);

    let first_app = app.clone();
    let first_owner = owner.clone();
    let first_url = submit_url.clone();
    let first_key = request_key.clone();
    let first = tokio::spawn(async move {
        send(
            &first_app,
            axum::http::Method::POST,
            &first_url,
            Some(&first_owner),
            Some(json!({ "idempotency_key": first_key, "version": version })),
        )
        .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(5), gate.wait_entered())
        .await
        .expect("first submit reached the provider gate");

    // Simulate a process crash during the provider call: cancel the request
    // before it records an outcome and let its in-flight lease expire.
    first.abort();
    let _ = first.await;
    sqlx::query!(
        "UPDATE payroll_export_submission_attempts
            SET lease_expires_at = now() - interval '1 minute'
          WHERE org_id = $1 AND request_key = $2",
        org_id,
        request_key,
    )
    .execute(&state.pool)
    .await
    .expect("expire lease");

    let resumed = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": request_key, "version": version })),
    )
    .await;
    assert_eq!(resumed.status(), 200, "resume returns the run");
    let body = body_json(resumed).await;
    assert_eq!(
        body["status"],
        json!("submitted"),
        "a rejection after an expired lease cannot fail the run"
    );
    assert_eq!(body["error_code"], json!("network_failed"));
    let uncertain: bool = sqlx::query_scalar!(
        "SELECT submission_uncertain FROM payroll_export_runs
          WHERE org_id = $1 AND id = $2",
        org_id,
        Uuid::parse_str(&run_id).expect("run uuid"),
    )
    .fetch_one(&state.pool)
    .await
    .expect("run uncertainty");
    assert!(uncertain, "expired lease keeps the run acceptance-unknown");

    let retry = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{run_id}/retry"),
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(
        retry.status(),
        409,
        "an expired-lease outcome blocks retry under a new provider key"
    );
}

#[tokio::test]
async fn payroll_raced_success_completes_with_reserved_sequence() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    let slug = format!("payroll-raced-success-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Raced Success Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        60,
        true,
        Some("remote"),
        "approved",
    )
    .await;

    let conn_id =
        create_stub_connection(&app, &owner, json!({ "fixture_mode": "fail_network" })).await;
    put_basic_stub_mappings(&app, &owner, &conn_id, owner_user_id).await;
    let run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let run_id = run["id"].as_str().expect("run id").to_string();
    let version = run["mutation"]["version"]
        .as_i64()
        .expect("run mutation version");
    let submit_url = format!("/api/v1/org/payroll/runs/{run_id}/submit");
    let key_a = Uuid::now_v7().to_string();
    let gate = core_api::routes::payroll::fixture_provider().hold_submit(&run_id);

    let first_app = app.clone();
    let first_owner = owner.clone();
    let first_url = submit_url.clone();
    let first_key = key_a.clone();
    let first = tokio::spawn(async move {
        send(
            &first_app,
            axum::http::Method::POST,
            &first_url,
            Some(&first_owner),
            Some(json!({ "idempotency_key": first_key, "version": version })),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.wait_entered())
        .await
        .expect("first submit reached the provider gate");

    // A different key succeeds while the first call is still in flight.
    let patch = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "settings": { "fixture_mode": "succeed" } })),
    )
    .await;
    assert_eq!(patch.status(), 200, "switch fixture to succeed");
    let second = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(second.status(), 200, "second key succeeds");
    assert_eq!(body_json(second).await["status"], json!("succeeded"));

    gate.release();
    let first_response = first.await.expect("join first submit");
    assert_eq!(
        first_response.status(),
        200,
        "the raced success completes instead of a version conflict"
    );
    let completed = body_json(first_response).await;
    assert_eq!(completed["status"], json!("succeeded"));
    assert_eq!(
        completed["mutation"]["version"],
        json!(version + 1),
        "the completion records the reserved sequence"
    );

    let replay = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": key_a, "version": version })),
    )
    .await;
    assert_eq!(
        replay.status(),
        200,
        "replaying the key returns its response"
    );
    assert_eq!(body_json(replay).await["status"], json!("succeeded"));
}

#[tokio::test]
async fn payroll_inactive_worker_with_approved_time_can_be_mapped() {
    let (state, app) = test_state().await;
    let slug = format!("payroll-inactive-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Inactive Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, _owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let (_tech_token, tech_id) = invite_with_role_and_id(&app, &owner, "technician").await;
    sqlx::query!(
        "UPDATE users SET is_active = false WHERE org_id = $1 AND id = $2",
        org_id,
        tech_id,
    )
    .execute(&state.pool)
    .await
    .expect("deactivate technician");
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        tech_id,
        started,
        45,
        true,
        Some("remote"),
        "approved",
    )
    .await;

    let conn = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/connections",
            Some(&owner),
            Some(json!({ "provider_key": "generic_csv", "label": "Generic CSV" })),
        )
        .await,
    )
    .await;
    let conn_id = conn["id"].as_str().expect("connection id").to_string();

    let health = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/connections/{conn_id}/mappings/health"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert!(
        health["unmapped_workers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["user_id"] == json!(tech_id.to_string())),
        "inactive worker with approved time appears as unmapped"
    );

    let mapping = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{tech_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "FORMER-EMP-1" })),
    )
    .await;
    assert_eq!(
        mapping.status(),
        200,
        "inactive org member with approved time can be mapped"
    );
    let code = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/remote"),
        Some(&owner),
        Some(json!({ "provider_pay_code": "CSV-REMOTE" })),
    )
    .await;
    assert_eq!(code.status(), 200, "pay code mapping");

    let run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    assert_eq!(run["status"], json!("ready"));
    assert_eq!(run["total_entries"], json!(1));
    assert_eq!(run["total_minutes"], json!(45));
}

#[tokio::test]
async fn payroll_mapping_health_offers_historical_pay_code_keys() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    let slug = format!("payroll-history-keys-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll History Keys Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        30,
        true,
        Some("remote"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started + Duration::minutes(5),
        30,
        true,
        Some("legacy_free_text"),
        "approved",
    )
    .await;
    sqlx::query!(
        "UPDATE time_categories SET retired = true WHERE org_id = $1 AND slug = 'remote'",
        org_id,
    )
    .execute(&state.pool)
    .await
    .expect("retire remote category");

    let conn_id = create_stub_connection(&app, &owner, json!({})).await;
    let run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    assert_eq!(run["status"], json!("held"));
    let refused_keys: Vec<String> = run["refusal"]["unmapped_pay_codes"]
        .as_array()
        .expect("refusal codes")
        .iter()
        .map(|item| item["source_key"].as_str().expect("source key").to_string())
        .collect();
    assert!(refused_keys.contains(&"remote".to_string()));
    assert!(refused_keys.contains(&"legacy_free_text".to_string()));

    let health = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/connections/{conn_id}/mappings/health"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let options = health["pay_code_options"]
        .as_array()
        .expect("pay code options");
    for key in ["remote", "legacy_free_text"] {
        let option = options
            .iter()
            .find(|option| option["key"] == json!(key))
            .unwrap_or_else(|| panic!("mapping option missing historical key {key}"));
        if key == "remote" {
            assert_eq!(option["label"], json!("Remote"));
        }
    }
}

#[tokio::test]
async fn payroll_service_account_attribution_uses_machine_actor() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    let slug = format!("payroll-bot-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Bot Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        30,
        true,
        Some("remote"),
        "approved",
    )
    .await;

    let fingerprint = format!("{:064x}", Uuid::now_v7().as_u128());
    let account_resp = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/orgs/{org_id}/service-accounts"),
        Some(&owner),
        Some(json!({
            "name": "payroll-bot",
            "cert_fingerprint": fingerprint,
            "scopes": ["payroll:manage"],
        })),
    )
    .await;
    assert_eq!(account_resp.status(), 201, "enroll payroll service account");
    let account_id = body_json(account_resp).await["id"]
        .as_str()
        .expect("account id")
        .to_string();

    let conn_resp = send_cert(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        &fingerprint,
        Some(json!({
            "provider_key": "stub_api",
            "label": "Stub API",
            "base_url": "http://stub.invalid",
            "secrets": { "api_key": "sk-bot-secret" },
        })),
    )
    .await;
    assert_eq!(
        conn_resp.status(),
        200,
        "service account with payroll:manage creates a connection"
    );
    let conn_id = body_json(conn_resp).await["id"]
        .as_str()
        .expect("connection id")
        .to_string();

    let worker = send_cert(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
        &fingerprint,
        Some(json!({ "provider_worker_id": "BOT-EMP-1" })),
    )
    .await;
    assert_eq!(worker.status(), 200, "service account maps a worker");
    let code = send_cert(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/remote"),
        &fingerprint,
        Some(json!({ "provider_pay_code": "BOT-REMOTE" })),
    )
    .await;
    assert_eq!(code.status(), 200, "service account maps a pay code");

    let run_resp = send_cert(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/runs",
        &fingerprint,
        Some(json!({
            "connection_id": conn_id,
            "period_from": period_from,
            "period_to": period_to,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(run_resp.status(), 200, "service account creates a run");
    let run = body_json(run_resp).await;
    let run_id = run["id"].as_str().expect("run id").to_string();
    assert_eq!(run["status"], json!("ready"));
    let submit_resp = send_cert(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{run_id}/submit"),
        &fingerprint,
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(submit_resp.status(), 200, "service account submits a run");
    assert_eq!(body_json(submit_resp).await["status"], json!("succeeded"));

    let conn_creator: Option<Uuid> = sqlx::query_scalar!(
        "SELECT created_by FROM payroll_provider_connections WHERE org_id = $1 AND id = $2",
        org_id,
        Uuid::parse_str(&conn_id).unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("connection creator");
    assert_eq!(conn_creator, None, "machine connection has no user creator");
    let worker_creator: Option<Uuid> = sqlx::query_scalar!(
        "SELECT created_by FROM payroll_worker_mappings WHERE org_id = $1 AND connection_id = $2",
        org_id,
        Uuid::parse_str(&conn_id).unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("worker creator");
    assert_eq!(worker_creator, None, "machine mapping has no user creator");
    let code_creator: Option<Uuid> = sqlx::query_scalar!(
        "SELECT created_by FROM payroll_pay_code_mappings WHERE org_id = $1 AND connection_id = $2",
        org_id,
        Uuid::parse_str(&conn_id).unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("pay-code creator");
    assert_eq!(
        code_creator, None,
        "machine pay-code mapping has no user creator"
    );
    let run_row = sqlx::query!(
        "SELECT created_by, submitted_by FROM payroll_export_runs WHERE org_id = $1 AND id = $2",
        org_id,
        Uuid::parse_str(&run_id).unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("run attribution");
    assert_eq!(run_row.created_by, None, "machine run has no user creator");
    assert_eq!(
        run_row.submitted_by, None,
        "machine submit has no user submitter"
    );

    let audit_row = sqlx::query!(
        "SELECT actor_kind, actor_id FROM audit_events
          WHERE org_id = $1 AND action = 'payroll.connection_created'
          ORDER BY occurred_at DESC LIMIT 1",
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("connection audit");
    assert_eq!(audit_row.actor_kind, "agent");
    assert_eq!(
        audit_row.actor_id.as_deref(),
        Some(format!("service-account:{account_id}").as_str())
    );
    let write_kind: String = sqlx::query_scalar!(
        "SELECT actor_kind FROM entity_writes
          WHERE org_id = $1 AND entity = 'payroll_export_run' AND entity_id = $2
          ORDER BY seq LIMIT 1",
        org_id,
        Uuid::parse_str(&run_id).unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("run write provenance");
    assert_eq!(write_kind, "agent");
}

#[tokio::test]
async fn payroll_uncertain_submission_blocks_later_rejection_from_failing_run() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    let slug = format!("payroll-overlap-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Payroll Overlap Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        60,
        true,
        Some("remote"),
        "approved",
    )
    .await;

    let conn_id =
        create_stub_connection(&app, &owner, json!({ "fixture_mode": "fail_network" })).await;
    put_basic_stub_mappings(&app, &owner, &conn_id, owner_user_id).await;
    let run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let run_id = run["id"].as_str().expect("run id").to_string();
    let submit_url = format!("/api/v1/org/payroll/runs/{run_id}/submit");

    let first = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(first.status(), 503, "first attempt is acceptance-unknown");

    // A later attempt on the same run is definitively rejected while the
    // earlier attempt's acceptance is still unknown. It must not make the run
    // retryable under a new provider key or erase the uncertain error.
    let patch = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "settings": { "fixture_mode": "fail_rejected" } })),
    )
    .await;
    assert_eq!(patch.status(), 200, "switch fixture to rejected");
    let second = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(second.status(), 200, "later rejection returns the run");
    let after_rejection = body_json(second).await;
    assert_eq!(
        after_rejection["status"],
        json!("submitted"),
        "later rejection cannot mark the run failed while an attempt is uncertain"
    );
    assert_eq!(
        after_rejection["error_code"],
        json!("network_failed"),
        "uncertain error is preserved"
    );

    let retry = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{run_id}/retry"),
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(
        retry.status(),
        409,
        "uncertain submission cannot be retried as a new run"
    );

    // Once the provider answers, the same run (same provider key) can succeed.
    let patch = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "settings": { "fixture_mode": "succeed" } })),
    )
    .await;
    assert_eq!(patch.status(), 200, "switch fixture to succeed");
    let third = send(
        &app,
        axum::http::Method::POST,
        &submit_url,
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(third.status(), 200, "resend eventually succeeds");
    let succeeded = body_json(third).await;
    assert_eq!(succeeded["status"], json!("succeeded"));
    assert!(succeeded["provider_reference"]
        .as_str()
        .is_some_and(|r| r.starts_with("stub-")));
}

// --- Gusto payroll provider plugin (issue #486) --------------------------------

const GUSTO_GOLDEN_CSV: &str =
    include_str!("../../../../plugins/wasm/gusto-payroll/tests/golden/gusto-smart-import.csv");
const GUSTO_GOLDEN_SHA256: &str =
    "27eb621d7b6ba3419abb8476a44a09ae4b3fe32ff0ba2ad8d3724f746b811b22";

async fn init_in_process_plugin_pool(state: &AppState) {
    state
        .plugin_pool
        .get_with(|| async {
            plugin_host::runtime::PluginPool::start(plugin_host::runtime::PoolConfig {
                mode: plugin_host::runtime::IsolationMode::InProcess,
                ..Default::default()
            })
            .await
        })
        .await
        .expect("in-process plugin pool");
}

async fn create_gusto_connection(app: &Router, owner: &str) -> String {
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(owner),
        Some(json!({
            "provider_key": "gusto",
            "label": "Gusto payroll",
            "settings": { "threshold": 0.5 },
        })),
    )
    .await;
    let status = response.status();
    let body = body_json(response).await;
    assert_eq!(status, 200, "create gusto connection: {body}");
    assert_eq!(body["provider_name"], json!("Gusto"));
    assert_eq!(body["secrets_set"], json!([]));
    assert_eq!(body["settings"]["threshold"], json!(0.5));
    body["id"]
        .as_str()
        .expect("gusto connection id")
        .to_string()
}

async fn put_worker_and_pay_code(
    app: &Router,
    owner: &str,
    conn_id: &str,
    user_id: Uuid,
    worker_id: &str,
    source_key: &str,
    pay_code: &str,
) {
    let worker = send(
        app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{user_id}"),
        Some(owner),
        Some(json!({ "provider_worker_id": worker_id })),
    )
    .await;
    assert_eq!(worker.status(), 200, "gusto worker mapping {worker_id}");
    let code = send(
        app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/{source_key}"),
        Some(owner),
        Some(json!({ "provider_pay_code": pay_code })),
    )
    .await;
    assert_eq!(
        code.status(),
        200,
        "gusto pay code {source_key} -> {pay_code}"
    );
}

#[tokio::test]
async fn payroll_gusto_smart_import_plugin_end_to_end() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    init_in_process_plugin_pool(&state).await;
    let slug = format!("gusto-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Gusto MSP", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let reserved = send(
        &app,
        axum::http::Method::POST,
        "/api/plugins/catalog",
        Some(&owner),
        Some(json!({
            "slug": "gusto-payroll",
            "name": "Impostor Gusto",
            "description": "attempts to claim the bundled slug",
            "publisher": "workspace",
            "version": "1.0.0",
            "manifest": {
                "description": "not the bundled plugin",
                "capabilities": ["tickets.read"],
            },
        })),
    )
    .await;
    assert_eq!(
        reserved.status(),
        409,
        "workspace cannot publish the reserved bundled Gusto slug"
    );
    let (_sam_token, sam_user_id) = invite_with_role_and_id(&app, &owner, "technician").await;
    sqlx::query!(
        "UPDATE users SET display_name = 'Maria Lopez' WHERE id = $1 AND org_id = $2",
        owner_user_id,
        org_id,
    )
    .execute(&state.pool)
    .await
    .expect("rename owner");
    sqlx::query!(
        "UPDATE users SET display_name = 'Sam O''Connor' WHERE id = $1 AND org_id = $2",
        sam_user_id,
        org_id,
    )
    .execute(&state.pool)
    .await
    .expect("rename technician");

    // Catalogue: bundled Gusto is listed before any marketplace install, with
    // its declared Smart Import metadata and no credential fields.
    let providers = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/providers",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let gusto = providers["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["key"] == "gusto")
        .expect("gusto provider ships in Core")
        .clone();
    assert_eq!(gusto["handoff_mode"], json!("file_artifact"));
    assert_eq!(gusto["bundled"], json!(true));
    assert_eq!(gusto["secret_fields"], json!([]));
    assert_eq!(gusto["worker_identifier_format"], json!("alphanumeric"));
    assert_eq!(gusto["pay_types"][0]["code"], json!("regular"));
    assert_eq!(gusto["pay_types"][0]["column"], json!("Regular Hours"));
    assert!(gusto["setup_guidance"]
        .as_str()
        .expect("setup guidance")
        .contains("Smart Import"));

    // A member without payroll permissions is refused before any provisioning.
    let technician_token = invite_with_role(&app, &owner, "technician").await;
    let denied = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/org/payroll/providers",
        Some(&technician_token),
        None,
    )
    .await;
    assert_eq!(denied.status(), 403, "payroll read permission is required");

    // File-only Gusto refuses invented credentials.
    let bad_secrets = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "gusto",
            "label": "Gusto payroll",
            "secrets": { "api_key": "not-a-secret" }
        })),
    )
    .await;
    assert_eq!(
        bad_secrets.status(),
        422,
        "file-only provider accepts no secrets"
    );

    // Creating the connection provisions the bundled plugin through the real
    // lifecycle: catalog entry, pinned version, admitted module bytes, disabled
    // then enabled install with the payroll.providers grant, synced surface.
    let conn_id = create_gusto_connection(&app, &owner).await;
    let install_row = sqlx::query!(
        r#"SELECT i.status::text AS "status!", i.granted_capabilities, i.module_digest
           FROM plugin_installs i
           JOIN plugin_catalog c ON c.id = i.catalog_id
           WHERE i.org_id = $1 AND c.slug = 'gusto-payroll'"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("bundled install row");
    assert_eq!(install_row.status, "enabled");
    let granted = install_row.granted_capabilities;
    assert!(granted
        .as_array()
        .expect("grants")
        .iter()
        .any(|g| g == "payroll.providers"));
    assert_eq!(
        install_row.module_digest,
        "fc9ae36411feabc21c7405040734759fd964cb14b8745d9dd147205b2208c37d"
    );
    let surface_row = sqlx::query!(
        r#"SELECT surface, entry_key FROM plugin_surface_entries
           WHERE org_id = $1 AND surface = 'payroll_provider' AND entry_key = $2"#,
        org_id,
        "plugin.gusto-payroll.gusto",
    )
    .fetch_one(&state.pool)
    .await
    .expect("derived payroll_provider surface row");
    assert_eq!(surface_row.surface, "payroll_provider");
    assert!(count_audit(&state, org_id, "plugin.installed").await >= 1);
    assert!(count_audit(&state, org_id, "plugin.install_updated").await >= 1);

    // Real in-process WASM round trip: test connection.
    let test = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/connections/{conn_id}/test"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(test.status(), 200, "gusto connection test");
    let test_body = body_json(test).await;
    assert_eq!(test_body["ok"], json!(true), "test body: {test_body}");
    assert!(test_body["detail"]
        .as_str()
        .expect("detail")
        .contains("Smart Import"));

    // Mapping-save validation comes from the declaration, not hardcoded lists.
    let bad_worker = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "Maria Lopez" })),
    )
    .await;
    assert_eq!(bad_worker.status(), 422, "Gusto employee ID refuses spaces");
    let alnum_worker = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "5G9934" })),
    )
    .await;
    assert_eq!(
        alnum_worker.status(),
        200,
        "Gusto alphanumeric worker code accepted"
    );
    let bad_code = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/support"),
        Some(&owner),
        Some(json!({ "provider_pay_code": "tips" })),
    )
    .await;
    assert_eq!(
        bad_code.status(),
        422,
        "unknown Gusto pay type refused on save"
    );

    put_worker_and_pay_code(
        &app,
        &owner,
        &conn_id,
        owner_user_id,
        "7757869431",
        "support",
        "regular",
    )
    .await;
    put_worker_and_pay_code(
        &app,
        &owner,
        &conn_id,
        owner_user_id,
        "7757869431",
        "after_hours",
        "overtime",
    )
    .await;
    put_worker_and_pay_code(
        &app,
        &owner,
        &conn_id,
        sam_user_id,
        "100200300",
        "support",
        "regular",
    )
    .await;

    let health = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/connections/{conn_id}/mappings/health"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(health["provider_key"], json!("gusto"));
    assert_eq!(health["pay_types"][1]["code"], json!("overtime"));
    assert!(health["worker_identifier_hint"]
        .as_str()
        .expect("hint")
        .contains("Gusto employee ID"));

    // Approved entries only: Maria 30m + 390m, Sam 300m; a draft is excluded.
    let ticket_id = create_ticket(&app, &owner).await;
    let started = Utc::now() - Duration::hours(1);
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started,
        30,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        started + Duration::minutes(30),
        390,
        true,
        Some("after_hours"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        sam_user_id,
        started + Duration::minutes(10),
        300,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        sam_user_id,
        started + Duration::minutes(20),
        120,
        true,
        Some("support"),
        "draft",
    )
    .await;

    let today = Utc::now().date_naive();
    let period_from = (today - Duration::days(1)).to_string();
    let period_to = (today + Duration::days(1)).to_string();
    let preview = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!(
                "/api/v1/org/payroll/preview?connection_id={conn_id}&period_from={period_from}&period_to={period_to}&timezone=UTC"
            ),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(preview["dataset"]["total_minutes"], json!(720));
    assert_eq!(preview["dataset"]["total_entries"], json!(3));
    assert_eq!(
        preview["dataset"]["excluded_counts"]["draft"]["entries"],
        json!(1)
    );
    assert_eq!(preview["unmapped"]["unmapped_workers"], json!([]));
    assert_eq!(preview["unmapped"]["unmapped_pay_codes"], json!([]));
    assert_eq!(
        preview["dataset"]["worker_totals"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(preview["dataset"]["pay_code_totals"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["pay_code_key"] == "after_hours" && t["minutes"] == 390));

    // Deterministic Gusto Smart Import artifact through the real WASM plugin.
    let key1 = Uuid::now_v7().to_string();
    let create_body = json!({
        "connection_id": conn_id,
        "period_from": period_from,
        "period_to": period_to,
        "timezone": "UTC",
        "idempotency_key": key1,
    });
    let created = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/runs",
        Some(&owner),
        Some(create_body.clone()),
    )
    .await;
    assert_eq!(created.status(), 200, "create gusto export");
    let run = body_json(created).await;
    let run_id = run["id"].as_str().expect("run id").to_string();
    assert_eq!(run["status"], json!("ready"), "run: {run}");
    assert_eq!(run["has_artifact"], json!(true));
    assert_eq!(run["content_hash"], json!(GUSTO_GOLDEN_SHA256));
    assert_eq!(
        run["artifact_filename"],
        json!(format!("gusto-payroll-{period_from}-to-{period_to}.csv"))
    );

    let artifact = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/org/payroll/runs/{run_id}/artifact"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(artifact.status(), 200, "download gusto artifact");
    assert_eq!(
        artifact
            .headers()
            .get("x-content-sha256")
            .and_then(|v| v.to_str().ok()),
        Some(GUSTO_GOLDEN_SHA256)
    );
    let bytes = axum::body::to_bytes(artifact.into_body(), 2 * 1024 * 1024)
        .await
        .expect("artifact bytes");
    assert_eq!(std::str::from_utf8(&bytes).expect("utf8"), GUSTO_GOLDEN_CSV);
    assert!(count_audit(&state, org_id, "payroll.export_downloaded").await >= 1);

    // Plugin invocations are audited without the worker payload/PII.
    let invoke_row = sqlx::query!(
        r#"SELECT detail::text AS "detail!" FROM audit_events
           WHERE org_id = $1 AND action = 'plugin.invoke'
           ORDER BY occurred_at DESC LIMIT 1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("plugin.invoke audit row");
    let detail = invoke_row.detail;
    assert!(detail.contains("payroll.providers"), "detail: {detail}");
    assert!(!detail.contains("Maria"), "no worker name in plugin audit");
    assert!(
        !detail.contains("7757869431"),
        "no worker id in plugin audit"
    );

    // Idempotent replay returns the same run, and does not create a second one.
    let created_count = count_audit(&state, org_id, "payroll.export_created").await;
    let replay = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(create_body),
        )
        .await,
    )
    .await;
    assert_eq!(replay["id"], json!(run_id));
    assert_eq!(
        count_audit(&state, org_id, "payroll.export_created").await,
        created_count,
        "idempotent replay creates no second run"
    );

    // File-only provider refuses API submission; re-export creates a new version.
    let submit = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{run_id}/submit"),
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(submit.status(), 409, "Gusto is file-only");
    let reexport = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    assert_ne!(reexport["id"], json!(run_id));
    assert_eq!(reexport["run_version"], json!(2));
    assert_eq!(reexport["previous_run_id"], json!(run_id));
    assert_eq!(reexport["content_hash"], json!(GUSTO_GOLDEN_SHA256));

    // Two workers sharing one Gusto employee ID would write two CSV rows for
    // one employee; the run stays held with an itemised refusal until fixed.
    let duplicate = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{sam_user_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "7757869431" })),
    )
    .await;
    assert_eq!(duplicate.status(), 200, "duplicate mapping save is allowed");
    let duplicate_run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    assert_eq!(duplicate_run["status"], json!("held"));
    assert_eq!(
        duplicate_run["error_code"],
        json!("provider_mapping_rejected")
    );
    assert_eq!(duplicate_run["has_artifact"], json!(false));
    let detail = duplicate_run["error_detail"]
        .as_str()
        .expect("duplicate refusal detail");
    assert!(
        detail.contains("duplicate Gusto employee ID `7757869431`"),
        "{detail}"
    );
    assert!(
        detail.contains(&owner_user_id.to_string()) && detail.contains(&sam_user_id.to_string()),
        "the refusal names both workers: {detail}"
    );
    let restored = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{sam_user_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "100200300" })),
    )
    .await;
    assert_eq!(restored.status(), 200, "restore Sam's Gusto employee ID");
    let fixed_run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    assert_eq!(fixed_run["status"], json!("ready"), "run: {fixed_run}");
    assert_eq!(fixed_run["has_artifact"], json!(true));

    // Removing a pay-code mapping holds the next run with an itemised refusal.
    let remove = send(
        &app,
        axum::http::Method::DELETE,
        &format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/after_hours"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(remove.status(), 204);
    let held = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    assert_eq!(held["status"], json!("held"));
    assert_eq!(held["has_artifact"], json!(false));
    assert_eq!(held["error_code"], json!("mapping_incomplete"));
    assert!(held["refusal"]["unmapped_pay_codes"]
        .as_array()
        .expect("refusal")
        .iter()
        .any(|c| c["source_key"] == "after_hours" && c["minutes"] == 390));
}

async fn gusto_preview_minutes(
    app: &Router,
    owner: &str,
    conn_id: &str,
    period_from: &str,
    period_to: &str,
    timezone: &str,
) -> (i64, i64) {
    let response = send(
        app,
        axum::http::Method::GET,
        &format!(
            "/api/v1/org/payroll/preview?connection_id={conn_id}&period_from={period_from}&period_to={period_to}&timezone={timezone}"
        ),
        Some(owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "preview {period_from} {timezone}");
    let body = body_json(response).await;
    (
        body["dataset"]["total_minutes"].as_i64().unwrap(),
        body["dataset"]["total_entries"].as_i64().unwrap(),
    )
}

#[tokio::test]
async fn payroll_gusto_export_obeys_period_and_dst_boundaries() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    init_in_process_plugin_pool(&state).await;
    let slug = format!("gusto-dst-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Gusto DST MSP", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    sqlx::query!(
        "UPDATE users SET display_name = 'Maria Lopez' WHERE id = $1 AND org_id = $2",
        owner_user_id,
        org_id,
    )
    .execute(&state.pool)
    .await
    .expect("rename owner");
    let conn_id = create_gusto_connection(&app, &owner).await;
    put_worker_and_pay_code(
        &app,
        &owner,
        &conn_id,
        owner_user_id,
        "5G9934",
        "support",
        "regular",
    )
    .await;
    let ticket_id = create_ticket(&app, &owner).await;

    let utc = |s: &str| {
        chrono::DateTime::parse_from_rfc3339(s)
            .unwrap()
            .with_timezone(&Utc)
    };
    // Spring forward (America/New_York, 2026-03-08): local midnight is EST
    // (05:00Z); the day ends at 04:00Z on March 9 once EDT is active.
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-03-07T23:30:00-05:00"),
        11,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-03-08T00:00:00-05:00"),
        45,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-03-08T23:30:00-04:00"),
        30,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-03-09T00:00:00-04:00"),
        22,
        true,
        Some("support"),
        "approved",
    )
    .await;
    // Fall back (America/New_York, 2026-11-01): local midnight is EDT (04:00Z);
    // the day ends at 05:00Z on November 2 once EST is active.
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-10-31T23:30:00-04:00"),
        13,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-11-01T00:00:00-04:00"),
        25,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-11-01T23:30:00-05:00"),
        15,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-11-02T00:00:00-05:00"),
        17,
        true,
        Some("support"),
        "approved",
    )
    .await;
    // Midnight gap (America/Santiago, 2026-09-06): midnight jumps to 01:00,
    // so the first valid instant of the day is 01:00 -03 = 04:00Z.
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-09-05T23:59:00-04:00"),
        19,
        true,
        Some("support"),
        "approved",
    )
    .await;
    insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        utc("2026-09-06T01:00:00-03:00"),
        40,
        true,
        Some("support"),
        "approved",
    )
    .await;

    assert_eq!(
        gusto_preview_minutes(
            &app,
            &owner,
            &conn_id,
            "2026-03-08",
            "2026-03-08",
            "America/New_York"
        )
        .await,
        (75, 2),
        "spring-forward day includes exactly the two local March 8 entries"
    );
    assert_eq!(
        gusto_preview_minutes(
            &app,
            &owner,
            &conn_id,
            "2026-11-01",
            "2026-11-01",
            "America/New_York"
        )
        .await,
        (40, 2),
        "fall-back day includes exactly the two local November 1 entries"
    );
    assert_eq!(
        gusto_preview_minutes(
            &app,
            &owner,
            &conn_id,
            "2026-09-06",
            "2026-09-06",
            "America/Santiago"
        )
        .await,
        (40, 1),
        "midnight-gap day starts at the first valid local instant"
    );

    // The generated Gusto CSV uses the same DST-ruled dataset: 75 minutes =
    // 1.25 hours on the spring-forward day.
    let run = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": "2026-03-08",
                "period_to": "2026-03-08",
                "timezone": "America/New_York",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    assert_eq!(run["status"], json!("ready"), "run: {run}");
    assert_eq!(run["total_minutes"], json!(75));
    let artifact = send(
        &app,
        axum::http::Method::GET,
        &format!(
            "/api/v1/org/payroll/runs/{}/artifact",
            run["id"].as_str().unwrap()
        ),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(artifact.status(), 200);
    let bytes = axum::body::to_bytes(artifact.into_body(), 1024 * 1024)
        .await
        .expect("artifact bytes");
    let text = std::str::from_utf8(&bytes).expect("utf8");
    assert!(text.contains("Lopez,Maria,5G9934,1.25,,,,"), "csv: {text}");
}

fn fixed_utc(year: i32, month: u32, day: u32, hour: u32) -> chrono::DateTime<Utc> {
    chrono::TimeZone::with_ymd_and_hms(&Utc, year, month, day, hour, 0, 0)
        .single()
        .expect("fixed instant")
}

async fn artifact_download(app: &Router, token: &str, run_id: &str) -> (String, String, Vec<u8>) {
    let response = send(
        app,
        axum::http::Method::GET,
        &format!("/api/v1/org/payroll/runs/{run_id}/artifact"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "download artifact");
    let sha = response
        .headers()
        .get("x-content-sha256")
        .and_then(|value| value.to_str().ok())
        .expect("x-content-sha256 header")
        .to_string();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("artifact bytes")
        .to_vec();
    (sha, content_type, bytes)
}

async fn secret_leak_count(state: &AppState, org_id: Uuid, needle: &str) -> i64 {
    let pattern = format!("%{needle}%");
    let audit = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM audit_events WHERE org_id = $1 AND detail::text LIKE $2",
    )
    .bind(org_id)
    .bind(&pattern)
    .fetch_one(&state.pool)
    .await
    .expect("audit leak scan");
    let events = sqlx::query_scalar::<_, i64>(
        "SELECT count(*) FROM outbox_events WHERE org_id = $1 AND payload::text LIKE $2",
    )
    .bind(org_id)
    .bind(&pattern)
    .fetch_one(&state.pool)
    .await
    .expect("event leak scan");
    audit + events
}

#[tokio::test]
async fn payroll_adp_paydata_file_export_end_to_end() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    init_in_process_plugin_pool(&state).await;
    let slug = format!("payroll-adp-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "ADP Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let period_from = "2026-03-02";
    let period_to = "2026-03-06";

    // --- provider catalog --------------------------------------------------
    let providers = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/providers",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let adp = providers["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["key"] == json!("adp"))
        .expect("ADP provider listed");
    assert_eq!(
        adp["display_name"],
        json!("ADP Workforce Now (Paydata file)")
    );
    assert_eq!(adp["handoff_mode"], json!("file_artifact"));
    assert_eq!(adp["secret_fields"], json!([]));
    assert_eq!(adp["worker_identifier_label"], json!("ADP File #"));
    assert_eq!(adp["supports_connection_test"], json!(true));
    assert_eq!(adp["supports_mapping_validation"], json!(true));
    assert_eq!(adp["supports_status_reconciliation"], json!(false));
    assert_eq!(adp["bundled"], json!(true));
    let fields = adp["settings_fields"].as_array().expect("settings fields");
    let field_keys: Vec<&str> = fields
        .iter()
        .map(|field| field["key"].as_str().expect("field key"))
        .collect();
    assert_eq!(field_keys, vec!["company_code", "batch_id", "pay_number"]);
    assert_eq!(fields[0]["required"], json!(true));
    assert_eq!(fields[0]["uppercase"], json!(true));
    assert_eq!(fields[0]["min_len"], json!(3));
    assert_eq!(fields[0]["max_len"], json!(3));
    assert_eq!(fields[2]["default"], json!("1"));

    // --- settings create validation and normalization ---------------------
    let missing_company = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "adp",
            "label": "ADP Workforce Now",
            "settings": {},
        })),
    )
    .await;
    assert_eq!(missing_company.status(), 422, "company_code required");
    let unknown_setting = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "adp",
            "label": "ADP Workforce Now",
            "settings": { "company_code": "ab1", "unknown": "x" },
        })),
    )
    .await;
    assert_eq!(unknown_setting.status(), 422, "unknown setting refused");
    let short_company = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "adp",
            "label": "ADP Workforce Now",
            "settings": { "company_code": "ab" },
        })),
    )
    .await;
    assert_eq!(short_company.status(), 422, "company_code length checked");

    let create_conn = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "adp",
            "label": "ADP Workforce Now",
            "settings": { "company_code": "ab1" },
        })),
    )
    .await;
    assert_eq!(create_conn.status(), 200, "create ADP connection");
    let conn = body_json(create_conn).await;
    let conn_id = conn["id"].as_str().expect("connection id").to_string();
    assert_eq!(conn["provider_key"], json!("adp"));
    assert_eq!(
        conn["provider_name"],
        json!("ADP Workforce Now (Paydata file)")
    );
    assert_eq!(conn["settings"]["company_code"], json!("AB1"));
    assert_eq!(conn["settings"]["pay_number"], json!("1"));
    assert_eq!(conn["secrets_set"], json!([]));
    assert_eq!(conn["secrets_unreadable"], json!(false));
    let adp_installs: Vec<String> =
        sqlx::query_scalar(
            "SELECT c.slug FROM plugin_installs i JOIN plugin_catalog c ON c.id = i.catalog_id WHERE i.org_id = $1",
        )
            .bind(org_id)
            .fetch_all(&state.pool)
            .await
            .expect("ADP plugin installs");
    assert_eq!(
        adp_installs,
        vec!["adp-payroll".to_string()],
        "the first ADP connection provisions only the bundled ADP plugin"
    );

    let test_conn = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/connections/{conn_id}/test"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(test_conn.status(), 200, "test ADP connection");
    let tested = body_json(test_conn).await;
    assert_eq!(tested["ok"], json!(true));
    assert_eq!(tested["status"], json!("connected"));
    assert_eq!(tested["account"], json!(null));
    assert!(
        tested["detail"]
            .as_str()
            .unwrap_or("")
            .contains("no network call"),
        "test: {tested}"
    );

    let bad_update = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "settings": { "company_code": "ABCD" } })),
    )
    .await;
    assert_eq!(bad_update.status(), 422, "update validation runs");
    let update_conn = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/org/payroll/connections/{conn_id}"),
        Some(&owner),
        Some(json!({
            "settings": {
                "company_code": "ab1",
                "batch_id": "pb01",
                "pay_number": "2",
            },
        })),
    )
    .await;
    assert_eq!(update_conn.status(), 200, "update ADP settings");
    let updated = body_json(update_conn).await;
    assert_eq!(updated["settings"]["company_code"], json!("AB1"));
    assert_eq!(updated["settings"]["batch_id"], json!("pb01"));
    assert_eq!(updated["settings"]["pay_number"], json!("2"));

    // --- approved entries: 90 min regular + 45 min extra code -------------
    let _regular = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        fixed_utc(2026, 3, 2, 9),
        90,
        true,
        Some("remote"),
        "approved",
    )
    .await;
    let _extra = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        fixed_utc(2026, 3, 3, 9),
        45,
        true,
        Some("afterhours"),
        "approved",
    )
    .await;

    // --- no mappings -> held with itemised refusal -------------------------
    let held = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let held_id = held["id"].as_str().expect("held run id").to_string();
    assert_eq!(held["status"], json!("held"));
    assert_eq!(held["error_code"], json!("mapping_incomplete"));
    assert_eq!(held["has_artifact"], json!(false));
    assert_eq!(
        held["refusal"]["unmapped_workers"][0]["user_id"],
        json!(owner_user_id.to_string())
    );
    assert_eq!(
        held["refusal"]["unmapped_workers"][0]["minutes"],
        json!(135)
    );
    let unmapped_codes: Vec<&str> = held["refusal"]["unmapped_pay_codes"]
        .as_array()
        .expect("unmapped codes")
        .iter()
        .map(|code| code["source_key"].as_str().expect("source key"))
        .collect();
    assert!(unmapped_codes.contains(&"remote"));
    assert!(unmapped_codes.contains(&"afterhours"));
    assert_eq!(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{held_id}/submit"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await
        .status(),
        409,
        "file-only held run cannot be submitted"
    );
    assert_eq!(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{held_id}/artifact"),
            Some(&owner),
            None,
        )
        .await
        .status(),
        404,
        "held run has no artifact"
    );

    // --- mapping save validation ------------------------------------------
    let bad_file_number = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "=1+1" })),
    )
    .await;
    assert_eq!(
        bad_file_number.status(),
        422,
        "unsafe File # refused on save"
    );
    let bad_earning_code = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/remote"),
        Some(&owner),
        Some(json!({ "provider_pay_code": "=1+1" })),
    )
    .await;
    assert_eq!(
        bad_earning_code.status(),
        422,
        "unsafe earning code refused on save"
    );

    // --- duplicate File # holds the run in provider validation ------------
    let (_tech_token, tech_id) = invite_with_role_and_id(&app, &owner, "technician").await;
    for (path, body) in [
        (
            format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
            json!({ "provider_worker_id": "000104" }),
        ),
        (
            format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{tech_id}"),
            json!({ "provider_worker_id": "000104" }),
        ),
        (
            format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/remote"),
            json!({ "provider_pay_code": "R" }),
        ),
        (
            format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/afterhours"),
            json!({ "provider_pay_code": "TRAVEL" }),
        ),
    ] {
        let response = send(
            &app,
            axum::http::Method::PUT,
            &path,
            Some(&owner),
            Some(body),
        )
        .await;
        assert_eq!(response.status(), 200, "mapping save {path}");
    }
    let duplicate = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{held_id}/retry"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await,
    )
    .await;
    let duplicate_id = duplicate["id"]
        .as_str()
        .expect("duplicate run id")
        .to_string();
    assert_eq!(duplicate["status"], json!("held"));
    assert_eq!(duplicate["error_code"], json!("provider_mapping_rejected"));
    let duplicate_detail = duplicate["error_detail"].as_str().unwrap_or("");
    assert!(
        duplicate_detail.contains("assigned to multiple workers"),
        "detail: {duplicate_detail}"
    );
    assert!(
        duplicate_detail.contains("000104"),
        "detail: {duplicate_detail}"
    );

    // Fix the duplicate mapping and retry into a ready run.
    let fix_tech = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{tech_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "000105" })),
    )
    .await;
    assert_eq!(fix_tech.status(), 200, "fix duplicate File #");
    let ready = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{duplicate_id}/retry"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await,
    )
    .await;
    let ready_id = ready["id"].as_str().expect("ready run id").to_string();
    assert_eq!(ready["status"], json!("ready"), "ready: {ready}");
    assert_eq!(ready["has_artifact"], json!(true));
    assert_eq!(ready["artifact_filename"], json!("PRAB1EPI.csv"));
    assert_eq!(ready["total_minutes"], json!(135));
    assert_eq!(ready["total_entries"], json!(2));
    let hash_one = ready["content_hash"]
        .as_str()
        .expect("content hash")
        .to_string();
    assert_eq!(hash_one.len(), 64);

    // --- deterministic artifact + authenticated download -------------------
    let (sha, content_type, bytes) = artifact_download(&app, &owner, &ready_id).await;
    assert_eq!(sha, hash_one);
    assert!(
        content_type.starts_with("text/csv"),
        "content type: {content_type}"
    );
    assert_eq!(core_payroll::artifact_sha256(&bytes), hash_one);
    let expected_csv = concat!(
        "Co Code,Batch ID,File #,Pay#,Regular Hours,O/T Hours,Hours 3 Code,Hours 3 Amount,Hours 4 Code,Hours 4 Amount\n",
        "AB1,pb01,000104,2,1.50,,TRAVEL,0.75,,\n"
    );
    assert_eq!(
        String::from_utf8(bytes.clone()).expect("utf8"),
        expected_csv
    );
    assert_eq!(
        count_audit(&state, org_id, "payroll.export_downloaded").await,
        1
    );
    assert_eq!(
        count_event(&state, org_id, "payroll.export_downloaded").await,
        1
    );
    assert!(count_audit(&state, org_id, "payroll.export_created").await >= 3);
    assert!(count_event(&state, org_id, "payroll.export_created").await >= 3);
    assert!(count_audit(&state, org_id, "payroll.mapping_updated").await >= 4);

    // --- permissions and cross-org refusal ---------------------------------
    let technician = invite_with_role(&app, &owner, "technician").await;
    for (method, url, body) in [
        (
            axum::http::Method::GET,
            format!("/api/v1/org/payroll/runs/{ready_id}/artifact"),
            None,
        ),
        (
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs".to_string(),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        ),
    ] {
        let response = send(&app, method, &url, Some(&technician), body).await;
        assert_eq!(response.status(), 403, "technician refused {url}");
    }
    let slug_b = format!("payroll-adp-b-{}", Uuid::now_v7().simple());
    let owner_b = register_org(&app, "Other ADP Co", &slug_b).await["access_token"]
        .as_str()
        .expect("token b")
        .to_string();
    for url in [
        format!("/api/v1/org/payroll/runs/{ready_id}"),
        format!("/api/v1/org/payroll/runs/{ready_id}/artifact"),
        format!(
            "/api/v1/org/payroll/preview?connection_id={conn_id}&period_from={period_from}&period_to={period_to}"
        ),
    ] {
        let response = send(&app, axum::http::Method::GET, &url, Some(&owner_b), None).await;
        assert_eq!(response.status(), 404, "cross-org read refused {url}");
    }
    let cross_write = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
        Some(&owner_b),
        Some(json!({ "provider_worker_id": "HIJACK" })),
    )
    .await;
    assert_eq!(cross_write.status(), 404, "cross-org mapping write refused");

    // --- re-export creates a new version with a diff -----------------------
    let _more = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        fixed_utc(2026, 3, 4, 9),
        30,
        true,
        Some("remote"),
        "approved",
    )
    .await;
    let reexport = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let reexport_id = reexport["id"].as_str().expect("reexport id").to_string();
    assert_eq!(reexport["status"], json!("ready"));
    assert_eq!(
        reexport["run_version"],
        json!(ready["run_version"].as_i64().unwrap() + 1)
    );
    assert_eq!(reexport["previous_run_id"], json!(ready_id));
    assert_eq!(reexport["total_minutes"], json!(165));
    assert_eq!(reexport["diff"]["added_entries"], json!(1));
    assert_eq!(reexport["diff"]["minutes_delta"], json!(30));
    assert_eq!(reexport["diff"]["before_total_minutes"], json!(135));
    assert_eq!(reexport["diff"]["after_total_minutes"], json!(165));
    assert_ne!(reexport["content_hash"], json!(hash_one));

    let old_run = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{ready_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(old_run["total_minutes"], json!(135));
    assert_eq!(old_run["content_hash"], json!(hash_one));
    let (old_sha, _, old_bytes) = artifact_download(&app, &owner, &ready_id).await;
    assert_eq!(old_sha, hash_one);
    assert_eq!(old_bytes, bytes, "old artifact stays immutable");

    let (new_sha, _, new_bytes) = artifact_download(&app, &owner, &reexport_id).await;
    let new_hash = reexport["content_hash"].as_str().expect("new hash");
    assert_eq!(new_sha, new_hash);
    assert_eq!(core_payroll::artifact_sha256(&new_bytes), new_hash);
    let expected_reexport = concat!(
        "Co Code,Batch ID,File #,Pay#,Regular Hours,O/T Hours,Hours 3 Code,Hours 3 Amount,Hours 4 Code,Hours 4 Amount\n",
        "AB1,pb01,000104,2,2.00,,TRAVEL,0.75,,\n"
    );
    assert_eq!(
        String::from_utf8(new_bytes).expect("utf8"),
        expected_reexport
    );
}

#[tokio::test]
async fn payroll_deel_api_export_with_dev_stub_end_to_end() {
    let (state, app) = test_state_with(|config| config.dev_tools = true).await;
    init_in_process_plugin_pool(&state).await;
    let slug = format!("payroll-deel-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Deel Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let (org_id, owner_user_id) = me_org_and_user(&app, &owner).await;
    let ticket_id = create_ticket(&app, &owner).await;
    let period_from = "2026-03-02";
    let period_to = "2026-03-06";
    let token = "deel-test-token-value-9f3a";

    // --- provider catalog --------------------------------------------------
    let providers = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/providers",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let deel = providers["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["key"] == json!("deel"))
        .expect("Deel provider listed");
    assert_eq!(deel["display_name"], json!("Deel"));
    assert_eq!(deel["handoff_mode"], json!("api_submission"));
    assert_eq!(deel["secret_fields"], json!(["api_token"]));
    assert_eq!(deel["worker_identifier_label"], json!("Deel contract ID"));
    assert_eq!(deel["supports_connection_test"], json!(true));
    assert_eq!(deel["supports_mapping_validation"], json!(true));
    assert_eq!(deel["supports_status_reconciliation"], json!(true));
    assert_eq!(deel["bundled"], json!(true));
    assert_eq!(deel["settings_fields"], json!([]));
    let pay_types: Vec<&str> = deel["pay_types"]
        .as_array()
        .expect("pay types")
        .iter()
        .map(|pay_type| pay_type["code"].as_str().expect("pay type code"))
        .collect();
    assert_eq!(
        pay_types,
        vec![
            "REGULAR",
            "OVERTIME",
            "ON_CALL",
            "KEEP_IN_TOUCH",
            "DAY_TRACKING"
        ]
    );

    // --- connection create, secret sealing and validation ------------------
    let unknown_secret = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "deel",
            "label": "Deel",
            "settings": { "fixture_mode": "succeed" },
            "secrets": { "api_token": token, "extra": "nope" },
        })),
    )
    .await;
    assert_eq!(unknown_secret.status(), 422, "unknown secret field refused");
    let create_conn = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/payroll/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "deel",
            "label": "Deel sandbox",
            "base_url": "https://api-staging.letsdeel.com/rest",
            "settings": { "fixture_mode": "succeed" },
            "secrets": { "api_token": token },
        })),
    )
    .await;
    assert_eq!(create_conn.status(), 200, "create Deel connection");
    let conn = body_json(create_conn).await;
    let conn_id = conn["id"].as_str().expect("connection id").to_string();
    assert_eq!(conn["provider_key"], json!("deel"));
    assert_eq!(conn["provider_name"], json!("Deel"));
    assert_eq!(conn["secrets_set"], json!(["api_token"]));
    assert_eq!(conn["secrets_unreadable"], json!(false));
    assert_eq!(
        conn["base_url"],
        json!("https://api-staging.letsdeel.com/rest")
    );
    assert!(
        !conn.to_string().contains(token),
        "connection view must not leak api_token"
    );
    let deel_installs: Vec<String> =
        sqlx::query_scalar(
            "SELECT c.slug FROM plugin_installs i JOIN plugin_catalog c ON c.id = i.catalog_id WHERE i.org_id = $1",
        )
            .bind(org_id)
            .fetch_all(&state.pool)
            .await
            .expect("Deel plugin installs");
    assert_eq!(
        deel_installs,
        vec!["deel-payroll".to_string()],
        "the first Deel connection provisions only the bundled Deel plugin"
    );

    let test_conn = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/connections/{conn_id}/test"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(test_conn.status(), 200, "test Deel connection");
    let tested = body_json(test_conn).await;
    assert_eq!(tested["ok"], json!(true), "tested: {tested}");
    assert_eq!(tested["status"], json!("connected"));
    assert_eq!(
        tested["account"],
        json!("Deel stub organization (org-deel-stub)")
    );
    assert!(
        !tested.to_string().contains(token),
        "connection test must not leak api_token"
    );

    // --- mapping save validation ------------------------------------------
    let bad_contract = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "contract/bad" })),
    )
    .await;
    assert_eq!(
        bad_contract.status(),
        422,
        "unsafe contract ID refused on save"
    );
    let bad_shift_type = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/remote"),
        Some(&owner),
        Some(json!({ "provider_pay_code": "DOUBLE" })),
    )
    .await;
    assert_eq!(
        bad_shift_type.status(),
        422,
        "unsupported shift type refused"
    );

    // --- approved entries --------------------------------------------------
    let _owner_regular = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        fixed_utc(2026, 3, 2, 9),
        90,
        true,
        Some("remote"),
        "approved",
    )
    .await;
    let _owner_overtime = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        fixed_utc(2026, 3, 2, 14),
        30,
        true,
        Some("afterhours"),
        "approved",
    )
    .await;
    let (_tech_token, tech_id) = invite_with_role_and_id(&app, &owner, "technician").await;
    let _tech_regular = insert_entry(
        &state,
        org_id,
        ticket_id,
        tech_id,
        fixed_utc(2026, 3, 2, 10),
        30,
        true,
        Some("remote"),
        "approved",
    )
    .await;

    // --- no mappings -> held with itemised refusal -------------------------
    let held = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let held_id = held["id"].as_str().expect("held run id").to_string();
    assert_eq!(held["status"], json!("held"));
    assert_eq!(held["error_code"], json!("mapping_incomplete"));
    assert_eq!(held["has_artifact"], json!(false));
    assert_eq!(
        held["refusal"]["unmapped_workers"]
            .as_array()
            .expect("unmapped workers")
            .len(),
        2
    );
    let unmapped_codes: Vec<&str> = held["refusal"]["unmapped_pay_codes"]
        .as_array()
        .expect("unmapped codes")
        .iter()
        .map(|code| code["source_key"].as_str().expect("source key"))
        .collect();
    assert!(unmapped_codes.contains(&"remote"));
    assert!(unmapped_codes.contains(&"afterhours"));

    // --- duplicate contract holds the run in provider validation ----------
    for (path, body) in [
        (
            format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
            json!({ "provider_worker_id": "contract-ada-01" }),
        ),
        (
            format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{tech_id}"),
            json!({ "provider_worker_id": "contract-ada-01" }),
        ),
        (
            format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/remote"),
            json!({ "provider_pay_code": "REGULAR" }),
        ),
        (
            format!("/api/v1/org/payroll/connections/{conn_id}/pay-code-mappings/afterhours"),
            json!({ "provider_pay_code": "OVERTIME" }),
        ),
    ] {
        let response = send(
            &app,
            axum::http::Method::PUT,
            &path,
            Some(&owner),
            Some(body),
        )
        .await;
        assert_eq!(response.status(), 200, "mapping save {path}");
    }
    let duplicate = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{held_id}/retry"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await,
    )
    .await;
    let duplicate_id = duplicate["id"]
        .as_str()
        .expect("duplicate run id")
        .to_string();
    assert_eq!(duplicate["status"], json!("held"));
    assert_eq!(duplicate["error_code"], json!("provider_mapping_rejected"));
    let duplicate_detail = duplicate["error_detail"].as_str().unwrap_or("");
    assert!(
        duplicate_detail.contains("mapped to 2 workers"),
        "detail: {duplicate_detail}"
    );
    assert!(
        duplicate_detail.contains("contract-ada-01"),
        "detail: {duplicate_detail}"
    );

    let fix_tech = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{tech_id}"),
        Some(&owner),
        Some(json!({ "provider_worker_id": "contract-bob-02" })),
    )
    .await;
    assert_eq!(fix_tech.status(), 200, "fix duplicate contract");
    let ready = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{duplicate_id}/retry"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await,
    )
    .await;
    let ready_id = ready["id"].as_str().expect("ready run id").to_string();
    assert_eq!(ready["status"], json!("ready"), "ready: {ready}");
    assert_eq!(ready["has_artifact"], json!(true));
    assert_eq!(
        ready["artifact_filename"],
        json!("deel-payroll-2026-03-02-to-2026-03-06.json")
    );
    assert_eq!(ready["total_minutes"], json!(150));
    assert_eq!(ready["total_entries"], json!(3));
    let hash_one = ready["content_hash"]
        .as_str()
        .expect("content hash")
        .to_string();
    assert_eq!(hash_one.len(), 64);

    // --- deterministic request-plan artifact and download ------------------
    let (sha, content_type, bytes) = artifact_download(&app, &owner, &ready_id).await;
    assert_eq!(sha, hash_one);
    assert!(
        content_type.starts_with("application/json"),
        "content type: {content_type}"
    );
    assert_eq!(core_payroll::artifact_sha256(&bytes), hash_one);
    let artifact_text = String::from_utf8(bytes.clone()).expect("utf8 artifact");
    assert!(
        !artifact_text.contains(token),
        "artifact must not contain api_token"
    );
    let plan: serde_json::Value = serde_json::from_str(&artifact_text).expect("json plan");
    assert_eq!(plan["provider"], json!("deel"));
    assert_eq!(plan["api_version"], json!("2026-01-01"));
    assert_eq!(plan["period"]["from"], json!(period_from));
    assert_eq!(plan["period"]["to"], json!(period_to));
    assert_eq!(plan["period"]["timezone"], json!("UTC"));
    let requests = plan["requests"].as_array().expect("requests");
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0]["data"]["contract_id"], json!("contract-ada-01"));
    assert_eq!(requests[0]["data"]["date"], json!("2026-03-02"));
    assert_eq!(requests[0]["data"]["type"], json!("OVERTIME"));
    assert_eq!(requests[0]["data"]["worked_hours"], json!(0.5));
    assert_eq!(requests[1]["data"]["contract_id"], json!("contract-ada-01"));
    assert_eq!(requests[1]["data"]["type"], json!("REGULAR"));
    assert_eq!(requests[1]["data"]["worked_hours"], json!(1.5));
    assert_eq!(requests[2]["data"]["contract_id"], json!("contract-bob-02"));
    assert_eq!(requests[2]["data"]["type"], json!("REGULAR"));
    assert_eq!(requests[2]["data"]["worked_hours"], json!(0.5));
    for request in requests {
        assert_eq!(request["data"]["status"], json!("APPROVED"));
    }
    assert_eq!(
        count_audit(&state, org_id, "payroll.export_downloaded").await,
        1
    );
    assert_eq!(
        count_event(&state, org_id, "payroll.export_downloaded").await,
        1
    );

    let connections = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/org/payroll/connections",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert!(
        !connections.to_string().contains(token),
        "connection list must not leak api_token"
    );

    // --- stub submit, succeeded status and provider reference --------------
    let submit = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{ready_id}/submit"),
        Some(&owner),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(submit.status(), 200, "submit Deel run");
    let submitted = body_json(submit).await;
    assert_eq!(
        submitted["status"],
        json!("succeeded"),
        "submitted: {submitted}"
    );
    assert_eq!(submitted["content_hash"], json!(hash_one));
    assert!(submitted["submitted_at"].is_string());
    let reference = submitted["provider_reference"]
        .as_str()
        .expect("provider reference")
        .to_string();
    let shift_ids: Vec<&str> = reference.split(',').collect();
    assert_eq!(shift_ids.len(), 3, "reference: {reference}");
    for shift_id in &shift_ids {
        assert!(shift_id.starts_with("stub-"), "shift id: {shift_id}");
    }
    assert!(
        !submitted.to_string().contains(token),
        "submission response must not leak api_token"
    );
    assert!(count_audit(&state, org_id, "payroll.export_submitted").await >= 1);
    assert!(count_event(&state, org_id, "payroll.export_state_changed").await >= 1);

    // A fresh key on a succeeded run is a no-op and does not submit again.
    let resubmit = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{ready_id}/submit"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await,
    )
    .await;
    assert_eq!(resubmit["status"], json!("succeeded"));
    assert_eq!(resubmit["provider_reference"], json!(reference));
    assert_eq!(
        count_audit(&state, org_id, "payroll.export_submitted").await,
        1,
        "succeeded resubmit does not call submit again"
    );

    // Same-run reconciliation: a submitted run with a reference fetches shift
    // status through the dev stub and settles to succeeded without a new POST.
    sqlx::query(
        "UPDATE payroll_export_runs SET status = 'submitted' WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(Uuid::parse_str(&ready_id).expect("run uuid"))
    .execute(&state.pool)
    .await
    .expect("simulate submitted run");
    let reconciled = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/org/payroll/runs/{ready_id}/submit"),
            Some(&owner),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        )
        .await,
    )
    .await;
    assert_eq!(
        reconciled["status"],
        json!("succeeded"),
        "reconciled: {reconciled}"
    );
    assert_eq!(reconciled["provider_reference"], json!(reference));

    // --- permissions and cross-org refusal ---------------------------------
    let technician = invite_with_role(&app, &owner, "technician").await;
    for (method, url, body) in [
        (
            axum::http::Method::GET,
            format!("/api/v1/org/payroll/runs/{ready_id}/artifact"),
            None,
        ),
        (
            axum::http::Method::POST,
            format!("/api/v1/org/payroll/runs/{ready_id}/submit"),
            Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
        ),
        (
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs".to_string(),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        ),
    ] {
        let response = send(&app, method, &url, Some(&technician), body).await;
        assert_eq!(response.status(), 403, "technician refused {url}");
    }
    let slug_b = format!("payroll-deel-b-{}", Uuid::now_v7().simple());
    let owner_b = register_org(&app, "Other Deel Co", &slug_b).await["access_token"]
        .as_str()
        .expect("token b")
        .to_string();
    for url in [
        format!("/api/v1/org/payroll/runs/{ready_id}"),
        format!("/api/v1/org/payroll/runs/{ready_id}/artifact"),
        format!(
            "/api/v1/org/payroll/preview?connection_id={conn_id}&period_from={period_from}&period_to={period_to}"
        ),
    ] {
        let response = send(&app, axum::http::Method::GET, &url, Some(&owner_b), None).await;
        assert_eq!(response.status(), 404, "cross-org read refused {url}");
    }
    let cross_submit = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/org/payroll/runs/{ready_id}/submit"),
        Some(&owner_b),
        Some(json!({ "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(cross_submit.status(), 404, "cross-org submit refused");
    let cross_write = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/org/payroll/connections/{conn_id}/worker-mappings/{owner_user_id}"),
        Some(&owner_b),
        Some(json!({ "provider_worker_id": "contract-hijack" })),
    )
    .await;
    assert_eq!(cross_write.status(), 404, "cross-org mapping write refused");

    // --- re-export creates a new version with a diff -----------------------
    let _more = insert_entry(
        &state,
        org_id,
        ticket_id,
        owner_user_id,
        fixed_utc(2026, 3, 3, 9),
        60,
        true,
        Some("remote"),
        "approved",
    )
    .await;
    let reexport = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/payroll/runs",
            Some(&owner),
            Some(json!({
                "connection_id": conn_id,
                "period_from": period_from,
                "period_to": period_to,
                "timezone": "UTC",
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let reexport_id = reexport["id"].as_str().expect("reexport id").to_string();
    assert_eq!(reexport["status"], json!("ready"));
    assert_eq!(
        reexport["run_version"],
        json!(ready["run_version"].as_i64().unwrap() + 1)
    );
    assert_eq!(reexport["previous_run_id"], json!(ready_id));
    assert_eq!(reexport["total_minutes"], json!(210));
    assert_eq!(reexport["diff"]["added_entries"], json!(1));
    assert_eq!(reexport["diff"]["minutes_delta"], json!(60));
    assert_eq!(reexport["diff"]["before_total_minutes"], json!(150));
    assert_eq!(reexport["diff"]["after_total_minutes"], json!(210));
    assert_ne!(reexport["content_hash"], json!(hash_one));

    let old_run = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/org/payroll/runs/{ready_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(old_run["total_minutes"], json!(150));
    assert_eq!(old_run["content_hash"], json!(hash_one));
    let (old_sha, _, old_bytes) = artifact_download(&app, &owner, &ready_id).await;
    assert_eq!(old_sha, hash_one);
    assert_eq!(old_bytes, bytes, "old artifact stays immutable");

    let (new_sha, _, new_bytes) = artifact_download(&app, &owner, &reexport_id).await;
    let new_hash = reexport["content_hash"].as_str().expect("new hash");
    assert_eq!(new_sha, new_hash);
    assert_eq!(core_payroll::artifact_sha256(&new_bytes), new_hash);
    let new_plan: serde_json::Value =
        serde_json::from_slice(&new_bytes).expect("reexport json plan");
    let new_requests = new_plan["requests"].as_array().expect("requests");
    assert_eq!(new_requests.len(), 4);
    assert!(new_requests.iter().any(|request| {
        request["data"]["contract_id"] == json!("contract-ada-01")
            && request["data"]["date"] == json!("2026-03-03")
            && request["data"]["type"] == json!("REGULAR")
            && request["data"]["worked_hours"] == json!(1)
    }));

    // --- no credential value in audit rows or domain events ----------------
    assert_eq!(
        secret_leak_count(&state, org_id, token).await,
        0,
        "api_token must not appear in audit detail or outbox payloads"
    );
}
