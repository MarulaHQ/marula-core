//! HTTP + DB flows for the Workflow Studio template catalogue and lifecycle
//! (issue #539): idempotent default seeding, draft/fork/archive/restore,
//! setup confirmation, owner authority, template update endpoints, audit
//! rows and org isolation under RLS.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use core_api::state::AppState;
use serde_json::{json, Value};
use uuid::Uuid;

async fn boot() -> (AppState, axum::Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([53; 32]);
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
    let token = register_org_token(app, "Studio Co", &slug).await;
    let (org_id, user_id) = me(app, &token).await;
    (token, org_id, user_id)
}

async fn documents(app: &axum::Router, token: &str) -> Vec<Value> {
    let response = send(
        app,
        Method::GET,
        "/api/v1/workflows/documents",
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    body_json(response).await["documents"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

async fn create_from_template(app: &axum::Router, token: &str, key: &str) -> Value {
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/workflows/templates/{key}/use"),
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), 200, "use template {key}");
    body_json(response).await
}

async fn audit_count(state: &AppState, org_id: Uuid, action: &str) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM audit_events WHERE org_id = $1 AND action = $2",
    )
    .bind(org_id)
    .bind(action)
    .fetch_one(&mut *tx)
    .await
    .expect("audit count");
    tx.commit().await.expect("commit");
    count
}

