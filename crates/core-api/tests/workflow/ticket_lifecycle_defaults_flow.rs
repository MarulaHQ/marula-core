//! Ticket lifecycle default workflow flows (issue #559).
//!
//! Purpose: pin the six ticket-lifecycle defaults end to end — safe paused
//! seeding for fresh orgs, legacy-org migration of confirmation copy and CSAT
//! settings with a one-time audit report, template edit/disable/fork/reset
//! through the studio lifecycle, and the code-backed nodes' threading,
//! deduplication, quiet-hours, interval, transport and permission behaviour.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use core_domain::settings as registry;
use core_domain::workflow_templates::{
    TICKET_ARRIVAL_TRIAGE_KEY, TICKET_BOARD_MOVE_FOLLOWUPS_KEY, TICKET_CLOSED_CSAT_KEY,
    TICKET_CLOSED_FOLLOWUPS_KEY, TICKET_CONFIRMATION_KEY, TICKET_STATUS_FOLLOWUPS_KEY,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;

const INTERNAL_TOKEN: &str = "ticket-lifecycle-internal-token";
const PASSWORD: &str = "correct-horse-battery";
const LIFECYCLE_KEYS: [&str; 6] = [
    TICKET_CONFIRMATION_KEY,
    TICKET_ARRIVAL_TRIAGE_KEY,
    TICKET_STATUS_FOLLOWUPS_KEY,
    TICKET_BOARD_MOVE_FOLLOWUPS_KEY,
    TICKET_CLOSED_CSAT_KEY,
    TICKET_CLOSED_FOLLOWUPS_KEY,
];

async fn boot() -> (AppState, axum::Router) {
    boot_with_transport(core_mail::TransportKind::Postmark {
        server_token: "test-server-token".into(),
        base_url: "http://127.0.0.1:9".into(),
    })
    .await
}

async fn boot_with_transport(transport: core_mail::TransportKind) -> (AppState, axum::Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([59; 32]);
        config.internal_token = Some(INTERNAL_TOKEN.to_string());
        config.email_internal_token = Some(INTERNAL_TOKEN.to_string());
        config.email_transport = transport;
    })
    .await;
    let app = core_api::routes::build_router(state.clone());
    (state, app)
}

struct Org {
    token: String,
    org_id: Uuid,
    user_id: Uuid,
}

async fn test_org(app: &axum::Router, prefix: &str) -> Org {
    let slug = format!("{prefix}-{}", Uuid::now_v7().simple());
    let token = register_org_token(app, "Lifecycle Co", &slug).await;
    let body = body_json(send(app, Method::GET, "/api/v1/me", Some(&token), None).await).await;
    Org {
        token,
        org_id: body["org_id"].as_str().unwrap().parse().unwrap(),
        user_id: body["user_id"].as_str().unwrap().parse().unwrap(),
    }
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

fn document_for<'a>(docs: &'a [Value], key: &str) -> &'a Value {
    docs.iter()
        .find(|d| d["template_key"] == json!(key))
        .unwrap_or_else(|| panic!("default workflow {key} is seeded"))
}

fn input_default(definition: &Value, key: &str) -> Value {
    definition["inputs"]
        .as_array()
        .expect("inputs array")
        .iter()
        .find(|input| input["key"] == json!(key))
        .unwrap_or_else(|| panic!("input {key} exists"))["default"]
        .clone()
}

async fn default_board(app: &axum::Router, org: &Org) -> Uuid {
    let body = body_json(
        send(
            app,
            Method::GET,
            "/api/v1/boards/nav",
            Some(&org.token),
            None,
        )
        .await,
    )
    .await;
    body[0]["id"].as_str().expect("board id").parse().unwrap()
}

