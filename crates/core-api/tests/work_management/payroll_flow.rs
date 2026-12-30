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
use axum::Router;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use serde_json::json;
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
    sqlx::query(
        "INSERT INTO time_entries
             (id, org_id, ticket_id, user_id, started_at, ended_at, minutes, billable,
              notes, work_type, approval_status)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(id)
    .bind(org_id)
    .bind(ticket_id)
    .bind(user_id)
    .bind(started_at)
    .bind(started_at + Duration::minutes(minutes))
    .bind(minutes as i32)
    .bind(billable)
    .bind("payroll test entry")
    .bind(work_type)
    .bind(approval_status)
    .execute(&state.pool)
    .await
    .expect("insert time entry");
    id
}

async fn count_audit(state: &AppState, org_id: Uuid, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE org_id = $1 AND action = $2")
        .bind(org_id)
        .bind(action)
        .fetch_one(&state.pool)
        .await
        .expect("audit count")
}

async fn count_event(state: &AppState, org_id: Uuid, event_type: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM outbox_events WHERE org_id = $1 AND event_type = $2")
        .bind(org_id)
        .bind(event_type)
        .fetch_one(&state.pool)
        .await
        .expect("event count")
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
    sqlx::query(
        "UPDATE payroll_provider_connections SET sealed_secrets = $3 WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(Uuid::parse_str(&stub_conn_id).unwrap())
    .bind(vec![0_u8, 1, 2, 3, 4, 5, 6, 7])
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
