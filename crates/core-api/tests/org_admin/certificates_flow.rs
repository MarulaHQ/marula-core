//! HTTP flow tests for the transport certificate lifecycle surfaces: the
//! owner/admin settings read, the tenant-scoped control-plane seam, role and
//! scope gating, cross-tenant refusal, redaction, idempotent host-action
//! requests, audit rows, and the guarantee that requests do not mutate the TLS
//! directory.
//!
//! Database selection follows the documented contract: MARULA_TEST_DATABASE_URL
//! or DATABASE_URL (no schema reset).

use crate::common::{body_json, register_org_with_state, send_headers as send, test_state_with};
use core_api::config::TlsIssuerMode;
use core_api::state::AppState;
use serde_json::json;
use uuid::Uuid;

async fn test_state(status_file: &std::path::Path) -> AppState {
    let status_file = status_file.to_path_buf();
    test_state_with(move |config| {
        config.secret_key = core_api::config::SecretKey::new([47; 32]);
        config.tls_status_file = Some(status_file);
        config.tls_issuer_mode = TlsIssuerMode::Local;
    })
    .await
}

fn bearer(token: &str) -> Vec<(&'static str, String)> {
    vec![("authorization", format!("Bearer {token}"))]
}

async fn register_org(app: &axum::Router, state: &AppState, slug: &str) -> (String, Uuid) {
    register_org_with_state(app, state, "Certificate Co", slug).await
}

async fn create_api_key(app: &axum::Router, token: &str, scopes: &[&str]) -> String {
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/v1/api-keys",
        &bearer(token),
        Some(json!({
            "name": format!("fleet-{}", Uuid::now_v7().simple()),
            "scopes": scopes,
        })),
    )
    .await;
    assert_eq!(response.status(), 201, "api key create must succeed");
    body_json(response).await["raw_key"]
        .as_str()
        .expect("raw key")
        .to_string()
}

fn tls_files(dir: &std::path::Path) -> Vec<Vec<u8>> {
    [
        "ca.crt",
        "ca.key",
        "postgres.crt",
        "postgres.key",
        "status/status.json",
    ]
    .iter()
    .map(|name| std::fs::read(dir.join(name)).expect("tls fixture file"))
    .collect()
}

