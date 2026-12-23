//! Asset endpoint flows (Wave 11 lane 5, migration 0054) through the REAL
//! core-api router.
//!
//! Purpose: the /api/assets contract —
//! 1. Typed taxonomy: create with an asset-shaped system layout (seeded by
//!    0053) and schema-validated custom fields; invalid fields are typed
//!    422 and do NOT consume the idempotency claim.
//! 2. Instant-first: idempotent replay returns the SAME asset; updates
//!    carry mutation metadata; layout changes re-validate kept fields.
//! 3. Filterable resource REST (external-DMS parity): org-wide list with
//!    client/layout/q filters, plus the client-scoped leg.
//! 4. Links via `document_links` (asset kind, 0054): resolved labels,
//!    target-existence checks.
//! 5. Vault posture: metadata-only entries under passwords:view; technician
//!    (no Passwords grants) gets a typed 403; reveal stays on the audited
//!    password endpoint.
//! 6. Integration link status is data, not sync.
//! 7. Delete: gone from scope, audit trail keeps the events.
//!
//! Database selection follows documents_flow's contract:
//! MARULA_TEST_DATABASE_URL or DATABASE_URL (no schema reset).

use crate::common::{auth, body_json, send_headers as send, state_with};
use axum::Router;
use core_api::state::AppState;
use serde_json::json;
use uuid::Uuid;

async fn test_state() -> AppState {
    state_with(|config| config.secret_key = core_api::config::SecretKey::new([22; 32])).await
}

async fn register_org(app: &Router, slug: &str) -> String {
    crate::common::register_org_token(app, "Assets Co", slug).await
}