async fn create_client(app: &axum::Router, org: &Org, name: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/clients",
        Some(&org.token),
        Some(json!({ "name": name, "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(response.status(), 200, "client create");
    body_json(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn create_contact(app: &axum::Router, org: &Org, client_id: Uuid, email: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/contacts"),
        Some(&org.token),
        Some(json!({ "name": "Client Contact", "email": email })),
    )
    .await;
    assert_eq!(response.status(), 200, "contact create");
    body_json(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

async fn create_ticket(
    app: &axum::Router,
    org: &Org,
    board: Uuid,
    title: &str,
    client_id: Option<Uuid>,
    contact_id: Option<Uuid>,
) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/tickets",
        Some(&org.token),
        Some(json!({
            "board_id": board,
            "title": title,
            "priority": "p3",
            "client_id": client_id,
            "contact_id": contact_id,
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "ticket create");
    body_json(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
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

async fn internal_post(app: &axum::Router, path: &str, body: Value) -> axum::response::Response {
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/json")
        .header("x-internal-token", INTERNAL_TOKEN)
        .body(axum::body::Body::from(body.to_string()))
        .expect("internal request");
    app.clone()
        .oneshot(request)
        .await
        .expect("internal response")
}

async fn seed_inbound_message(
    state: &AppState,
    org_id: Uuid,
    ticket_id: Uuid,
    from_address: &str,
    subject: &str,
    rfc_message_id: &str,
) {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    core_db::emails::insert_message(
        &mut tx,
        &core_db::emails::NewMessage {
            id: Uuid::now_v7(),
            org_id,
            direction: core_domain::entities::EmailDirection::Inbound,
            rfc_message_id: rfc_message_id.to_string(),
            in_reply_to: None,
            email_refs: vec![],
            subject: Some(subject.to_string()),
            from_address: from_address.to_string(),
            from_name: Some("Sender".into()),
            to_addresses: vec!["help@lifecycle.test".into()],
            body_text: Some("It is down.".into()),
            ticket_id: Some(ticket_id),
            comment_id: None,
            scan_status: core_domain::entities::ScanStatus::Clean,
            transport: "webhook".into(),
            sender_binding: core_domain::entities::SenderBindingState::NotRequired,
            sender_binding_reason: None,
            sender_binding_candidate_ticket_id: None,
            sender_binding_proposal: None,
        },
    )
    .await
    .expect("inbound row")
    .expect("inserted");
    tx.commit().await.expect("commit");
}

fn ticket_context(ticket_id: Uuid, event_type: &str, call_scope: &str, node_key: &str) -> Value {
    json!({
        "event": { "ticket_id": ticket_id },
        "event_type": event_type,
        "run_id": Uuid::now_v7(),
        "call_scope": call_scope,
        "node_key": node_key,
        "subject_kind": "ticket",
        "subject_id": ticket_id,
    })
}

async fn audit_count(state: &AppState, org_id: Uuid, action: &str) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM audit_events WHERE org_id = $1 AND action = $2",
        org_id,
        action,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("audit count")
    .unwrap_or(0);
    tx.commit().await.expect("commit");
    count
}

async fn confirmation_outbound_count(state: &AppState, org_id: Uuid, ticket_id: Uuid) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM email_messages \
         WHERE org_id = $1 AND ticket_id = $2 AND direction = 'outbound'",
        org_id,
        ticket_id,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("outbound count")
    .unwrap_or(0);
    tx.commit().await.expect("commit");
    count
}

async fn add_user_with_role(state: &AppState, org_id: Uuid, builtin: &str) -> Uuid {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let role: Uuid = sqlx::query_scalar!(
        "SELECT id FROM roles WHERE org_id = $1 AND builtin = $2",
        org_id,
        builtin,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("role");
    let id = Uuid::now_v7();
    core_db::users::create_user(
        &mut *tx,
        id,
        org_id,
        &format!("readonly-{id}@lifecycle.test"),
        "Read Only",
        &core_api::auth::password::hash(PASSWORD).expect("hash"),
        "UTC",
    )
    .await
    .expect("user");
    core_db::users::assign_role(&mut *tx, id, role)
        .await
        .expect("assign role");
    tx.commit().await.expect("commit");
    id
}

/// Remove the six #559 installs from an already-registered org so the next
/// sync exercises the seeding path again.
async fn clear_lifecycle_installs(state: &AppState, org: &Org) {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org.org_id)
        .await
        .expect("set_org");
    let keys = LIFECYCLE_KEYS.map(str::to_string).to_vec();
    let installs: Vec<Uuid> = sqlx::query_scalar!(
        "SELECT workflow_id FROM workflow_template_installs \
         WHERE org_id = $1 AND template_key = ANY($2)",
        org.org_id,
        keys.as_slice(),
    )
    .fetch_all(&mut *tx)
    .await
    .expect("legacy installs");
    sqlx::query!(
        "DELETE FROM workflow_template_installs WHERE org_id = $1 AND template_key = ANY($2)",
        org.org_id,
        keys.as_slice(),
    )
    .execute(&mut *tx)
    .await
    .expect("delete installs");
    for workflow_id in installs {
        sqlx::query!(
            "DELETE FROM automation_rules WHERE id = $1 AND org_id = $2",
            workflow_id,
            org.org_id,
        )
        .execute(&mut *tx)
        .await
        .expect("delete workflow");
    }
    sqlx::query!(
        "DELETE FROM workflow_template_org_state WHERE org_id = $1",
        org.org_id,
    )
    .execute(&mut *tx)
    .await
    .expect("delete state");
    tx.commit().await.expect("commit");
}

/// Remove the six #559 installs from an already-registered org and mark it as
/// one that existed before these defaults shipped, so the next sync exercises
/// the real upgrade path.
async fn reset_to_legacy_org(state: &AppState, org: &Org, csat: Option<(i64, i64, &str, &str)>) {
    clear_lifecycle_installs(state, org).await;
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org.org_id)
        .await
        .expect("set_org");
    sqlx::query!(
        "UPDATE templates SET subject = $2, body = $3 \
         WHERE org_id = $1 AND kind = 'email' AND slug = 'ticket_created_confirmation'",
        org.org_id,
        "[{{ticket.number}}] Legacy custom subject",
        "Legacy custom body for {{ticket.number}}",
    )
    .execute(&mut *tx)
    .await
    .expect("custom stored template");
    if let Some((interval, ttl, quiet_from, quiet_until)) = csat {
        for (key, value) in [
            (registry::CSAT_SEND_ON_RESOLVE, json!(true)),
            (registry::CSAT_MIN_INTERVAL_HOURS, json!(interval)),
            (registry::CSAT_TOKEN_TTL_DAYS, json!(ttl)),
            (registry::CSAT_QUIET_FROM, json!(quiet_from)),
            (registry::CSAT_QUIET_UNTIL, json!(quiet_until)),
        ] {
            core_db::settings::upsert_org_setting(&mut tx, org.org_id, key, &value, org.user_id)
                .await
                .expect("csat setting");
        }
    }
    sqlx::query!(
        "INSERT INTO workflow_legacy_orgs (org_id) VALUES ($1) ON CONFLICT (org_id) DO NOTHING",
        org.org_id,
    )
    .execute(&mut *tx)
    .await
    .expect("legacy marker");
    tx.commit().await.expect("commit");
}

async fn sync_templates(state: &AppState, org_id: Uuid, actor: Uuid) -> usize {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let installed = core_db::workflow_templates::sync_org_templates(&mut tx, org_id, Some(actor))
        .await
        .expect("sync templates");
    tx.commit().await.expect("commit");
    installed
}

// ===========================================================================
// 1. Fresh org defaults: deterministic, safe paused, editable lifecycle
// ===========================================================================

#[tokio::test]
async fn fresh_org_gets_paused_ticket_lifecycle_defaults_with_full_lifecycle() {
    let (state, app) = boot().await;
    let org = test_org(&app, "lifecycle-fresh").await;
    let docs = documents(&app, &org.token).await;

    for key in LIFECYCLE_KEYS {
        let doc = document_for(&docs, key);
        assert_eq!(doc["template_version"], json!(1), "{key} version");
        assert_eq!(doc["enabled"], json!(false), "{key} starts disabled");
        assert_eq!(doc["lifecycle_state"], json!("paused"), "{key} is paused");
        assert!(doc["paused_at"].is_string(), "{key} carries paused_at");
        assert_eq!(
            doc["definition"]["execution_mode"],
            json!("deterministic"),
            "{key} works with AI off"
        );
        for node in doc["definition"]["nodes"].as_array().expect("nodes") {
            let kind = node["node_type"].as_str().unwrap_or_default();
            assert!(!kind.starts_with("ai."), "{key} has no AI node {kind}");
            assert_ne!(kind, "decision.ask", "{key} has no decision node");
        }
    }
    assert_eq!(
        audit_count(&state, org.org_id, "workflow.template_installed").await,
        0,
        "fresh org seeding is not labelled as a legacy migration"
    );

    // Catalogue metadata marks all six as deterministic, installable defaults.
    let catalogue = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/workflows/templates",
            Some(&org.token),
            None,
        )
        .await,
    )
    .await;
    for key in LIFECYCLE_KEYS {
        let template = catalogue["templates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["key"] == json!(key))
            .unwrap_or_else(|| panic!("template {key} is in the catalogue"));
        assert_eq!(template["execution_mode"], json!("deterministic"), "{key}");
        assert_eq!(template["external_side_effects"], json!(true), "{key}");
        assert_eq!(template["install_by_default"], json!(true), "{key}");
        assert!(template["ai_requirements"].as_array().unwrap().is_empty());
        assert_eq!(
            template["installed"].as_array().map(Vec::len),
            Some(1),
            "{key} installed once"
        );
    }

    // Edit the confirmation copy, enable it, disable it, fork it, then reset.
    let confirmation = document_for(&docs, TICKET_CONFIRMATION_KEY).clone();
    let id = confirmation["id"].as_str().unwrap().to_string();
    let mut edited = confirmation["definition"].clone();
    for input in edited["inputs"].as_array_mut().unwrap() {
        if input["key"] == json!("body_template") {
            input["default"] = json!("Custom confirmation for {{ticket.number}}");
        }
    }
    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{id}"),
        Some(&org.token),
        Some(json!({ "definition": edited })),
    )
    .await;
    assert_eq!(response.status(), 200, "edit default confirmation");
    let edited_doc = body_json(response).await;
    assert_eq!(edited_doc["enabled"], json!(false), "edit keeps it paused");
    assert!(edited_doc["revision"].as_i64().unwrap() > 1);

    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{id}"),
        Some(&org.token),
        Some(json!({ "enabled": true })),
    )
    .await;
    assert_eq!(response.status(), 200, "enable confirmation");
    assert_eq!(
        body_json(response).await["lifecycle_state"],
        json!("active")
    );

    let response = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/workflows/documents/{id}"),
        Some(&org.token),
        Some(json!({ "enabled": false })),
    )
    .await;
    assert_eq!(response.status(), 200, "disable confirmation");
    let disabled = body_json(response).await;
    assert_eq!(disabled["enabled"], json!(false));
    assert_eq!(disabled["lifecycle_state"], json!("paused"));

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{id}/fork"),
        Some(&org.token),
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), 200, "duplicate default confirmation");
    let fork = body_json(response).await;
    assert_eq!(fork["template_key"], Value::Null, "fork is independent");
    assert_eq!(fork["forked_from"], json!(id));
    assert_eq!(fork["definition"], edited_doc["definition"]);

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{id}/template-update/apply"),
        Some(&org.token),
        Some(json!({ "mode": "reset" })),
    )
    .await;
    assert_eq!(response.status(), 200, "reset default confirmation");
    let reset = body_json(response).await;
    let shipped = catalogue["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == json!(TICKET_CONFIRMATION_KEY))
        .unwrap()["document"]
        .clone();
    assert_eq!(reset["definition"], shipped, "reset restores shipped copy");
    assert!(audit_count(&state, org.org_id, "workflow.template_reset").await >= 1);
}