#[tokio::test]
async fn certificate_lifecycle_read_and_action_seam() {
    let tls_dir = tempfile::tempdir().expect("tls tempdir");
    core_tls::cert::init(tls_dir.path(), false).expect("init CA");
    core_tls::snapshot::write_status_snapshot(tls_dir.path()).expect("write snapshot");
    let status_file = core_tls::snapshot::snapshot_path(tls_dir.path());
    let before = tls_files(tls_dir.path());
    let state = test_state(&status_file).await;
    let app = core_api::routes::build_router(state.clone());

    let slug_a = format!("cert-a-{}", Uuid::now_v7().simple());
    let (owner_a, org_a) = register_org(&app, &state, &slug_a).await;
    let slug_b = format!("cert-b-{}", Uuid::now_v7().simple());
    let (owner_b, org_b) = register_org(&app, &state, &slug_b).await;

    // --- no unauthenticated read -------------------------------------------
    let anonymous = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/settings/certificates",
        &[],
        None,
    )
    .await;
    assert_eq!(anonymous.status(), 401);

    // --- owner/admin read: safe lifecycle fields, no key bytes or paths -----
    let response = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/settings/certificates",
        &bearer(&owner_a),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "owner reads certificate health");
    let view = body_json(response).await;
    assert_eq!(view["state"], json!("healthy"));
    assert_eq!(view["issuer"]["mode"], json!("local"));
    assert_eq!(view["issuer"]["actions_enabled"], json!(true));
    assert_eq!(view["leaves"].as_array().expect("leaves").len(), 9);
    assert!(view["leaves"][0]["affected_link"].is_string());
    let raw = serde_json::to_string(&view).expect("json");
    assert!(!raw.contains("PRIVATE KEY"));
    assert!(!raw.contains("BEGIN CERTIFICATE"));
    assert!(!raw.contains(&tls_dir.path().display().to_string()));

    // --- non-admin member cannot read or act --------------------------------
    let invite = send(
        &app,
        axum::http::Method::POST,
        "/api/org/users",
        &bearer(&owner_a),
        Some(json!({
            "email": format!("tech@{slug_a}.test"),
            "display_name": "Tech",
            "role": "technician",
        })),
    )
    .await;
    assert_eq!(invite.status(), 200, "invite must succeed");
    let setup_token = body_json(invite).await["invite"]["setup_token"]
        .as_str()
        .expect("setup token")
        .to_string();
    let accept = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/users/accept-invite",
        &[],
        Some(json!({ "token": setup_token, "password": "another-correct-horse" })),
    )
    .await;
    assert_eq!(accept.status(), 200);
    let tech = body_json(accept).await["access_token"]
        .as_str()
        .expect("tech token")
        .to_string();
    let refused = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/settings/certificates",
        &bearer(&tech),
        None,
    )
    .await;
    assert_eq!(
        refused.status(),
        403,
        "a member cannot read certificate health"
    );
    let refused = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/settings/certificates/actions",
        &bearer(&tech),
        Some(json!({ "action": "renew" })),
    )
    .await;
    assert_eq!(
        refused.status(),
        403,
        "a member cannot request a lifecycle action"
    );

    // --- service account scope: read key reads its own org, not another -----
    let read_key = create_api_key(&app, &owner_a, &["certificates:read"]).await;
    let response = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/orgs/{org_a}/certificates"),
        &[("x-api-key", read_key.clone())],
        None,
    )
    .await;
    assert_eq!(
        response.status(),
        200,
        "certificates:read reads the org status"
    );
    let cross = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/orgs/{org_b}/certificates"),
        &[("x-api-key", read_key.clone())],
        None,
    )
    .await;
    assert_eq!(cross.status(), 404, "cross-tenant read is a 404");
    let not_manager = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/orgs/{org_a}/certificates/actions"),
        &[("x-api-key", read_key.clone())],
        Some(json!({ "action": "rotate" })),
    )
    .await;
    assert_eq!(
        not_manager.status(),
        403,
        "a read-only key cannot request lifecycle actions"
    );

    // --- manage key: idempotent host-action request, different body refused -
    let manage_key = create_api_key(&app, &owner_a, &["certificates:manage"]).await;
    let action_url = format!("/api/v1/orgs/{org_a}/certificates/actions");
    let headers = vec![
        ("x-api-key", manage_key.clone()),
        ("idempotency-key", "cert-renew-1".to_string()),
    ];
    let first = send(
        &app,
        axum::http::Method::POST,
        &action_url,
        &headers,
        Some(json!({ "action": "renew", "within_days": 30 })),
    )
    .await;
    assert_eq!(first.status(), 200, "manage key requests a renewal");
    let first_body = body_json(first).await;
    assert_eq!(first_body["status"], json!("requested"));
    assert_eq!(first_body["action"], json!("renew"));
    assert!(first_body["command"]
        .as_str()
        .is_some_and(|command| command.contains("marula tls renew --dir \"$TLS_DIR\"")));
    assert!(first_body["mutation"].is_object());
    let replay = send(
        &app,
        axum::http::Method::POST,
        &action_url,
        &headers,
        Some(json!({ "action": "renew", "within_days": 30 })),
    )
    .await;
    assert_eq!(replay.status(), 200, "same key + same body replays");
    let replay_body = body_json(replay).await;
    assert_eq!(first_body, replay_body, "replay is byte-identical");
    let mismatch = send(
        &app,
        axum::http::Method::POST,
        &action_url,
        &headers,
        Some(json!({ "action": "renew", "within_days": 14 })),
    )
    .await;
    assert_eq!(
        mismatch.status(),
        409,
        "same key + different body is refused"
    );
    let mismatch_body = body_json(mismatch).await;
    assert_eq!(mismatch_body["error"]["code"], 409);
    assert_eq!(
        mismatch_body["error"]["reason"],
        json!("idempotency_key_reused")
    );

    // --- apply is a recorded request for the host runner --------------------
    let apply = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/settings/certificates/actions",
        &bearer(&owner_a),
        Some(json!({ "action": "apply" })),
    )
    .await;
    assert_eq!(apply.status(), 200);
    let apply_body = body_json(apply).await;
    assert_eq!(apply_body["status"], json!("requested"));
    assert!(apply_body["command"]
        .as_str()
        .is_some_and(|command| command.contains("--apply")));

    // --- cross-tenant write refusal ----------------------------------------
    let cross_write = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/orgs/{org_b}/certificates/actions"),
        &bearer(&owner_b),
        Some(json!({ "action": "renew" })),
    )
    .await;
    assert_eq!(cross_write.status(), 200, "owner_b acts on its own org");
    let cross_owner = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/orgs/{org_b}/certificates/actions"),
        &bearer(&owner_a),
        Some(json!({ "action": "renew" })),
    )
    .await;
    assert_eq!(cross_owner.status(), 404, "owner_a cannot act on org_b");

    // --- action requests never touch certificate files ----------------------
    assert_eq!(
        tls_files(tls_dir.path()),
        before,
        "host-action requests must not mutate the TLS directory"
    );

    // --- audit rows exist for the action ------------------------------------
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events \
          WHERE org_id = $1 AND action = 'certificate.lifecycle_action'",
    )
    .bind(org_a)
    .fetch_one(&state.pool)
    .await
    .expect("audit count");
    assert!(audits >= 2, "renew and apply are audited, saw {audits}");
}

#[tokio::test]
async fn external_issuer_refuses_actions_with_a_clear_conflict() {
    let tls_dir = tempfile::tempdir().expect("tls tempdir");
    core_tls::cert::init(tls_dir.path(), false).expect("init CA");
    core_tls::snapshot::write_status_snapshot(tls_dir.path()).expect("write snapshot");
    let status_file = core_tls::snapshot::snapshot_path(tls_dir.path());
    let state = test_state_with(move |config| {
        config.secret_key = core_api::config::SecretKey::new([48; 32]);
        config.tls_status_file = Some(status_file);
        config.tls_issuer_mode = TlsIssuerMode::External;
    })
    .await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("cert-ext-{}", Uuid::now_v7().simple());
    let (owner, _) = register_org(&app, &state, &slug).await;

    let read = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/settings/certificates",
        &bearer(&owner),
        None,
    )
    .await;
    assert_eq!(read.status(), 200);
    let view = body_json(read).await;
    assert_eq!(view["issuer"]["mode"], json!("external"));
    assert_eq!(view["issuer"]["actions_enabled"], json!(false));
    assert!(view["issuer"]["refusal_reason"].is_string());

    let refused = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/settings/certificates/actions",
        &bearer(&owner),
        Some(json!({ "action": "renew" })),
    )
    .await;
    assert_eq!(
        refused.status(),
        409,
        "external issuer refuses local actions"
    );
    let body = body_json(refused).await;
    assert!(body["error"]["message"]
        .as_str()
        .is_some_and(|message| message.contains("issuer")));
}