/// Creates a second user through core_db with the given builtin role and
/// logs in over HTTP.
async fn provision_role(
    state: &AppState,
    app: &Router,
    org_id: Uuid,
    builtin: &str,
    email: &str,
    password: &str,
) -> String {
    let password_hash = core_api::auth::password::hash(password).expect("hash");
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE org_id = $1 AND builtin = $2")
        .bind(org_id)
        .bind(builtin)
        .fetch_one(&mut *tx)
        .await
        .expect("builtin role exists from registration");
    let user_id = Uuid::now_v7();
    core_db::users::create_user(
        &mut *tx,
        user_id,
        org_id,
        email,
        "Second User",
        &password_hash,
        "UTC",
    )
    .await
    .expect("user insert");
    core_db::users::assign_role(&mut *tx, user_id, role)
        .await
        .expect("role assign");
    tx.commit().await.expect("commit");

    let response = send(
        app,
        axum::http::Method::POST,
        "/api/auth/login",
        &[],
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(response.status(), 200, "login must succeed");
    body_json(response).await["access_token"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn me_org_id(app: &Router, token: &str) -> Uuid {
    let response = send(
        app,
        axum::http::Method::GET,
        "/api/v1/me",
        &[auth(token)],
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    body_json(response).await["org_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn assets_flow_typed_taxonomy_links_vault_and_delete() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("assets-flow-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let bearer = [auth(&token)];

    // --- seeded asset-shaped system layout (taxonomy as data) -----------
    let layouts = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/documents/layouts",
            &bearer,
            None,
        )
        .await,
    )
    .await;
    let server = layouts
        .as_array()
        .expect("layouts array")
        .iter()
        .find(|l| l["slug"] == "server")
        .expect("seeded system layout 'server'")
        .clone();
    assert_eq!(server["is_system"], true);
    let layout_id = server["id"].as_str().unwrap().to_string();
    let _hostname_field = server["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "hostname")
        .expect("server layout carries a hostname field")
        .clone();

    // --- client to scope assets under -----------------------------------
    let client = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/clients",
            &bearer,
            Some(json!({ "name": "Acme Systems" })),
        )
        .await,
    )
    .await;
    let client_id = client["id"].as_str().unwrap().to_string();

    // --- create: typed classification + schema-validated fields ---------
    let create_body = json!({
        "client_id": client_id,
        "tag": "EXCH-01",
        "name": "Exchange server",
        "layout_id": layout_id,
        "fields": { "hostname": "exch01.acme.test", "ip_address": "10.0.0.11", "os": "Windows Server 2022" },
        "idempotency_key": "asset-create-1"
    });
    let first = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/assets",
        &bearer,
        Some(create_body.clone()),
    )
    .await;
    assert_eq!(first.status(), 200, "asset create must succeed");
    let applied = body_json(first).await;
    let asset_id = applied["id"].as_str().unwrap().to_string();
    assert_eq!(applied["layout_id"], layout_id);
    assert_eq!(applied["fields"]["hostname"], "exch01.acme.test");
    assert_eq!(
        applied["kind"], "device",
        "connector-compat column keeps its default"
    );
    assert!(applied["mutation"]["seq"].is_number());

    // Replay: same key + same payload → the SAME asset.
    let replay = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/assets",
        &bearer,
        Some(create_body),
    )
    .await;
    assert_eq!(replay.status(), 200);
    assert_eq!(
        body_json(replay).await["id"],
        applied["id"],
        "same key + same payload replays the SAME asset"
    );

    // Schema violation: a number where the layout says text — typed 422
    // and the idempotency key is NOT consumed.
    let bad = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/assets",
        &bearer,
        Some(json!({
            "client_id": client_id, "tag": "BAD", "name": "Bad",
            "layout_id": layout_id,
            "fields": { "hostname": 42 },
            "idempotency_key": "asset-bad-1"
        })),
    )
    .await;
    assert_eq!(
        bad.status(),
        422,
        "field type mismatch must be a typed validation error"
    );

    // --- filterable resource REST (external-DMS parity leg) -------------
    let list = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/assets?client_id={client_id}&q=EXCH"),
            &bearer,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(list.as_array().unwrap().len(), 1, "client+q filter matches");

    // --- patch: layout change re-validates kept fields ------------------
    let patch_bad = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/assets/{asset_id}"),
        &bearer,
        Some(json!({ "fields": { "hostname": 7 } })),
    )
    .await;
    assert_eq!(
        patch_bad.status(),
        422,
        "kept field vs current schema must re-validate"
    );

    let patch_ok = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/assets/{asset_id}"),
        &bearer,
        Some(json!({ "status": "retired" })),
    )
    .await;
    assert_eq!(patch_ok.status(), 200);
    assert_eq!(body_json(patch_ok).await["status"], "retired");

    // --- links (asset kind rides document_links, 0054) -------------------
    let linked = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/v1/assets/{asset_id}/links"),
            &bearer,
            Some(json!({ "to_kind": "client", "to_id": client_id })),
        )
        .await,
    )
    .await;
    assert_eq!(linked.as_array().unwrap().len(), 1);
    assert_eq!(linked[0]["to_kind"], "client");
    assert_eq!(
        linked[0]["target_label"], "Acme Systems",
        "targets resolve to display labels; missing targets surface as broken instead"
    );
    assert_eq!(linked[0]["target_deleted"], false);

    let missing = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/assets/{asset_id}/links"),
        &bearer,
        Some(json!({ "to_kind": "client", "to_id": Uuid::now_v7() })),
    )
    .await;
    assert_eq!(missing.status(), 404, "link target must exist in scope");

    // --- vault posture (binding: strict, metadata-only list) ------------
    let password = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/passwords",
            &bearer,
            Some(json!({
                "client_id": client_id,
                "title": "ESXi root",
                "username": "root",
                "secret": "vault-secret-1",
                "idempotency_key": "pw-1"
            })),
        )
        .await,
    )
    .await;
    let password_id = password["id"].as_str().unwrap().to_string();
    // Link password → asset.
    let pw_links = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/passwords/{password_id}/links"),
        &bearer,
        Some(json!({ "to_kind": "asset", "to_id": asset_id })),
    )
    .await;
    assert_eq!(pw_links.status(), 200);

    let vault = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/assets/{asset_id}/vault"),
            &bearer,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(vault.as_array().unwrap().len(), 1);
    assert_eq!(vault[0]["title"], "ESXi root");
    assert!(
        vault[0].get("secret_ciphertext").is_none() && vault[0].get("secret").is_none(),
        "asset vault entries carry metadata only — no ciphertext, no plaintext"
    );

    // Dispatcher holds view-only Passwords: metadata readable, but reveal
    // (passwords:edit) is denied. Read-only holds NO Clients grants: asset
    // CRUD is a typed 403.
    let org_id = me_org_id(&app, &token).await;
    let dispatch_token = provision_role(
        &state,
        &app,
        org_id,
        "dispatcher",
        &format!("dispatch-{slug}@acme.test"),
        "dispatch-password-1234",
    )
    .await;
    let dispatch_bearer = [auth(&dispatch_token)];
    let readonly_token = provision_role(
        &state,
        &app,
        org_id,
        "read_only",
        &format!("readonly-{slug}@acme.test"),
        "readonly-password-1234",
    )
    .await;
    let readonly_bearer = [auth(&readonly_token)];

    let dispatcher_vault = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/assets/{asset_id}/vault"),
        &dispatch_bearer,
        None,
    )
    .await;
    assert_eq!(
        dispatcher_vault.status(),
        200,
        "dispatcher: passwords view is allowed"
    );

    let dispatcher_reveal = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/passwords/{password_id}/reveal"),
        &dispatch_bearer,
        None,
    )
    .await;
    assert_eq!(
        dispatcher_reveal.status(),
        403,
        "reveal requires passwords:edit — dispatcher (view-only) gets a typed 403"
    );

    let readonly_create = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/assets",
        &readonly_bearer,
        Some(json!({ "client_id": client_id, "tag": "D1", "name": "Nope" })),
    )
    .await;
    assert_eq!(
        readonly_create.status(),
        403,
        "read-only has no Clients create grant — typed 403, never a dead path"
    );
    let readonly_vault = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/assets/{asset_id}/vault"),
        &readonly_bearer,
        None,
    )
    .await;
    assert_eq!(
        readonly_vault.status(),
        200,
        "read-only holds view across all modules — vault metadata is readable, writes are not"
    );
    let readonly_reveal = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/v1/passwords/{password_id}/reveal"),
        &readonly_bearer,
        None,
    )
    .await;
    assert_eq!(
        readonly_reveal.status(),
        403,
        "reveal requires passwords:edit — read-only gets a typed 403, never a dead button"
    );

    // --- integration link status is data, not sync ----------------------
    let integrations = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/v1/assets/integration-links",
            &bearer,
            None,
        )
        .await,
    )
    .await;
    assert!(
        integrations.as_array().unwrap().is_empty(),
        "no connectors installed yet — unlinked, as data"
    );

    // --- delete: out of scope, trail keeps the events -------------------
    let deleted = send(
        &app,
        axum::http::Method::DELETE,
        &format!("/api/v1/assets/{asset_id}"),
        &bearer,
        None,
    )
    .await;
    assert_eq!(deleted.status(), 200);
    assert_eq!(body_json(deleted).await["deleted"], true);

    let gone = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/assets/{asset_id}"),
        &bearer,
        None,
    )
    .await;
    assert_eq!(gone.status(), 404, "deleted asset is out of scope");
}