#[tokio::test]
async fn unmarked_org_gets_paused_csat_default_even_with_send_setting_before_sync() {
    let (state, app) = boot().await;
    let org = test_org(&app, "lifecycle-unmarked").await;
    clear_lifecycle_installs(&state, &org).await;
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        for (key, value) in [
            (registry::CSAT_SEND_ON_RESOLVE, json!(true)),
            (registry::CSAT_MIN_INTERVAL_HOURS, json!(48)),
        ] {
            core_db::settings::upsert_org_setting(&mut tx, org.org_id, key, &value, org.user_id)
                .await
                .expect("csat setting");
        }
        tx.commit().await.expect("commit");
    }
    assert_eq!(sync_templates(&state, org.org_id, org.user_id).await, 6);
    let docs = documents(&app, &org.token).await;
    let csat = document_for(&docs, TICKET_CLOSED_CSAT_KEY);
    assert_eq!(csat["enabled"], json!(false), "unmarked org stays paused");
    assert_eq!(csat["lifecycle_state"], json!("paused"));
    assert_eq!(
        input_default(&csat["definition"], "min_interval_hours"),
        json!(168),
        "unmarked org gets the shipped defaults"
    );
}

// ===========================================================================
// 2. Legacy org migration: confirmation copy and CSAT settings map across
// ===========================================================================