#[tokio::test]
async fn defaults_seed_idempotently_and_lifecycle_is_safe() {
    let (state, app) = boot().await;
    let (owner, org_id, _user_id) = fresh_org(&app, "studio-seed").await;

    // Registration seeds the shipped default workflow, installed safely
    // paused with an explicit owner and template lineage.
    let docs = documents(&app, &owner).await;
    let starter = docs
        .iter()
        .find(|d| d["template_key"] == json!("starter-urgent-ticket"))
        .expect("default template is seeded at registration");
    assert_eq!(starter["lifecycle_state"], json!("paused"));
    assert_eq!(starter["enabled"], json!(false));
    assert_eq!(starter["template_version"], json!(1));
    assert!(starter["owner_user_id"].is_string());
    assert!(starter["paused_at"].is_string());

    // Re-syncing the same catalogue digest is a no-op: no duplicate rows.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let second = core_db::workflow_templates::sync_org_templates(&mut tx, org_id, None)
        .await
        .expect("second sync");
    let installs = core_db::workflow_templates::count_installs(&mut tx, org_id)
        .await
        .expect("count installs");
    tx.commit().await.expect("commit");
    let expected_defaults = core_domain::workflow_templates::catalogue()
        .iter()
        .filter(|t| t.install_by_default)
        .count() as i64;
    assert_eq!(second, 0, "second sync installs nothing");
    assert_eq!(
        installs, expected_defaults,
        "one install row per seeded default workflow"
    );

    // Catalogue lists metadata, capabilities and the installed copy.
    let response = send(
        &app,
        Method::GET,
        "/api/v1/workflows/templates",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let catalogue = body_json(response).await;
    assert!(catalogue["catalogue_digest"].as_str().unwrap().len() >= 16);
    assert!(catalogue["capabilities"].is_object());
    let templates = catalogue["templates"].as_array().unwrap();
    assert!(templates
        .iter()
        .any(|t| t["key"] == json!("starter-urgent-ticket")
            && t["installed"].as_array().unwrap().len() == 1
            && t["install_by_default"] == json!(true)));

    // Using an example creates a draft (not enabled), with lineage.
    let used = create_from_template(&app, &owner, "example-human-approval").await;
    let used_id = used["id"].as_str().unwrap().to_string();
    assert_eq!(used["lifecycle_state"], json!("draft"));
    assert_eq!(used["enabled"], json!(false));
    assert_eq!(used["template_key"], json!("example-human-approval"));
    assert_eq!(used["template_version"], json!(1));

    // Fork is independent: no template key, forked_from points at the source.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{used_id}/fork"),
        Some(&owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    let fork = body_json(response).await;
    assert_eq!(fork["forked_from"], json!(used_id));
    assert_eq!(fork["template_key"], Value::Null);
    assert_eq!(fork["lifecycle_state"], json!("draft"));

    // Archive hides it without deleting; restore brings it back paused.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{used_id}/archive"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let archived = body_json(response).await;
    assert_eq!(archived["lifecycle_state"], json!("archived"));
    assert!(archived["archived_at"].is_string());
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/documents/{used_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        body_json(response).await["lifecycle_state"],
        json!("archived")
    );

    // An archived workflow cannot be re-enabled or setup-confirmed before it
    // is restored: archived is the strongest lifecycle state, not a label.
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{used_id}"),
        Some(&owner),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(response.status(), 422);
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{used_id}/setup/confirm"),
        Some(&owner),
        Some(json!({ "enable": true })),
    )
    .await;
    assert_eq!(response.status(), 422);

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{used_id}/restore"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let restored = body_json(response).await;
    assert_eq!(restored["lifecycle_state"], json!("paused"));
    assert_eq!(restored["archived_at"], Value::Null);

    // Confirming setup enables it and writes audited lifecycle evidence.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{used_id}/setup/confirm"),
        Some(&owner),
        Some(json!({ "enable": true })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let enabled = body_json(response).await;
    assert_eq!(enabled["enabled"], json!(true));
    assert_eq!(enabled["lifecycle_state"], json!("active"));
    assert!(audit_count(&state, org_id, "workflow.setup_confirmed").await >= 1);
    assert!(audit_count(&state, org_id, "workflow.template_used").await >= 1);
    assert!(audit_count(&state, org_id, "workflow.forked").await >= 1);
    assert!(audit_count(&state, org_id, "workflow.archived").await >= 1);
    assert!(audit_count(&state, org_id, "workflow.restored").await >= 1);

    // Disabling an active workflow marks it paused and audits the change.
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{used_id}"),
        Some(&owner),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let paused = body_json(response).await;
    assert_eq!(paused["lifecycle_state"], json!("paused"));
    assert!(paused["paused_at"].is_string());
    assert!(audit_count(&state, org_id, "workflow.disabled").await >= 1);

    // Customise a step locally. Apply keeps that local edit while advancing
    // the template baseline; reset is the explicit overwrite back to shipped.
    let mut custom_definition = used["definition"].clone();
    for node in custom_definition["nodes"].as_array_mut().unwrap() {
        if node["id"] == json!("review") {
            node["params"]["title"] = json!("Locally edited review");
        }
    }
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{used_id}"),
        Some(&owner),
        Some(json!({ "definition": custom_definition })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let custom_revision = body_json(response).await["revision"].as_i64().unwrap();

    let preview = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/documents/{used_id}/template-update"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(preview.status(), 200);
    let preview = body_json(preview).await;
    assert_eq!(preview["template_key"], json!("example-human-approval"));
    assert_eq!(preview["latest_version"], json!(1));
    assert_eq!(preview["customized"], json!(true));
    assert!(preview["diff"].is_array());
    assert!(preview["merge_conflicts"].as_array().unwrap().is_empty());

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{used_id}/template-update/apply"),
        Some(&owner),
        Some(json!({ "mode": "apply" })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let applied = body_json(response).await;
    assert_eq!(applied["revision"], json!(custom_revision + 1));
    let applied_review = applied["definition"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == json!("review"))
        .unwrap();
    assert_eq!(
        applied_review["params"]["title"],
        json!("Locally edited review")
    );
    assert!(audit_count(&state, org_id, "workflow.template_update_applied").await >= 1);

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{used_id}/template-update/apply"),
        Some(&owner),
        Some(json!({ "mode": "reset" })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let reset = body_json(response).await;
    assert_eq!(reset["revision"], json!(custom_revision + 2));
    assert_eq!(reset["definition"], used["definition"]);
    assert!(audit_count(&state, org_id, "workflow.template_reset").await >= 1);

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{used_id}/template-update/dismiss"),
        Some(&owner),
        Some(json!({ "version": 1 })),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["dismissed_version"], json!(1));
    assert!(audit_count(&state, org_id, "workflow.template_update_dismissed").await >= 1);
}

#[tokio::test]
async fn blocked_owner_state_and_transfer_resolution() {
    let (state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "studio-owner").await;
    let used = create_from_template(&app, &owner, "starter-urgent-ticket").await;
    let workflow_id = used["id"].as_str().unwrap().to_string();
    assert_eq!(used["lifecycle_state"], json!("draft"));
    // Rapid repeated copies get distinct names even though UUIDv7 values share
    // a long leading timestamp prefix.
    let second_copy = create_from_template(&app, &owner, "starter-urgent-ticket").await;
    assert_ne!(used["name"], second_copy["name"]);

    // A second active admin joins the same org (same password hash as the
    // registering owner) so requests can still be made after the owner is
    // deactivated.
    let second_id = Uuid::now_v7();
    let second_email = format!("second-{}@studio.test", second_id.simple());
    let owner_role: Uuid =
        sqlx::query_scalar("SELECT id FROM roles WHERE org_id = $1 AND builtin = 'owner' LIMIT 1")
            .bind(org_id)
            .fetch_one(&state.pool)
            .await
            .expect("owner role");
    let password_hash: String = sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&state.pool)
        .await
        .expect("owner hash");
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    sqlx::query(
        "INSERT INTO users (id, org_id, email, display_name, password_hash, timezone)
         VALUES ($1, $2, $3, 'Second Owner', $4, 'UTC')",
    )
    .bind(second_id)
    .bind(org_id)
    .bind(&second_email)
    .bind(&password_hash)
    .execute(&mut *tx)
    .await
    .expect("second user");
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2)")
        .bind(second_id)
        .bind(owner_role)
        .execute(&mut *tx)
        .await
        .expect("assign role");
    tx.commit().await.expect("commit");

    let response = send(
        &app,
        Method::POST,
        "/api/v1/auth/login",
        None,
        Some(json!({ "email": second_email, "password": "correct-horse-battery" })),
    )
    .await;
    assert_eq!(response.status(), 200, "second owner can sign in");
    let second_token = body_json(response).await["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    // The original owner is no longer active: the workflow reports a typed
    // blocked state instead of letting a run fail later.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    sqlx::query("UPDATE users SET is_active = false WHERE id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .expect("deactivate owner");
    tx.commit().await.expect("commit");

    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/documents/{workflow_id}"),
        Some(&second_token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let view = body_json(response).await;
    assert_eq!(view["lifecycle_state"], json!("blocked"));
    assert!(view["blocked_reason"]
        .as_str()
        .unwrap()
        .contains("inactive"));

    // Enable is refused while the owner is blocked.
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{workflow_id}"),
        Some(&second_token),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(
        response.status(),
        403,
        "blocked owner cannot be bypassed by enabling"
    );

    // Transfer ownership to the active second owner resolves the block and
    // audits the transfer.
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{workflow_id}"),
        Some(&second_token),
        Some(json!({ "owner_user_id": second_id })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let view = body_json(response).await;
    assert_eq!(view["owner_user_id"], json!(second_id));
    assert_eq!(view["lifecycle_state"], json!("draft"));
    assert!(view["blocked_reason"].is_null());
    assert!(audit_count(&state, org_id, "workflow.owner_transferred").await >= 1);

    // An unknown org user is refused, not stored.
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{workflow_id}"),
        Some(&second_token),
        Some(json!({ "owner_user_id": Uuid::now_v7() })),
    )
    .await;
    assert_eq!(response.status(), 422);
}

#[tokio::test]
async fn template_catalogue_and_installs_are_org_scoped_under_rls() {
    let (state, app) = boot().await;
    let (owner_a, org_a, _) = fresh_org(&app, "studio-rls-a").await;
    let (owner_b, org_b, _) = fresh_org(&app, "studio-rls-b").await;
    let used = create_from_template(&app, &owner_a, "example-human-approval").await;
    let workflow_id = used["id"].as_str().unwrap().to_string();

    // Org B cannot read org A's workflow or its update preview.
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/documents/{workflow_id}"),
        Some(&owner_b),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/documents/{workflow_id}/template-update"),
        Some(&owner_b),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);

    // Org B's template list shows only its own installed default, never A's.
    let response = send(
        &app,
        Method::GET,
        "/api/v1/workflows/templates",
        Some(&owner_b),
        None,
    )
    .await;
    let catalogue = body_json(response).await;
    let all_installed: Vec<String> = catalogue["templates"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t["installed"].as_array().cloned().unwrap_or_default())
        .map(|i| i["workflow_id"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(!all_installed.contains(&workflow_id));
    let expected_defaults = core_domain::workflow_templates::catalogue()
        .iter()
        .filter(|t| t.install_by_default)
        .count();
    assert_eq!(
        all_installed.len(),
        expected_defaults,
        "only B's seeded defaults are installed"
    );

    // Under RLS (as the constrained app role), B's org-bound transaction sees
    // none of A's install rows; A sees its own.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_b).await.expect("set_org b");
    sqlx::query("SET LOCAL ROLE marula_app")
        .execute(&mut *tx)
        .await
        .expect("app role");
    let b_sees: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM workflow_template_installs WHERE workflow_id = $1",
    )
    .bind(workflow_id.parse::<Uuid>().unwrap())
    .fetch_one(&mut *tx)
    .await
    .expect("rls count");
    tx.commit().await.expect("commit");
    assert_eq!(b_sees, 0);

    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_a).await.expect("set_org a");
    sqlx::query("SET LOCAL ROLE marula_app")
        .execute(&mut *tx)
        .await
        .expect("app role");
    let a_sees: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM workflow_template_installs WHERE workflow_id = $1",
    )
    .bind(workflow_id.parse::<Uuid>().unwrap())
    .fetch_one(&mut *tx)
    .await
    .expect("rls count");
    tx.commit().await.expect("commit");
    assert_eq!(a_sees, 1);
}

#[tokio::test]
async fn template_catalogue_requires_admin_view() {
    let (_state, app) = boot().await;
    let (owner, _org_id, _) = fresh_org(&app, "studio-perm").await;
    // A fresh org's owner sees the catalogue and capabilities.
    let response = send(
        &app,
        Method::GET,
        "/api/v1/workflows/capabilities",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let caps = body_json(response).await;
    assert!(caps["capabilities"]["email_transport"].is_boolean());
    assert!(caps["capabilities"]["ai_enabled"].is_boolean());

    // No bearer is refused by the route's auth middleware.
    let response = send(&app, Method::GET, "/api/v1/workflows/templates", None, None).await;
    assert_eq!(response.status(), 401);

    // Unknown template returns typed 404, not a server error.
    let response = send(
        &app,
        Method::GET,
        "/api/v1/workflows/templates/does-not-exist",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
}