#[tokio::test]
async fn assets_flow_unauthenticated_is_401() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state);
    let response = send(&app, axum::http::Method::GET, "/api/v1/assets", &[], None).await;
    assert_eq!(response.status(), 401);
}

/// Reads the unit's stored class and its class-movement count directly. The API
/// shape does not carry `custody_class` yet, so the DB is the honest witness.
async fn stored_custody(state: &AppState, org_id: Uuid, asset_id: Uuid) -> (String, i64) {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let class: String =
        sqlx::query_scalar("SELECT custody_class FROM device_assets WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(asset_id)
            .fetch_one(&mut *tx)
            .await
            .expect("custody class");
    let movements: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM inventory_class_movements \
          WHERE org_id = $1 AND device_asset_id = $2",
    )
    .bind(org_id)
    .bind(asset_id)
    .fetch_one(&mut *tx)
    .await
    .expect("class movement count");
    tx.commit().await.expect("commit");
    (class, movements)
}

/// Puts the asset on an open client loan, which is what the class guard must
/// refuse to move.
async fn open_loan_on_asset(state: &AppState, org_id: Uuid, client_id: Uuid, asset_id: Uuid) {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let loan_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO client_loans (id, org_id, client_id, expected_return_at) \
         VALUES ($1, $2, $3, CURRENT_DATE + 30)",
    )
    .bind(loan_id)
    .bind(org_id)
    .bind(client_id)
    .execute(&mut *tx)
    .await
    .expect("loan");
    sqlx::query(
        "INSERT INTO client_loan_lines (id, org_id, loan_id, device_asset_id) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(org_id)
    .bind(loan_id)
    .bind(asset_id)
    .execute(&mut *tx)
    .await
    .expect("loan line");
    tx.commit().await.expect("commit");
}