#[tokio::test]
async fn legacy_org_migration_preserves_confirmation_and_maps_csat_settings() {
    let (state, app) = boot().await;

    // CSAT ON legacy org: the confirmation copy and every parameter carry over,
    // both workflows install enabled, the other four defaults land paused.
    let enabled_org = test_org(&app, "lifecycle-legacy-on").await;
    reset_to_legacy_org(&state, &enabled_org, Some((48, 21, "22:00", "07:00"))).await;
    assert_eq!(
        sync_templates(&state, enabled_org.org_id, enabled_org.user_id).await,
        6,
        "all six new defaults are installed once"
    );
    let docs = documents(&app, &enabled_org.token).await;
    let confirmation = document_for(&docs, TICKET_CONFIRMATION_KEY);
    assert_eq!(confirmation["enabled"], json!(true));
    assert_eq!(confirmation["lifecycle_state"], json!("active"));
    assert_eq!(
        input_default(&confirmation["definition"], "subject_template"),
        json!("[{{ticket.number}}] Legacy custom subject")
    );
    assert_eq!(
        input_default(&confirmation["definition"], "body_template"),
        json!("Legacy custom body for {{ticket.number}}")
    );
    // The shipped baseline stays the template document; the org copy carries
    // the migrated values, so a later template update treats them as local
    // customisation instead of overwriting them.
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, enabled_org.org_id)
            .await
            .expect("set_org");
        let row = sqlx::query!(
            "SELECT a.definition, i.base_definition FROM automation_rules a \
             JOIN workflow_template_installs i ON i.workflow_id = a.id \
             WHERE a.org_id = $1 AND a.template_key = $2",
            enabled_org.org_id,
            TICKET_CONFIRMATION_KEY,
        )
        .fetch_one(&mut *tx)
        .await
        .expect("confirmation install baseline");
        tx.commit().await.expect("commit");
        let definition = row.definition.expect("workflow definition");
        let base_definition = row.base_definition;
        let shipped = core_domain::workflow_templates::get(TICKET_CONFIRMATION_KEY)
            .expect("shipped confirmation template")
            .document;
        assert_eq!(
            base_definition, shipped,
            "install baseline is the shipped document"
        );
        assert_ne!(
            definition, base_definition,
            "migrated copy is local customisation"
        );
    }
    let csat = document_for(&docs, TICKET_CLOSED_CSAT_KEY);
    assert_eq!(csat["enabled"], json!(true));
    assert_eq!(csat["lifecycle_state"], json!("active"));
    assert_eq!(
        input_default(&csat["definition"], "min_interval_hours"),
        json!(48)
    );
    assert_eq!(
        input_default(&csat["definition"], "token_ttl_days"),
        json!(21)
    );
    assert_eq!(
        input_default(&csat["definition"], "quiet_from"),
        json!("22:00")
    );
    assert_eq!(
        input_default(&csat["definition"], "quiet_until"),
        json!("07:00")
    );
    for key in [
        TICKET_ARRIVAL_TRIAGE_KEY,
        TICKET_STATUS_FOLLOWUPS_KEY,
        TICKET_BOARD_MOVE_FOLLOWUPS_KEY,
        TICKET_CLOSED_FOLLOWUPS_KEY,
    ] {
        let doc = document_for(&docs, key);
        assert_eq!(doc["enabled"], json!(false), "{key} stays paused");
        assert_eq!(doc["lifecycle_state"], json!("paused"), "{key}");
    }

    // The one-time migration report lists every default seeded for the legacy
    // org, with the two legacy-owned behaviours naming their source.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, enabled_org.org_id)
        .await
        .expect("set_org");
    let rows = sqlx::query!(
        "SELECT detail FROM audit_events \
         WHERE org_id = $1 AND action = 'workflow.template_installed'",
        enabled_org.org_id,
    )
    .fetch_all(&mut *tx)
    .await
    .expect("audit rows");
    tx.commit().await.expect("commit");
    assert_eq!(rows.len(), 6, "one migration audit row per seeded default");
    let details: Vec<Value> = rows.iter().map(|row| row.detail.clone()).collect();
    let source_of = |key: &str| -> String {
        details
            .iter()
            .find(|detail| detail["template_key"] == json!(key))
            .unwrap_or_else(|| panic!("audit for {key}"))["source"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        source_of(TICKET_CONFIRMATION_KEY),
        "legacy_ticket_confirmation"
    );
    assert_eq!(source_of(TICKET_CLOSED_CSAT_KEY), "legacy_csat_settings");
    assert_eq!(source_of(TICKET_ARRIVAL_TRIAGE_KEY), "default");
    let confirmation_audit = details
        .iter()
        .find(|detail| detail["template_key"] == json!(TICKET_CONFIRMATION_KEY))
        .unwrap();
    assert_eq!(confirmation_audit["enabled"], json!(true));
    assert_eq!(confirmation_audit["migration"]["legacy_org"], json!(true));

    // CSAT OFF legacy org: parameters still mirror the settings, but the
    // workflow installs paused so no survey starts.
    let disabled_org = test_org(&app, "lifecycle-legacy-off").await;
    reset_to_legacy_org(&state, &disabled_org, None).await;
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, disabled_org.org_id)
            .await
            .expect("set_org");
        core_db::settings::upsert_org_setting(
            &mut tx,
            disabled_org.org_id,
            registry::CSAT_SEND_ON_RESOLVE,
            &json!(false),
            disabled_org.user_id,
        )
        .await
        .expect("csat off");
        core_db::settings::upsert_org_setting(
            &mut tx,
            disabled_org.org_id,
            registry::CSAT_MIN_INTERVAL_HOURS,
            &json!(96),
            disabled_org.user_id,
        )
        .await
        .expect("interval");
        core_db::settings::upsert_org_setting(
            &mut tx,
            disabled_org.org_id,
            registry::CSAT_TOKEN_TTL_DAYS,
            &json!(7),
            disabled_org.user_id,
        )
        .await
        .expect("ttl");
        tx.commit().await.expect("commit");
    }
    assert_eq!(
        sync_templates(&state, disabled_org.org_id, disabled_org.user_id).await,
        6
    );
    let docs = documents(&app, &disabled_org.token).await;
    let confirmation = document_for(&docs, TICKET_CONFIRMATION_KEY);
    assert_eq!(
        confirmation["enabled"],
        json!(true),
        "legacy confirmation was always on"
    );
    let csat = document_for(&docs, TICKET_CLOSED_CSAT_KEY);
    assert_eq!(csat["enabled"], json!(false));
    assert_eq!(csat["lifecycle_state"], json!("paused"));
    assert_eq!(
        input_default(&csat["definition"], "min_interval_hours"),
        json!(96)
    );
    assert_eq!(
        input_default(&csat["definition"], "token_ttl_days"),
        json!(7)
    );
    assert_eq!(input_default(&csat["definition"], "quiet_from"), json!(""));

    // The legacy marker table is org-scoped under the constrained app role.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, enabled_org.org_id)
        .await
        .expect("set_org");
    sqlx::query!("SET LOCAL ROLE marula_app")
        .execute(&mut *tx)
        .await
        .expect("app role");
    let seen: Vec<Uuid> = sqlx::query_scalar!("SELECT org_id FROM workflow_legacy_orgs")
        .fetch_all(&mut *tx)
        .await
        .expect("rls select");
    tx.commit().await.expect("commit");
    assert_eq!(
        seen,
        vec![enabled_org.org_id],
        "RLS hides the other org's marker"
    );

    // A second sync is a no-op: no duplicate workflows or audit rows.
    assert_eq!(
        sync_templates(&state, enabled_org.org_id, enabled_org.user_id).await,
        0
    );
    assert_eq!(
        audit_count(&state, enabled_org.org_id, "workflow.template_installed").await,
        6
    );
}

