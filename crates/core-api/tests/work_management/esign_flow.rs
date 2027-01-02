//! E-signature HTTP flow (issue #406).
//!
//! Drives the real router against Postgres without live network: bundled
//! Dropbox Sign provisioning and reserved slug, sealed write-only connection
//! credentials and fail-closed unreadable state, config-version retest gate,
//! connection test against a blocked egress host, webhook token rotation,
//! scanned temp PDF upload, immutable snapshot with idempotent create,
//! void/sync behavior, public webhook signature/replay/conflict handling and
//! the opt-in metadata-only export policy.

use crate::common::{body_json, register_org as common_register_org, send, test_state};
use axum::Router;
use core_api::state::AppState;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

async fn register_org(app: &Router, slug: &str) -> String {
    common_register_org(app, "Esign Co", &slug).await["access_token"]
        .as_str()
        .expect("access token")
        .to_string()
}

async fn me_org_and_user(app: &Router, token: &str) -> (Uuid, Uuid, Value) {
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
        body,
    )
}

async fn invite_technician(app: &Router, owner: &str) -> String {
    let email = format!("tech-{}@test.local", Uuid::now_v7().simple());
    let invite = body_json(
        send(
            app,
            axum::http::Method::POST,
            "/api/v1/org/users",
            Some(owner),
            Some(json!({
                "email": email,
                "display_name": "Tech",
                "role": "technician",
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

async fn send_raw(
    app: &Router,
    method: axum::http::Method,
    uri: &str,
    headers: &[(&str, String)],
    body: Vec<u8>,
) -> axum::response::Response {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, value.clone());
    }
    let request = builder
        .body(axum::body::Body::from(body))
        .expect("request build");
    app.clone().oneshot(request).await.expect("dispatch")
}

async fn count_audit(state: &AppState, org_id: Uuid, action: &str) -> i64 {
    sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM audit_events WHERE org_id = $1 AND action = $2"#,
        org_id,
        action,
    )
    .fetch_one(&state.pool)
    .await
    .expect("audit count")
}

async fn create_connection(app: &Router, owner: &str, label: &str) -> Value {
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/v1/esign/connections",
        Some(owner),
        Some(json!({
            "provider_key": "dropbox_sign",
            "label": label,
            "base_url": "https://blocked.invalid/v3",
            "settings": { "test_mode": true },
            "secrets": [
                { "name": "api_key", "value": "sk-live-secret-value" },
                { "name": "webhook_secret", "value": "whsec-test-value" }
            ],
        })),
    )
    .await;
    let status = response.status();
    let body = body_json(response).await;
    assert_eq!(status, 200, "create connection: {body}");
    body
}

async fn upload_pdf(app: &Router, owner: &str) -> Value {
    let pdf = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n".to_vec();
    let response = send_raw(
        app,
        axum::http::Method::POST,
        "/api/v1/esign/uploads",
        &[
            ("authorization", format!("Bearer {owner}")),
            ("x-filename", "quote.pdf".into()),
            ("content-type", "application/pdf".into()),
        ],
        pdf,
    )
    .await;
    let status = response.status();
    let body = body_json(response).await;
    assert_eq!(status, 200, "upload pdf: {body}");
    body
}

async fn create_request(
    app: &Router,
    owner: &str,
    connection_id: &str,
    temp_upload_id: &str,
    idempotency_key: Option<&str>,
) -> (u16, Value) {
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/v1/esign/requests",
        Some(owner),
        Some(json!({
            "connection_id": connection_id,
            "source": { "kind": "temp_upload", "temp_upload_id": temp_upload_id },
            "subject": "Please sign the quote",
            "message": "Review and sign.",
            "recipients": [
                { "name": "Client Signer", "email": "signer@example.test", "role": "signer", "routing_order": 1 }
            ],
            "idempotency_key": idempotency_key,
            "send_now": false,
        })),
    )
    .await;
    let status = response.status().as_u16();
    (status, body_json(response).await)
}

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

#[tokio::test]
async fn esign_foundation_flow() {
    let (state, app) = test_state().await;
    init_in_process_plugin_pool(&state).await;
    let slug = format!("esign-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, &slug).await;
    let (org_id, _owner_id, me) = me_org_and_user(&app, &owner).await;
    let permissions = me["permissions"].as_array().expect("permissions");
    assert!(permissions.iter().any(|p| p == "esign:read"));
    assert!(permissions.iter().any(|p| p == "esign:manage"));

    // A technician without esign grants is refused and sees no connections.
    let tech = invite_technician(&app, &owner).await;
    let denied = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/esign/connections",
        Some(&tech),
        None,
    )
    .await;
    assert_eq!(denied.status(), 403, "technician lacks esign:read");

    // Provider catalogue carries the bundled Dropbox Sign descriptor.
    let catalog = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/esign/providers",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert!(
        catalog["providers"]
            .as_array()
            .expect("providers")
            .iter()
            .any(|p| p["key"] == "dropbox_sign" && p["bundled"] == true),
        "bundled provider is listed: {catalog}"
    );

    // The bundled slug is reserved from workspace publishing.
    let reserved = send(
        &app,
        axum::http::Method::POST,
        "/api/plugins/catalog",
        Some(&owner),
        Some(json!({
            "slug": "dropbox-sign",
            "name": "Hijack",
            "description": "reserved",
            "publisher": "test",
            "version": "1.0.0",
            "manifest": {
                "name": "Hijack",
                "version": "1.0.0",
                "interface_version": 2,
                "description": "reserved",
                "capabilities": ["esign.providers"]
            }
        })),
    )
    .await;
    assert_eq!(reserved.status(), 409, "reserved slug is refused");

    // --- connection CRUD, write-only creds, retest gate ---------------------
    let connection = create_connection(&app, &owner, "Dropbox Sign main").await;
    let connection_id = connection["id"]
        .as_str()
        .expect("connection id")
        .to_string();
    assert_eq!(connection["secrets_configured"], json!(true));
    assert_eq!(
        connection["secrets_set"],
        json!(["api_key", "webhook_secret"])
    );
    assert_eq!(connection["retest_required"], json!(true));
    assert_eq!(connection["status"], json!("unconfigured"));
    assert!(
        !connection.to_string().contains("sk-live-secret-value")
            && !connection.to_string().contains("whsec-test-value"),
        "credential values never leave the server"
    );
    assert_eq!(
        count_audit(&state, org_id, "esign.connection_created").await,
        1
    );

    // One connection per provider per organization.
    let duplicate = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/esign/connections",
        Some(&owner),
        Some(json!({
            "provider_key": "dropbox_sign",
            "label": "Second",
            "secrets": [
                { "name": "api_key", "value": "other" },
                { "name": "webhook_secret", "value": "other" }
            ],
        })),
    )
    .await;
    assert_eq!(duplicate.status(), 409, "duplicate provider connection");

    // Enabling before a passing test is refused.
    let enable = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/esign/connections/{connection_id}/enable"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        enable.status(),
        409,
        "enable requires a current passing test"
    );

    // Connection test against a host outside the consented egress scope fails
    // typed and makes no live network call.
    let tested = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/esign/connections/{connection_id}/test"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(tested.status(), 200, "test responds with a typed result");
    let tested_body = body_json(tested).await;
    assert_eq!(tested_body["result"]["ok"], json!(false));
    assert_eq!(
        tested_body["result"]["error_code"],
        json!("configuration_error"),
        "the blocked egress host is reported as a configuration error: {tested_body}"
    );
    assert_eq!(tested_body["connection"]["status"], json!("error"));
    assert_eq!(tested_body["connection"]["retest_required"], json!(true));
    assert_eq!(
        count_audit(&state, org_id, "esign.connection_tested").await,
        1
    );

    // Updating a label bumps config_version and keeps sending off.
    let patched = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/esign/connections/{connection_id}"),
        Some(&owner),
        Some(json!({ "label": "Dropbox Sign prod" })),
    )
    .await;
    assert_eq!(patched.status(), 200);
    let patched = body_json(patched).await;
    assert_eq!(patched["label"], json!("Dropbox Sign prod"));
    assert_eq!(patched["config_version"], json!(2));
    assert_eq!(patched["retest_required"], json!(true));

    // Rotate the webhook token; the URL is returned once and only the hash is
    // stored.
    let rotated = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/esign/connections/{connection_id}/rotate-webhook-token"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(rotated.status(), 200);
    let rotated = body_json(rotated).await;
    let webhook_token = rotated["token"].as_str().expect("token").to_string();
    assert_eq!(webhook_token.len(), 64);
    assert_eq!(
        rotated["webhook_path"],
        json!(format!("/api/v1/webhooks/esign/{webhook_token}"))
    );

    // --- temp upload + idempotent request snapshot --------------------------
    let uploaded = upload_pdf(&app, &owner).await;
    let upload_id = uploaded["id"].as_str().expect("upload id").to_string();
    assert_eq!(uploaded["scan_status"], json!("skipped"));
    assert_eq!(uploaded["filename"], json!("quote.pdf"));

    // An invalid recipient is rejected before any row is written.
    let invalid = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/esign/requests",
        Some(&owner),
        Some(json!({
            "connection_id": connection_id,
            "source": { "kind": "temp_upload", "temp_upload_id": upload_id },
            "subject": "x",
            "recipients": [],
            "send_now": false,
        })),
    )
    .await;
    assert_eq!(invalid.status(), 422, "at least one recipient is required");

    // Sending requires a tested connected connection; force the stored state
    // for a test that is about request creation, not the provider test.
    sqlx::query!(
        r#"UPDATE esign_provider_connections
            SET status = 'connected', tested_config_version = config_version, enabled = true
          WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&connection_id).expect("uuid"),
    )
    .execute(&state.pool)
    .await
    .expect("mark connection ready");

    let idem = format!("idem-{}", Uuid::now_v7());
    let (status, first) =
        create_request(&app, &owner, &connection_id, &upload_id, Some(&idem)).await;
    assert_eq!(status, 200, "create request: {first}");
    assert_eq!(first["status"], json!("created"));
    assert_eq!(first["snapshot_filename"], json!("quote.pdf"));
    assert_eq!(first["snapshot_sha256"], uploaded["sha256"]);
    let request_id = first["id"].as_str().expect("request id").to_string();
    assert_eq!(first["recipients"].as_array().expect("recipients").len(), 1);
    assert_eq!(
        first["files"][0]["kind"],
        json!("snapshot"),
        "snapshot file row recorded"
    );
    // The temp upload row is gone; the snapshot file owns the object.
    let temp_left: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM esign_temp_uploads WHERE org_id = $1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("temp count");
    assert_eq!(temp_left, 0);

    // Repeating the same idempotency key returns the same request.
    let (status, second) =
        create_request(&app, &owner, &connection_id, &upload_id, Some(&idem)).await;
    assert_eq!(status, 200, "idempotent create: {second}");
    assert_eq!(second["id"], first["id"]);

    // Reusing the key for a different request is a typed conflict.
    let reused = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/esign/requests",
        Some(&owner),
        Some(json!({
            "connection_id": connection_id,
            "source": { "kind": "temp_upload", "temp_upload_id": upload_id },
            "subject": "A different subject",
            "message": "Review and sign.",
            "recipients": [
                { "name": "Client Signer", "email": "signer@example.test", "role": "signer", "routing_order": 1 }
            ],
            "idempotency_key": idem,
            "send_now": false,
        })),
    )
    .await;
    assert_eq!(reused.status(), 409, "reused idempotency key refused");
    assert_eq!(
        body_json(reused).await["error"]["reason"],
        json!("idempotency_key_reused")
    );
    // The same key with an edited recipient is also refused rather than
    // reporting the first request as the edited attempt's success.
    let reused_recipient = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/esign/requests",
        Some(&owner),
        Some(json!({
            "connection_id": connection_id,
            "source": { "kind": "temp_upload", "temp_upload_id": upload_id },
            "subject": "Please sign the quote",
            "message": "Review and sign.",
            "recipients": [
                { "name": "Other Signer", "email": "other@example.test", "role": "signer", "routing_order": 1 }
            ],
            "idempotency_key": idem,
            "send_now": false,
        })),
    )
    .await;
    assert_eq!(
        reused_recipient.status(),
        409,
        "same key with edited recipients refused"
    );
    assert_eq!(
        body_json(reused_recipient).await["error"]["reason"],
        json!("idempotency_key_reused")
    );

    // Snapshot is immutable: editing nothing changes its storage record, and
    // the request keeps its recorded sha256 and filename.
    let fetched = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/esign/requests/{request_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(fetched["snapshot_sha256"], uploaded["sha256"]);
    assert_eq!(fetched["files"][0]["filename"], json!("quote.pdf"));

    // Sync on a created request requeues the send job and returns the detail.
    let synced = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/esign/requests/{request_id}/sync"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(synced.status(), 200, "sync requeues a created request");

    // Void local created request and observe the terminal transition.
    let voided = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/esign/requests/{request_id}/void"),
        Some(&owner),
        Some(json!({ "reason": "sent in error" })),
    )
    .await;
    assert_eq!(voided.status(), 200, "void created request");
    let voided = body_json(voided).await;
    assert_eq!(voided["status"], json!("voided"));
    assert_eq!(voided["void_reason"], json!("sent in error"));
    let second_void = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/esign/requests/{request_id}/void"),
        Some(&owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(
        second_void.status(),
        409,
        "terminal request cannot be voided"
    );

    // --- public webhook: signature, replay fence and conflict --------------
    // Seed a second request already accepted by the provider so a signed
    // webhook can advance it without any network call.
    let uploaded2 = upload_pdf(&app, &owner).await;
    let upload2 = uploaded2["id"].as_str().expect("upload id").to_string();
    let (_, req2) = create_request(
        &app,
        &owner,
        &connection_id,
        &upload2,
        Some(&format!("idem-{}", Uuid::now_v7())),
    )
    .await;
    let request2_id = req2["id"].as_str().expect("request id").to_string();
    sqlx::query!(
        r#"UPDATE esign_requests SET status = 'sent', provider_envelope_id = 'env-1',
                sent_at = now() WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&request2_id).expect("uuid"),
    )
    .execute(&state.pool)
    .await
    .expect("seed sent request");

    // The send worker calls the plugin through http_upload with the
    // invocation-bound snapshot slot. The blocked egress host is refused
    // parent-side before any socket, which is a confirmed configuration error:
    // the request moves to error and is never retried.
    let uploaded3 = upload_pdf(&app, &owner).await;
    let upload3 = uploaded3["id"].as_str().expect("upload id").to_string();
    let (_, req3) = create_request(
        &app,
        &owner,
        &connection_id,
        &upload3,
        Some(&format!("idem-{}", Uuid::now_v7())),
    )
    .await;
    let request3_id = Uuid::parse_str(req3["id"].as_str().expect("request id")).expect("uuid");
    let send_outcome = core_api::routes::esign::process_send_job(&state, org_id, request3_id)
        .await
        .expect("send job handles a blocked provider host");
    assert_eq!(
        send_outcome,
        core_api::routes::esign::SendJobOutcome::Done,
        "a configuration error is terminal, not retried"
    );
    let row3 = sqlx::query!(
        r#"SELECT status, error_code FROM esign_requests WHERE org_id = $1 AND id = $2"#,
        org_id,
        request3_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("request 3 row");
    assert_eq!(row3.status, "error");
    assert_eq!(row3.error_code.as_deref(), Some("configuration_error"));

    // --- uncertain sync guards ---------------------------------------------
    // An uncertain request with no envelope cannot be resubmitted past the
    // provider's 24-hour idempotency window, and cannot be submitted while the
    // connection is disabled or untested.
    let uploaded4 = upload_pdf(&app, &owner).await;
    let upload4 = uploaded4["id"].as_str().expect("upload id").to_string();
    let (_, req4) = create_request(
        &app,
        &owner,
        &connection_id,
        &upload4,
        Some(&format!("idem-{}", Uuid::now_v7())),
    )
    .await;
    let request4_id = Uuid::parse_str(req4["id"].as_str().expect("request id")).expect("uuid");
    sqlx::query!(
        r#"UPDATE esign_requests
            SET status = 'submission_uncertain',
                submission_uncertain_at = now() - interval '25 hours',
                updated_at = now()
          WHERE org_id = $1 AND id = $2"#,
        org_id,
        request4_id,
    )
    .execute(&state.pool)
    .await
    .expect("seed expired uncertain request");
    let expired_sync = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/esign/requests/{request4_id}/sync"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        expired_sync.status(),
        409,
        "expired idempotency window refused"
    );
    let expired_sync = body_json(expired_sync).await;
    assert!(
        expired_sync["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("24-hour"),
        "the refusal explains the expired window: {expired_sync}"
    );
    sqlx::query!(
        r#"UPDATE esign_requests SET submission_uncertain_at = now()
          WHERE org_id = $1 AND id = $2"#,
        org_id,
        request4_id,
    )
    .execute(&state.pool)
    .await
    .expect("refresh uncertain timestamp");
    sqlx::query!(
        r#"UPDATE esign_provider_connections SET enabled = false
          WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&connection_id).expect("uuid"),
    )
    .execute(&state.pool)
    .await
    .expect("disable connection");
    let disabled_sync = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/esign/requests/{request4_id}/sync"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        disabled_sync.status(),
        409,
        "disabled connection refuses sync"
    );
    let still_uncertain: String = sqlx::query_scalar!(
        r#"SELECT status FROM esign_requests WHERE org_id = $1 AND id = $2"#,
        org_id,
        request4_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("status after refused sync");
    assert_eq!(still_uncertain, "submission_uncertain");
    sqlx::query!(
        r#"UPDATE esign_provider_connections SET enabled = true
          WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&connection_id).expect("uuid"),
    )
    .execute(&state.pool)
    .await
    .expect("re-enable connection");

    // The signed-copy download also travels through http_download and a
    // minted output slot. Give it a genuinely signed request so the failure
    // proves the blocked-egress path, not an unsigned-status guard.
    let uploaded5 = upload_pdf(&app, &owner).await;
    let upload5 = uploaded5["id"].as_str().expect("upload id").to_string();
    let (_, req5) = create_request(
        &app,
        &owner,
        &connection_id,
        &upload5,
        Some(&format!("idem-{}", Uuid::now_v7())),
    )
    .await;
    let request5_id = Uuid::parse_str(req5["id"].as_str().expect("request id")).expect("uuid");
    sqlx::query!(
        r#"UPDATE esign_requests
              SET status = 'signed', signed_at = now(), provider_envelope_id = 'env-5'
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        request5_id,
    )
    .execute(&state.pool)
    .await
    .expect("seed signed request for download failure");
    let signed_copy =
        core_api::routes::esign::finalize_signed_copy(&state, org_id, request5_id, "worker").await;
    assert!(signed_copy.is_err(), "blocked download fails safely");
    let still_signed: String = sqlx::query_scalar!(
        r#"SELECT status FROM esign_requests WHERE org_id = $1 AND id = $2"#,
        org_id,
        request5_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("status after failed download");
    assert_eq!(
        still_signed, "signed",
        "status stays signed after a blocked download"
    );

    let event_time = "1700000000";
    let event_type = "signature_request_viewed";
    let event_hash = core_mail::hmac::sign(
        b"whsec-test-value",
        format!("{event_time}{event_type}").as_bytes(),
    );
    let body = json!({
        "event": {
            "event_type": event_type,
            "event_time": event_time,
            "event_hash": event_hash
        },
        "signature_request": {
            "signature_request_id": "env-1",
            "signatures": [
                { "signer_email_address": "signer@example.test", "status_code": "viewed" }
            ]
        }
    })
    .to_string();
    let webhook_path = format!("/api/v1/webhooks/esign/{webhook_token}");

    // Invalid signature is rejected before any state change.
    let bad = body_replace_hash(&body, &"0".repeat(64));
    let rejected = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[("content-type", "application/json".into())],
        bad.into_bytes(),
    )
    .await;
    let rejected_status = rejected.status();
    let rejected_body = axum::body::to_bytes(rejected.into_body(), usize::MAX)
        .await
        .expect("body");
    assert_eq!(
        rejected_status,
        401,
        "forged signature rejected: {}",
        String::from_utf8_lossy(&rejected_body)
    );

    // Unknown token is a bare 404.
    let unknown = send_raw(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/webhooks/esign/{}", "b".repeat(64)),
        &[("content-type", "application/json".into())],
        body.clone().into_bytes(),
    )
    .await;
    assert_eq!(unknown.status(), 404);

    // Oversized body is refused before parsing.
    let oversized = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[("content-type", "application/json".into())],
        vec![b'x'; 200 * 1024 + 1],
    )
    .await;
    assert_eq!(oversized.status(), 422, "body size cap enforced");

    // A valid delivery advances sent -> viewed.
    let accepted = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[("content-type", "application/json".into())],
        body.clone().into_bytes(),
    )
    .await;
    assert_eq!(accepted.status(), 200, "valid webhook accepted");
    let accepted_body = axum::body::to_bytes(accepted.into_body(), usize::MAX)
        .await
        .expect("accepted body");
    assert_eq!(
        String::from_utf8_lossy(&accepted_body),
        "Hello API Event Received",
        "Dropbox Sign acknowledgement body"
    );
    let after = sqlx::query_scalar!(
        r#"SELECT status FROM esign_requests WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&request2_id).expect("uuid"),
    )
    .fetch_one(&state.pool)
    .await
    .expect("status");
    assert_eq!(after, "viewed");
    let recipient_status: String = sqlx::query_scalar!(
        r#"SELECT status FROM esign_request_recipients WHERE org_id = $1 AND request_id = $2"#,
        org_id,
        Uuid::parse_str(&request2_id).expect("uuid"),
    )
    .fetch_one(&state.pool)
    .await
    .expect("recipient status");
    assert_eq!(recipient_status, "viewed");

    // Duplicate delivery is idempotent (replay fence).
    let duplicate = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[("content-type", "application/json".into())],
        body.clone().into_bytes(),
    )
    .await;
    assert_eq!(duplicate.status(), 200, "duplicate accepted as no-op");
    let event_rows: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM esign_webhook_events WHERE org_id = $1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("webhook events");
    assert_eq!(event_rows, 1, "one event row for the replay");

    // Recipient progress advances even when the aggregate request status is
    // unchanged: a second signer views an already-viewed request.
    sqlx::query!(
        r#"INSERT INTO esign_request_recipients
             (id, org_id, request_id, name, email, role, routing_order)
           VALUES ($1, $2, $3, 'Second Signer', 'second@example.test', 'signer', 2)"#,
        Uuid::now_v7(),
        org_id,
        Uuid::parse_str(&request2_id).expect("uuid"),
    )
    .execute(&state.pool)
    .await
    .expect("seed second recipient");
    let progress_time = "1700000050";
    let progress_hash = core_mail::hmac::sign(
        b"whsec-test-value",
        format!("{progress_time}signature_request_viewed").as_bytes(),
    );
    let progress_body = json!({
        "event": {
            "event_type": "signature_request_viewed",
            "event_time": progress_time,
            "event_hash": progress_hash
        },
        "signature_request": {
            "signature_request_id": "env-1",
            "signatures": [
                { "signer_email_address": "signer@example.test", "status_code": "viewed" },
                { "signer_email_address": "second@example.test", "status_code": "viewed" }
            ]
        }
    })
    .to_string();
    let progress = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[("content-type", "application/json".into())],
        progress_body.into_bytes(),
    )
    .await;
    assert_eq!(progress.status(), 200, "progress callback accepted");
    let second_status: String = sqlx::query_scalar!(
        r#"SELECT status FROM esign_request_recipients
            WHERE org_id = $1 AND request_id = $2 AND email = $3"#,
        org_id,
        Uuid::parse_str(&request2_id).expect("uuid"),
        "second@example.test",
    )
    .fetch_one(&state.pool)
    .await
    .expect("second recipient status");
    assert_eq!(
        second_status, "viewed",
        "recipient progress applies when aggregate status is unchanged"
    );

    // A real multipart/form-data callback (the Dropbox Sign default) reaches
    // the same verification after the route extracts its json field.
    let multipart_time = "1700000070";
    let multipart_hash = core_mail::hmac::sign(
        b"whsec-test-value",
        format!("{multipart_time}signature_request_viewed").as_bytes(),
    );
    let multipart_json = json!({
        "event": {
            "event_type": "signature_request_viewed",
            "event_time": multipart_time,
            "event_hash": multipart_hash
        },
        "signature_request": {
            "signature_request_id": "env-1",
            "signatures": [
                { "signer_email_address": "signer@example.test", "status_code": "viewed" }
            ]
        }
    })
    .to_string();
    let multipart_body = format!(
        "--esign-bound\r\nContent-Disposition: form-data; name=\"json\"\r\n\r\n{multipart_json}\r\n--esign-bound--\r\n"
    );
    let multipart = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[(
            "content-type",
            "multipart/form-data; boundary=esign-bound".into(),
        )],
        multipart_body.into_bytes(),
    )
    .await;
    assert_eq!(multipart.status(), 200, "multipart webhook accepted");
    let multipart_event_id = format!("{multipart_hash}:signature_request_viewed:env-1");
    let multipart_rows: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM esign_webhook_events
            WHERE org_id = $1 AND provider_event_id = $2"#,
        org_id,
        multipart_event_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("multipart event row");
    assert_eq!(
        multipart_rows, 1,
        "the decoded json field was verified and recorded"
    );

    // A conflicting terminal state is recorded, never applied over signed.
    sqlx::query!(
        r#"UPDATE esign_requests SET status = 'signed', signed_at = now() WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&request2_id).expect("uuid"),
    )
    .execute(&state.pool)
    .await
    .expect("mark signed");
    let decline_time = "1700000100";
    let decline_hash = core_mail::hmac::sign(
        b"whsec-test-value",
        format!("{decline_time}signature_request_declined").as_bytes(),
    );
    let decline_body = json!({
        "event": {
            "event_type": "signature_request_declined",
            "event_time": decline_time,
            "event_hash": decline_hash
        },
        "signature_request": {
            "signature_request_id": "env-1",
            "is_declined": true,
            "signatures": []
        }
    })
    .to_string();
    let conflict = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[("content-type", "application/json".into())],
        decline_body.into_bytes(),
    )
    .await;
    assert_eq!(
        conflict.status(),
        200,
        "conflict recorded as accepted delivery"
    );
    let final_status: String = sqlx::query_scalar!(
        r#"SELECT status FROM esign_requests WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&request2_id).expect("uuid"),
    )
    .fetch_one(&state.pool)
    .await
    .expect("status");
    assert_eq!(final_status, "signed", "terminal state never regressed");
    let conflict_rows: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM esign_request_events WHERE org_id = $1 AND request_id = $2 AND conflict = true"#,
        org_id,
        Uuid::parse_str(&request2_id).expect("uuid"),
    )
    .fetch_one(&state.pool)
    .await
    .expect("conflict events");
    assert_eq!(conflict_rows, 1, "conflict recorded on the timeline");

    // Dropbox Sign delivers callbacks as multipart/form-data with a `json`
    // field; the bridge extracts it and answers with the required ack.
    let multi_time = "1700000200";
    let multi_type = "signature_request_downloadable";
    let multi_hash = core_mail::hmac::sign(
        b"whsec-test-value",
        format!("{multi_time}{multi_type}").as_bytes(),
    );
    let multi_json = json!({
        "event": {
            "event_type": multi_type,
            "event_time": multi_time,
            "event_hash": multi_hash
        },
        "signature_request": {
            "signature_request_id": "env-1",
            "is_complete": true,
            "signatures": [
                { "signer_email_address": "signer@example.test", "status_code": "signed" }
            ]
        }
    })
    .to_string();
    let multipart_body = format!(
        "--esignboundary\r\nContent-Disposition: form-data; name=\"json\"\r\n\r\n{multi_json}\r\n--esignboundary--\r\n"
    );
    let multipart = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[(
            "content-type",
            "multipart/form-data; boundary=esignboundary".into(),
        )],
        multipart_body.into_bytes(),
    )
    .await;
    assert_eq!(multipart.status(), 200, "multipart callback accepted");
    let multipart_body = axum::body::to_bytes(multipart.into_body(), usize::MAX)
        .await
        .expect("multipart ack");
    assert_eq!(
        String::from_utf8_lossy(&multipart_body),
        "Hello API Event Received"
    );

    // Rate limit: fill the connection's one-minute delivery window and prove
    // the next delivery is refused before provider work runs. The window
    // counts every delivery attempt, including replay of an existing event.
    sqlx::query!(
        r#"UPDATE esign_provider_connections
              SET webhook_rate_window = now(), webhook_rate_count = 120
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&connection_id).expect("uuid"),
    )
    .execute(&state.pool)
    .await
    .expect("seed rate window");
    let limited = send_raw(
        &app,
        axum::http::Method::POST,
        &webhook_path,
        &[("content-type", "application/json".into())],
        body.clone().into_bytes(),
    )
    .await;
    assert_eq!(limited.status(), 429, "per-connection webhook rate limit");

    // --- export policy: default off, opt-in metadata-only -------------------
    let audit_before = count_audit(&state, org_id, "esign.export_setting_changed").await;
    let export_setting = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/esign/export-settings",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(export_setting["enabled"], json!(false), "off by default");

    let download_bundle = |url: String| {
        let app = app.clone();
        async move {
            let response = send(&app, axum::http::Method::GET, &url, None, None).await;
            assert_eq!(response.status(), 200, "download export bundle");
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("body bytes");
            bytes.to_vec()
        }
    };

    let export_off = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/exports",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let bytes_off = download_bundle(
        export_off["download_url"]
            .as_str()
            .expect("url")
            .to_string(),
    )
    .await;
    let bundle_off: Value = serde_json::from_slice(&bytes_off).expect("bundle JSON");
    assert!(
        bundle_off["sections"].get("esign_requests").is_none(),
        "default-off export omits e-signature metadata: {bundle_off}"
    );

    let set_on = send(
        &app,
        axum::http::Method::PUT,
        "/api/v1/esign/export-settings",
        Some(&owner),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(set_on.status(), 200);
    assert_eq!(body_json(set_on).await["enabled"], json!(true));
    assert_eq!(
        count_audit(&state, org_id, "esign.export_setting_changed").await,
        audit_before + 1
    );

    let export_on = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/org/exports",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let bytes_on =
        download_bundle(export_on["download_url"].as_str().expect("url").to_string()).await;
    let bundle_on: Value = serde_json::from_slice(&bytes_on).expect("bundle JSON");
    let exported = bundle_on["sections"]["esign_requests"]
        .as_array()
        .expect("esign_requests section");
    assert!(!exported.is_empty(), "enabled export includes requests");
    let exported_text = serde_json::to_string(exported).expect("serialize");
    assert!(
        exported_text.contains("snapshot")
            && exported_text.contains(&uploaded["sha256"].as_str().expect("sha").to_string()),
        "export carries file metadata and the sha256 reference"
    );
    assert!(
        !exported_text.contains("sk-live-secret-value")
            && !exported_text.contains("whsec-test-value")
            && !exported_text.contains("signer@example.test")
            && !exported_text.contains("JVBERi0"),
        "export carries no secrets, recipient emails or PDF bytes: {exported_text}"
    );

    // --- fail-closed sealed credentials -------------------------------------
    sqlx::query!(
        r#"UPDATE esign_provider_connections SET sealed_secrets = $3 WHERE org_id = $1 AND id = $2"#,
        org_id,
        Uuid::parse_str(&connection_id).expect("uuid"),
        vec![0u8; 32],
    )
    .execute(&state.pool)
    .await
    .expect("corrupt sealed secrets");
    let listed = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/esign/connections",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let row = listed
        .as_array()
        .expect("connections")
        .iter()
        .find(|row| row["id"] == json!(connection_id))
        .expect("connection row");
    assert_eq!(row["secrets_unreadable"], json!(true));
    assert_eq!(row["secrets_set"], json!([]));
    assert!(!row.to_string().contains("sk-live-secret-value"));

    // A connection with request history cannot be deleted.
    let delete = send(
        &app,
        axum::http::Method::DELETE,
        &format!("/api/v1/esign/connections/{connection_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(delete.status(), 409, "history keeps the connection row");
}

fn body_replace_hash(body: &str, new_hash: &str) -> String {
    let mut value: Value = serde_json::from_str(body).expect("webhook body");
    value["event"]["event_hash"] = json!(new_hash);
    value.to_string()
}