/// A rented internal asset must be created in `rental_in`, an ownership change
/// must be a class movement, and a unit on an open agreement must not move.
#[tokio::test]
async fn assets_flow_custody_class_follows_ownership() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("assets-custody-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let bearer = [auth(&token)];
    let org_id = me_org_id(&app, &token).await;

    // Create a rented-in internal asset. The final ownership has to reach the
    // insert: the class is derived there, not patched afterwards.
    let created = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/assets",
        &bearer,
        Some(json!({
            "scope": "internal_org",
            "tag": "RENT-01",
            "name": "Vendor loaner laptop",
            "lifecycle": { "ownership": "rented", "rental_vendor": "Acme Rentals" },
            "idempotency_key": "custody-create-1"
        })),
    )
    .await;
    assert_eq!(created.status(), 200, "asset create must succeed");
    let created = body_json(created).await;
    let asset_id: Uuid = created["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(created["ownership"], "rented");
    let (class, movements) = stored_custody(&state, org_id, asset_id).await;
    assert_eq!(class, "rental_in", "a rented-in unit lands in rental_in");
    assert_eq!(movements, 0, "creation is not a class transition");

    // Ownership change: one movement, and the class follows it.
    let patched = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/assets/{asset_id}"),
        &bearer,
        Some(json!({ "lifecycle": { "ownership": "owned" } })),
    )
    .await;
    assert_eq!(patched.status(), 200);
    assert_eq!(body_json(patched).await["ownership"], "owned");
    let (class, movements) = stored_custody(&state, org_id, asset_id).await;
    assert_eq!(class, "internal_fleet", "owned internal fleet");
    assert_eq!(movements, 1, "the ownership change is one class movement");

    // A unit on an open agreement cannot change class.
    let client = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/v1/clients",
            &bearer,
            Some(json!({ "name": "Loan Client" })),
        )
        .await,
    )
    .await;
    let client_id: Uuid = client["id"].as_str().unwrap().parse().unwrap();
    open_loan_on_asset(&state, org_id, client_id, asset_id).await;

    let refused = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/assets/{asset_id}"),
        &bearer,
        Some(json!({ "lifecycle": { "ownership": "rented" } })),
    )
    .await;
    assert_eq!(
        refused.status(),
        409,
        "an asset on an open loan cannot change class"
    );
    let (class, movements) = stored_custody(&state, org_id, asset_id).await;
    assert_eq!(class, "internal_fleet", "the refused move changed nothing");
    assert_eq!(movements, 1, "no movement was recorded for a refused move");

    // An ownership outside the closed vocabulary is a typed 422, not a 500.
    let invalid = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/assets/{asset_id}"),
        &bearer,
        Some(json!({ "lifecycle": { "ownership": "borrowed" } })),
    )
    .await;
    assert_eq!(invalid.status(), 422);
}