// ===========================================================================
// 2b. Legacy HTML, long copy and bad quiet-history normalization
// ===========================================================================

#[tokio::test]
async fn legacy_migration_preserves_html_long_copy_and_normalizes_bad_quiet_hours() {
    let (state, app) = boot().await;
    let org = test_org(&app, "lifecycle-legacy-long").await;
    reset_to_legacy_org(&state, &org, Some((72, 30, "22:00", ""))).await;
    let long_subject = format!("{} [{{{{ticket.number}}}}]", "S".repeat(64_500));
    let long_body = "B".repeat(50_500);
    let legacy_html = "<p>Legacy HTML for {{ticket.number}}</p>";
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        sqlx::query!(
            "UPDATE templates SET subject = $2, body = $3, html = $4 \
             WHERE org_id = $1 AND kind = 'email' AND slug = 'ticket_created_confirmation'",
            org.org_id,
            long_subject.as_str(),
            long_body.as_str(),
            legacy_html,
        )
        .execute(&mut *tx)
        .await
        .expect("long stored template");
        tx.commit().await.expect("commit");
    }
    assert_eq!(sync_templates(&state, org.org_id, org.user_id).await, 6);
    let docs = documents(&app, &org.token).await;
    let confirmation = document_for(&docs, TICKET_CONFIRMATION_KEY);
    assert_eq!(
        input_default(&confirmation["definition"], "subject_template"),
        json!(long_subject)
    );
    assert_eq!(
        input_default(&confirmation["definition"], "body_template"),
        json!(long_body)
    );
    assert_eq!(
        input_default(&confirmation["definition"], "html_template"),
        json!(legacy_html)
    );
    core_domain::workflow_document::WorkflowDocument::parse(&confirmation["definition"])
        .expect("migrated long copy validates at the template limits");
    assert!(long_subject.chars().count() > 64_000);
    let csat = document_for(&docs, TICKET_CLOSED_CSAT_KEY);
    assert_eq!(input_default(&csat["definition"], "quiet_from"), json!(""));
    assert_eq!(input_default(&csat["definition"], "quiet_until"), json!(""));

    // The long migrated copy and HTML part still send through the action.
    let board = default_board(&app, &org).await;
    let client_id = create_client(&app, &org, "Long Copy Client").await;
    let contact_id = create_contact(&app, &org, client_id, "long@lifecycle.test").await;
    let ticket = create_ticket(
        &app,
        &org,
        board,
        "Long copy ticket",
        Some(client_id),
        Some(contact_id),
    )
    .await;
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "ticket.sendConfirmation",
        json!({
            "subject": input_default(&confirmation["definition"], "subject_template"),
            "body": input_default(&confirmation["definition"], "body_template"),
            "html": input_default(&confirmation["definition"], "html_template"),
        }),
        ticket_context(ticket, "ticket.created", "run-long", "send_confirmation"),
    )
    .await;
    assert_eq!(response.status(), 200, "long confirmation sends");
    let output = body_json(response).await["output"].clone();
    assert_eq!(output["status"], json!("queued"));
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org.org_id)
        .await
        .expect("set_org");
    let row = sqlx::query!(
        "SELECT subject, body_text, body_html FROM email_messages \
         WHERE org_id = $1 AND id = $2",
        org.org_id,
        output["messageId"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .unwrap(),
    )
    .fetch_one(&mut *tx)
    .await
    .expect("outbound row");
    tx.commit().await.expect("commit");
    let subject = row.subject.expect("subject");
    let body_text = row.body_text.expect("body_text");
    assert!(subject.starts_with(&"S".repeat(64_500)));
    assert!(body_text.contains(&"B".repeat(50_500)));
    let html = row.body_html.expect("html part persisted");
    let ticket_number: String = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        let number: String = sqlx::query_scalar!(
            "SELECT number FROM tickets WHERE org_id = $1 AND id = $2",
            org.org_id,
            ticket,
        )
        .fetch_one(&mut *tx)
        .await
        .expect("ticket number");
        tx.commit().await.expect("commit");
        number
    };
    assert!(
        html.contains(&format!("Legacy HTML for {ticket_number}")),
        "{html}"
    );
}

#[tokio::test]
async fn confirmation_reaches_unknown_inbound_sender_without_contact() {
    let (state, app) = boot().await;
    let org = test_org(&app, "lifecycle-unknown-sender").await;
    let board = default_board(&app, &org).await;
    let ticket = create_ticket(&app, &org, board, "Unknown sender", None, None).await;
    let sender = format!("stranger-{}@lifecycle.test", Uuid::now_v7().simple());
    let inbound_rfc = format!(
        "stranger-inbound-{}@lifecycle.test",
        Uuid::now_v7().simple()
    );
    seed_inbound_message(
        &state,
        org.org_id,
        ticket,
        &sender,
        "Help please",
        &inbound_rfc,
    )
    .await;
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "ticket.sendConfirmation",
        json!({}),
        ticket_context(ticket, "ticket.created", "run-unknown", "send_confirmation"),
    )
    .await;
    assert_eq!(response.status(), 200, "unknown sender confirmation");
    let output = body_json(response).await["output"].clone();
    assert_eq!(output["status"], json!("queued"));
    assert_eq!(output["to"], json!(sender));
    assert_eq!(output["threaded"], json!(true));
    assert_eq!(
        confirmation_outbound_count(&state, org.org_id, ticket).await,
        1
    );
}

#[tokio::test]
async fn request_survey_without_org_setting_and_process_none_creates_no_survey() {
    let (state, app) = boot_with_transport(core_mail::TransportKind::None).await;
    let org = test_org(&app, "lifecycle-process-none").await;
    let board = default_board(&app, &org).await;
    let client = create_client(&app, &org, "No Transport Client").await;
    let email = format!("none-{}@lifecycle.test", Uuid::now_v7().simple());
    let contact = create_contact(&app, &org, client, &email).await;
    let ticket = create_ticket(
        &app,
        &org,
        board,
        "Process none ticket",
        Some(client),
        Some(contact),
    )
    .await;
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({ "minIntervalHours": 0, "tokenTtlDays": 14 }),
        ticket_context(
            ticket,
            "ticket.closed",
            "run-process-none",
            "request_survey",
        ),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["output"]["status"],
        json!("transport_not_configured")
    );
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org.org_id)
        .await
        .expect("set_org");
    let rows: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM csat_surveys WHERE org_id = $1 AND ticket_id = $2",
        org.org_id,
        ticket,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("none rows")
    .unwrap_or(0);
    tx.commit().await.expect("commit");
    assert_eq!(rows, 0, "process none transport creates no survey row");
}

// ===========================================================================
// 3. Code-backed nodes: threading, dedup, policy, checklist and permissions
// ===========================================================================

#[tokio::test]
async fn ticket_lifecycle_nodes_are_idempotent_scoped_and_permission_checked() {
    let (state, app) = boot().await;
    let org = test_org(&app, "lifecycle-nodes").await;
    let board = default_board(&app, &org).await;
    let client_id = create_client(&app, &org, "CSAT Client").await;
    let email = format!("client-{}@lifecycle.test", Uuid::now_v7().simple());
    let contact_id = create_contact(&app, &org, client_id, &email).await;
    let ticket = create_ticket(
        &app,
        &org,
        board,
        "Printer is down",
        Some(client_id),
        Some(contact_id),
    )
    .await;

    // Seed the inbound message that opened the ticket so confirmation can
    // thread to it.
    let inbound_rfc = format!("inbound-{}@lifecycle.test", Uuid::now_v7().simple());
    seed_inbound_message(
        &state,
        org.org_id,
        ticket,
        &email,
        "Printer is down",
        &inbound_rfc,
    )
    .await;

    // Confirmation: rendered copy, threaded headers, deterministic Message-ID
    // and a replayed node call settling the same ledger row.
    let ticket_number: String = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        let number: String = sqlx::query_scalar!(
            "SELECT number FROM tickets WHERE org_id = $1 AND id = $2",
            org.org_id,
            ticket,
        )
        .fetch_one(&mut *tx)
        .await
        .expect("ticket number");
        tx.commit().await.expect("commit");
        number
    };
    let confirmation_context =
        ticket_context(ticket, "ticket.created", "run-confirm", "send_confirmation");
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "ticket.sendConfirmation",
        json!({
            "subject": "[{{ticket.number}}] We received {{ticket.summary}}",
            "body": "Thanks — {{ticket.number}} is logged.",
        }),
        confirmation_context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200, "confirmation node succeeds");
    let output = body_json(response).await["output"].clone();
    assert_eq!(output["status"], json!("queued"));
    assert_eq!(output["to"], json!(email));
    assert_eq!(output["threaded"], json!(true));
    let message_id = output["messageId"].as_str().expect("message id");
    assert_eq!(
        confirmation_outbound_count(&state, org.org_id, ticket).await,
        1
    );
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        let row = sqlx::query!(
            "SELECT subject, body_text, in_reply_to FROM email_messages \
             WHERE org_id = $1 AND id = $2",
            org.org_id,
            message_id.parse::<Uuid>().unwrap(),
        )
        .fetch_one(&mut *tx)
        .await
        .expect("outbound row");
        let subject = row.subject.expect("subject");
        let body_text = row.body_text.expect("body_text");
        let in_reply_to = row.in_reply_to;
        assert!(
            subject.contains(&format!("[{ticket_number}]"))
                && subject.contains("We received Printer is down"),
            "{subject}"
        );
        assert!(body_text.contains("is logged"), "{body_text}");
        assert_eq!(in_reply_to.as_deref(), Some(inbound_rfc.as_str()));
        tx.commit().await.expect("commit");
    }
    let replay = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "ticket.sendConfirmation",
        json!({}),
        confirmation_context,
    )
    .await;
    assert_eq!(replay.status(), 200);
    let replay_output = body_json(replay).await["output"].clone();
    assert_eq!(replay_output["status"], json!("already_queued"));
    assert_eq!(
        confirmation_outbound_count(&state, org.org_id, ticket).await,
        1,
        "retrying the same node invocation never sends a second confirmation"
    );

    // Checklist: append-only node, missing text refused.
    let checklist_context = ticket_context(ticket, "ticket.created", "run-check", "add_checklist");
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "ticket.addChecklistItem",
        json!({ "text": "Confirm the replacement printer" }),
        checklist_context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200, "checklist add succeeds");
    let item_id = body_json(response).await["output"]["itemId"]
        .as_str()
        .expect("item id")
        .to_string();
    assert!(!item_id.is_empty());
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "ticket.addChecklistItem",
        json!({ "text": "   " }),
        checklist_context,
    )
    .await;
    assert_eq!(response.status(), 422, "blank checklist text is refused");
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org.org_id)
        .await
        .expect("set_org");
    let checklist_count: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM checklist_items WHERE org_id = $1 AND ticket_id = $2",
        org.org_id,
        ticket,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("checklist count")
    .unwrap_or(0);
    tx.commit().await.expect("commit");
    assert_eq!(checklist_count, 1);

    // CSAT: first request queues and sends one tokenized survey; replay is
    // inert; a second ticket for the same client inside the interval is
    // ledgered as skipped_min_interval with no second mail.
    let csat_context = ticket_context(ticket, "ticket.closed", "run-csat", "request_survey");
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({
            "minIntervalHours": 168,
            "tokenTtlDays": 14,
            "quietFrom": "",
            "quietUntil": "",
            "delay": "",
        }),
        csat_context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200, "csat request succeeds");
    let csat_output = body_json(response).await["output"].clone();
    assert_eq!(csat_output["status"], json!("queued"), "{csat_output}");
    let survey_id: Uuid = csat_output["surveyId"].as_str().unwrap().parse().unwrap();
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        let row = sqlx::query!(
            "SELECT status, contact_email, token_hash FROM csat_surveys \
             WHERE org_id = $1 AND id = $2",
            org.org_id,
            survey_id,
        )
        .fetch_one(&mut *tx)
        .await
        .expect("survey row");
        assert_eq!(row.status, "sent");
        assert_eq!(row.contact_email, email);
        let hash = row.token_hash;
        let mail = sqlx::query_scalar!(
            "SELECT body_text FROM email_messages \
             WHERE org_id = $1 AND ticket_id = $2 AND direction = 'outbound' \
             ORDER BY created_at DESC LIMIT 1",
            org.org_id,
            ticket,
        )
        .fetch_one(&mut *tx)
        .await
        .expect("survey mail")
        .expect("survey mail body");
        let token = mail
            .split("token=")
            .nth(1)
            .and_then(|tail| tail.split_whitespace().next())
            .expect("tokenized link");
        assert_eq!(
            hex::encode(Sha256::digest(token.as_bytes())),
            hash,
            "stored hash matches the emailed raw token"
        );
        tx.commit().await.expect("commit");
    }
    let replay = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({ "minIntervalHours": 168, "tokenTtlDays": 14 }),
        csat_context,
    )
    .await;
    assert_eq!(replay.status(), 200);
    assert_eq!(
        body_json(replay).await["output"]["status"],
        json!("skipped_already_exists")
    );

    let second_ticket = create_ticket(
        &app,
        &org,
        board,
        "Second ticket",
        Some(client_id),
        Some(contact_id),
    )
    .await;
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({ "minIntervalHours": 168, "tokenTtlDays": 14 }),
        ticket_context(
            second_ticket,
            "ticket.closed",
            "run-csat-2",
            "request_survey",
        ),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["output"]["status"],
        json!("skipped_min_interval")
    );
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org.org_id)
        .await
        .expect("set_org");
    let row = sqlx::query!(
        "SELECT status, skip_reason FROM csat_surveys WHERE org_id = $1 AND ticket_id = $2",
        org.org_id,
        second_ticket,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("skipped survey");
    assert_eq!(row.status, "skipped");
    assert_eq!(row.skip_reason.as_deref(), Some("min_interval"));
    tx.commit().await.expect("commit");

    // Quiet hours alone defer instead of sending.
    let quiet_ticket = create_ticket(
        &app,
        &org,
        board,
        "Quiet hours ticket",
        Some(client_id),
        Some(contact_id),
    )
    .await;
    let now = Utc::now();
    let quiet_from = (now - Duration::minutes(30)).format("%H:%M").to_string();
    let quiet_until = (now + Duration::minutes(30)).format("%H:%M").to_string();
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({
            "minIntervalHours": 0,
            "tokenTtlDays": 14,
            "quietFrom": quiet_from,
            "quietUntil": quiet_until,
            "delay": "",
        }),
        ticket_context(
            quiet_ticket,
            "ticket.closed",
            "run-csat-3",
            "request_survey",
        ),
    )
    .await;
    assert_eq!(response.status(), 200);
    let quiet_output = body_json(response).await["output"].clone();
    assert_eq!(quiet_output["status"], json!("scheduled"));
    let quiet_scheduled = chrono::DateTime::parse_from_rfc3339(
        quiet_output["scheduledFor"].as_str().expect("scheduledFor"),
    )
    .expect("rfc3339")
    .with_timezone(&Utc);
    assert!(
        quiet_scheduled > now + Duration::minutes(25),
        "quiet window alone defers the survey to the window end"
    );
    assert!(
        quiet_scheduled < now + Duration::hours(2),
        "quiet deferral is not the longer delay"
    );

    // A delay adds wait time on top of quiet hours, and the link validity
    // window starts from scheduled delivery rather than request time.
    let delayed_ticket = create_ticket(
        &app,
        &org,
        board,
        "Delayed ticket",
        Some(client_id),
        Some(contact_id),
    )
    .await;
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({
            "minIntervalHours": 0,
            "tokenTtlDays": 14,
            "quietFrom": quiet_from,
            "quietUntil": quiet_until,
            "delay": "2h",
        }),
        ticket_context(
            delayed_ticket,
            "ticket.closed",
            "run-csat-3b",
            "request_survey",
        ),
    )
    .await;
    assert_eq!(response.status(), 200);
    let delayed_output = body_json(response).await["output"].clone();
    assert_eq!(delayed_output["status"], json!("scheduled"));
    let scheduled_for = chrono::DateTime::parse_from_rfc3339(
        delayed_output["scheduledFor"]
            .as_str()
            .expect("scheduledFor"),
    )
    .expect("rfc3339")
    .with_timezone(&Utc);
    assert!(
        scheduled_for >= now + Duration::hours(2),
        "delay and quiet window keep the survey in the future"
    );
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        let expires_at: chrono::DateTime<Utc> = sqlx::query_scalar!(
            "SELECT token_expires_at FROM csat_surveys WHERE org_id = $1 AND ticket_id = $2",
            org.org_id,
            delayed_ticket,
        )
        .fetch_one(&mut *tx)
        .await
        .expect("scheduled survey expiry");
        tx.commit().await.expect("commit");
        assert!(
            expires_at >= scheduled_for + Duration::days(14) - Duration::seconds(1),
            "link expiry starts from scheduled delivery, not request time"
        );
    }

    // Delayed surveys respect the interval against pending scheduled sends,
    // and a deferred send re-checks the interval at delivery time.
    let interval_client = create_client(&app, &org, "Delayed Interval Client").await;
    let interval_email = format!("delayed-{}@lifecycle.test", Uuid::now_v7().simple());
    let interval_contact = create_contact(&app, &org, interval_client, &interval_email).await;
    let first_delayed = create_ticket(
        &app,
        &org,
        board,
        "First delayed survey",
        Some(interval_client),
        Some(interval_contact),
    )
    .await;
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({
            "minIntervalHours": 24,
            "tokenTtlDays": 14,
            "quietFrom": "",
            "quietUntil": "",
            "delay": "3h",
        }),
        ticket_context(
            first_delayed,
            "ticket.closed",
            "run-delay-1",
            "request_survey",
        ),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["output"]["status"],
        json!("scheduled")
    );
    let second_delayed = create_ticket(
        &app,
        &org,
        board,
        "Second delayed survey",
        Some(interval_client),
        Some(interval_contact),
    )
    .await;
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({
            "minIntervalHours": 24,
            "tokenTtlDays": 14,
            "quietFrom": "",
            "quietUntil": "",
            "delay": "2h",
        }),
        ticket_context(
            second_delayed,
            "ticket.closed",
            "run-delay-2",
            "request_survey",
        ),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["output"]["status"],
        json!("skipped_min_interval"),
        "a pending survey scheduled within the interval blocks another"
    );

    // Two pending surveys already due (as after an outage) re-check the
    // interval at send time: only the first email is delivered.
    let due_a = create_ticket(
        &app,
        &org,
        board,
        "Due survey A",
        Some(interval_client),
        Some(interval_contact),
    )
    .await;
    let due_b = create_ticket(
        &app,
        &org,
        board,
        "Due survey B",
        Some(interval_client),
        Some(interval_contact),
    )
    .await;
    let raw_a = format!("raw-a-{}", Uuid::now_v7().simple());
    let raw_b = format!("raw-b-{}", Uuid::now_v7().simple());
    let (survey_a, survey_b) = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        let expires = Utc::now() + Duration::days(14);
        let due = Utc::now() - Duration::seconds(1);
        let survey_a = core_db::csat::queue_on(
            &mut tx,
            org.org_id,
            due_a,
            Some(interval_client),
            &interval_email,
            &hex::encode(Sha256::digest(raw_a.as_bytes())),
            expires,
            due,
            24,
        )
        .await
        .expect("pending survey A");
        let survey_b = core_db::csat::queue_on(
            &mut tx,
            org.org_id,
            due_b,
            Some(interval_client),
            &interval_email,
            &hex::encode(Sha256::digest(raw_b.as_bytes())),
            expires,
            due,
            24,
        )
        .await
        .expect("pending survey B");
        tx.commit().await.expect("commit");
        (survey_a, survey_b)
    };
    let first_send = internal_post(
        &app,
        "/api/internal/email/csat",
        json!({
            "org_id": org.org_id,
            "survey_id": survey_a,
            "ticket_id": due_a,
            "contact_email": interval_email,
            "token": raw_a,
        }),
    )
    .await;
    assert_eq!(first_send.status(), 200);
    assert_eq!(body_json(first_send).await["outcome"], json!("queued"));
    let second_send = internal_post(
        &app,
        "/api/internal/email/csat",
        json!({
            "org_id": org.org_id,
            "survey_id": survey_b,
            "ticket_id": due_b,
            "contact_email": interval_email,
            "token": raw_b,
        }),
    )
    .await;
    assert_eq!(second_send.status(), 200);
    assert_eq!(
        body_json(second_send).await["outcome"],
        json!("skipped_min_interval")
    );

    // No transport means no survey row and an honest typed status.
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org.org_id)
            .await
            .expect("set_org");
        core_db::settings::upsert_org_setting(
            &mut tx,
            org.org_id,
            registry::EMAIL_TRANSPORT,
            &json!("none"),
            org.user_id,
        )
        .await
        .expect("none transport");
        tx.commit().await.expect("commit");
    }
    let none_ticket = create_ticket(
        &app,
        &org,
        board,
        "None transport ticket",
        Some(client_id),
        Some(contact_id),
    )
    .await;
    let response = seam_node(
        &app,
        org.org_id,
        org.user_id,
        "csat.request",
        json!({ "minIntervalHours": 0, "tokenTtlDays": 14 }),
        ticket_context(none_ticket, "ticket.closed", "run-csat-4", "request_survey"),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["output"]["status"],
        json!("transport_not_configured")
    );
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org.org_id)
        .await
        .expect("set_org");
    let none_rows: i64 = sqlx::query_scalar!(
        "SELECT count(*)::bigint FROM csat_surveys WHERE org_id = $1 AND ticket_id = $2",
        org.org_id,
        none_ticket,
    )
    .fetch_one(&mut *tx)
    .await
    .expect("none rows")
    .unwrap_or(0);
    tx.commit().await.expect("commit");
    assert_eq!(none_rows, 0, "none transport creates no fake survey");

    // Permission boundary: a read-only author cannot run any of the three
    // new lifecycle nodes, and each refusal is audited.
    let viewer = add_user_with_role(&state, org.org_id, "read_only").await;
    let before_denied = audit_count(&state, org.org_id, "workflow.node_denied").await;
    let outbound_before_denied = confirmation_outbound_count(&state, org.org_id, ticket).await;
    for (node_id, params) in [
        (
            "ticket.sendConfirmation",
            json!({ "subject": "S", "body": "B" }),
        ),
        ("ticket.addChecklistItem", json!({ "text": "Nope" })),
        ("csat.request", json!({ "minIntervalHours": 0 })),
    ] {
        let response = seam_node(
            &app,
            org.org_id,
            viewer,
            node_id,
            params,
            ticket_context(ticket, "ticket.created", "run-denied", node_id),
        )
        .await;
        assert_eq!(response.status(), 403, "{node_id} requires authority");
    }
    assert!(
        audit_count(&state, org.org_id, "workflow.node_denied").await >= before_denied + 3,
        "each refusal is audited"
    );
    assert_eq!(
        confirmation_outbound_count(&state, org.org_id, ticket).await,
        outbound_before_denied,
        "denied confirmation wrote no second mail"
    );
}
