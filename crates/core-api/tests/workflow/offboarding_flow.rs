//! Offboarding default workflow flow (#411).
//!
//! Covers the shipped `offboarding` template's dual subject kinds, the matching
//! staff and client/portal step sets through simulation and manual starts, the
//! protected last-owner refusal, permission-checked seam actions for disabling
//! accounts and portal users, inventory/reassignment/revocation links, task
//! evidence and waiver gating, and org isolation on the touched paths.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use serde_json::{json, Value};
use sqlx::Row as _;
use uuid::Uuid;

const INTERNAL_TOKEN: &str = "offboarding-internal-token";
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

async fn fresh_org(app: &axum::Router, prefix: &str) -> (String, Uuid, Uuid) {
    let slug = format!("{prefix}-{}", Uuid::now_v7().simple());
    let token = register_org_token(app, "Offboarding Co", &slug).await;
    let response = send(app, Method::GET, "/api/v1/me", Some(&token), None).await;
    assert_eq!(response.status(), 200);
    let me = body_json(response).await;
    (
        token,
        me["org_id"].as_str().unwrap().parse().unwrap(),
        me["user_id"].as_str().unwrap().parse().unwrap(),
    )
}

async fn add_user_with_role(state: &AppState, org_id: Uuid, builtin: &str, label: &str) -> Uuid {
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
        &format!("{label}-{user_id}@offboarding.test"),
        label,
        &core_api::auth::password::hash(PASSWORD).expect("hash"),
        "UTC",
    )
    .await
    .expect("user insert");
    core_db::users::assign_role(&mut *tx, user_id, role)
        .await
        .expect("role assign");
    tx.commit().await.expect("commit");
    user_id
}

fn seam_context(kind: &str, subject_id: Option<Uuid>, inputs: Value) -> Value {
    let subject = match kind {
        "client" => json!({ "id": subject_id, "client_id": subject_id }),
        _ => json!({ "id": subject_id, "user_id": subject_id }),
    };
    json!({
        "event": {
            "subject_kind": kind,
            "subject_id": subject_id,
            "subject": subject,
            "inputs": inputs,
        },
        "event_type": "workflow.manual",
        "run_id": Uuid::now_v7(),
        "subject": subject,
        "subject_kind": kind,
        "subject_id": subject_id,
        "inputs": inputs,
    })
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

async fn default_board_id(app: &axum::Router, token: &str) -> Uuid {
    let response = send(app, Method::GET, "/api/v1/boards/nav", Some(token), None).await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    body.as_array()
        .and_then(|boards| {
            boards
                .iter()
                .find(|board| board["is_default"] == json!(true))
                .or_else(|| boards.first())
        })
        .and_then(|board| board["id"].as_str())
        .expect("default board id")
        .parse()
        .expect("board uuid")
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
        .expect("client uuid")
}

async fn create_portal_user(app: &axum::Router, token: &str, client_id: Uuid, email: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/portal-users"),
        Some(token),
        Some(json!({
            "email": email,
            "display_name": "Portal Contact",
            "password": PASSWORD,
            "role": "contact",
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "portal user create");
    body_json(response).await["id"]
        .as_str()
        .expect("portal user id")
        .parse()
        .expect("portal user uuid")
}

// ===========================================================================
// 1. Catalogue, dual-subject starts and matching step sets
// ===========================================================================

#[tokio::test]
async fn offboarding_template_validates_starts_both_subjects_and_renders_matching_steps() {
    let (state, app) = boot().await;
    let (owner, org_id, owner_id) = fresh_org(&app, "offboard-start").await;

    // The default install seeds the shipped template paused with lineage.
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
    let template = catalogue["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == json!("offboarding"))
        .expect("offboarding template is shipped");
    assert_eq!(template["version"], json!(1));
    assert_eq!(template["subject_kind"], json!("user"));
    assert_eq!(template["trigger_kind"], json!("manual"));
    assert_eq!(template["trigger_event"], json!("trigger.manual"));
    assert_eq!(template["execution_mode"], json!("deterministic"));
    assert_eq!(template["install_by_default"], json!(true));
    assert_eq!(template["external_side_effects"], json!(true));
    assert_eq!(
        template["document"]["subject_kinds"],
        json!(["user", "client"])
    );
    assert_eq!(
        template["document"]["duplicate_policy"],
        json!("refuse_active")
    );
    assert_eq!(template["steps"].as_array().map(Vec::len), Some(13));
    let installed = template["installed"].as_array().expect("default install");
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0]["lifecycle_state"], json!("paused"));
    let workflow_id: Uuid = installed[0]["workflow_id"]
        .as_str()
        .expect("installed workflow id")
        .parse()
        .expect("workflow uuid");

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/setup/confirm"),
        Some(&owner),
        Some(json!({ "enable": true })),
    )
    .await;
    assert_eq!(response.status(), 200, "confirm setup enables the workflow");
    assert_eq!(body_json(response).await["enabled"], json!(true));

    let staff_target = add_user_with_role(&state, org_id, "technician", "Leaver").await;
    let reassign_to = add_user_with_role(&state, org_id, "technician", "Receiver").await;
    let client_id = create_client(&app, &owner, "Offboarding Client").await;
    let portal_email = format!("portal-{}@offboarding.test", Uuid::now_v7().simple());

    // Staff simulation renders the staff step set only.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/simulate"),
        Some(&owner),
        Some(json!({
            "subject_kind": "user",
            "subject_id": staff_target,
            "inputs": { "reassign_to_user_id": reassign_to.to_string() }
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "staff simulation");
    let staff_sim = body_json(response).await;
    assert_eq!(staff_sim["mode"], json!("deterministic"));
    assert_eq!(staff_sim["uses_ai"], json!(false));
    let staff_ids: Vec<String> = staff_sim["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["node_id"].as_str().map(str::to_string))
        .collect();
    for expected in [
        "staff_disable",
        "staff_revoke_keys",
        "staff_revoke_shares",
        "staff_inventory",
        "staff_reassign",
        "staff_devices_task",
        "staff_credentials_task",
        "staff_open_work_task",
        "staff_final_review",
    ] {
        assert!(
            staff_ids.iter().any(|id| id == expected),
            "missing {expected}"
        );
    }
    assert!(!staff_ids.iter().any(|id| id.starts_with("client_")));
    assert_eq!(staff_sim["human_tasks"].as_array().map(Vec::len), Some(4));

    // Client simulation renders the portal step set only.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/simulate"),
        Some(&owner),
        Some(json!({
            "subject_kind": "client",
            "subject_id": client_id,
            "inputs": { "portal_user_email": portal_email }
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "client simulation");
    let client_sim = body_json(response).await;
    let client_ids: Vec<String> = client_sim["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["node_id"].as_str().map(str::to_string))
        .collect();
    for expected in [
        "client_disable_portal",
        "client_access_task",
        "client_devices_task",
        "client_open_requests_task",
        "client_final_review",
    ] {
        assert!(
            client_ids.iter().any(|id| id == expected),
            "missing {expected}"
        );
    }
    assert!(!client_ids.iter().any(|id| id.starts_with("staff_")));
    assert_eq!(client_sim["human_tasks"].as_array().map(Vec::len), Some(4));

    // Client simulation without a portal email takes the manual disable arm.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/simulate"),
        Some(&owner),
        Some(json!({ "subject_kind": "client", "subject_id": client_id, "inputs": {} })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let manual_sim = body_json(response).await;
    let manual_ids: Vec<String> = manual_sim["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["node_id"].as_str().map(str::to_string))
        .collect();
    assert!(manual_ids.iter().any(|id| id == "client_access_task"));
    assert!(!manual_ids.iter().any(|id| id == "client_disable_portal"));

    // Manual staff start queues the staff event with its reassignment input.
    let staff_key = Uuid::now_v7().to_string();
    let staff_body = json!({
        "subject_kind": "user",
        "subject_id": staff_target,
        "inputs": { "reassign_to_user_id": reassign_to.to_string() },
        "idempotency_key": staff_key,
    });
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(staff_body.clone()),
    )
    .await;
    assert_eq!(response.status(), 200, "staff manual start");
    let started = body_json(response).await;
    assert_eq!(started["subject_kind"], json!("user"));
    assert_eq!(started["subject_id"], json!(staff_target));
    let staff_job: Uuid = started["job_id"].as_str().expect("job id").parse().unwrap();
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let row = sqlx::query("SELECT payload FROM jobs WHERE id = $1")
        .bind(staff_job)
        .fetch_one(&mut *tx)
        .await
        .expect("job row");
    let payload: Value = row.get("payload");
    tx.commit().await.expect("commit");
    assert_eq!(payload["trigger_kind"], json!("manual"));
    assert_eq!(payload["event_type"], json!("workflow.manual"));
    assert_eq!(payload["event"]["subject_kind"], json!("user"));
    assert_eq!(
        payload["inputs"]["reassign_to_user_id"],
        json!(reassign_to.to_string())
    );

    // Same idempotency key replays the same job rather than queuing another.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(staff_body),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["job_id"], json!(staff_job));

    // Manual client start accepts the client subject kind.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "client",
            "subject_id": client_id,
            "inputs": { "portal_user_email": portal_email },
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "client manual start");
    let client_started = body_json(response).await;
    assert_eq!(client_started["subject_kind"], json!("client"));
    assert_eq!(client_started["subject_id"], json!(client_id));
    let client_job: Uuid = client_started["job_id"]
        .as_str()
        .expect("client job id")
        .parse()
        .unwrap();
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let row = sqlx::query("SELECT payload FROM jobs WHERE id = $1")
        .bind(client_job)
        .fetch_one(&mut *tx)
        .await
        .expect("client job row");
    let payload: Value = row.get("payload");
    tx.commit().await.expect("commit");
    assert_eq!(payload["event"]["subject_kind"], json!("client"));
    assert_eq!(payload["inputs"]["portal_user_email"], json!(portal_email));

    // A subject kind outside the document is refused before queueing.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({ "subject_kind": "ticket", "subject_id": Uuid::now_v7() })),
    )
    .await;
    assert_eq!(response.status(), 422, "ticket subject is not accepted");
    let _ = (owner_id, org_id);
}

// ===========================================================================
// 2. Protected last-owner refusal, disable, permission gates and idempotency
// ===========================================================================

#[tokio::test]
async fn protected_account_refusal_permission_gates_and_disable_idempotency() {
    let (state, app) = boot().await;
    let (owner, org_id, owner_id) = fresh_org(&app, "offboard-protect").await;
    let admin = add_user_with_role(&state, org_id, "admin", "Admin").await;
    let leaver = add_user_with_role(&state, org_id, "technician", "Leaver").await;
    let viewer = add_user_with_role(&state, org_id, "read_only", "Viewer").await;

    // Self-deactivation is a typed validation refusal.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "user.disable",
        json!({}),
        seam_context("user", Some(owner_id), json!({})),
    )
    .await;
    assert_eq!(response.status(), 422);
    let body = body_json(response).await;
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("cannot deactivate your own account"));

    // The last active owner cannot be disabled by another admin.
    let response = seam_node(
        &app,
        org_id,
        admin,
        "user.disable",
        json!({}),
        seam_context("user", Some(owner_id), json!({})),
    )
    .await;
    assert_eq!(
        response.status(),
        409,
        "last active owner is a typed conflict"
    );
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("conflict"));
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("last active owner"));
    let row = sqlx::query("SELECT is_active FROM users WHERE id = $1")
        .bind(owner_id)
        .fetch_one(&state.pool)
        .await
        .expect("owner row");
    let active: bool = row.get("is_active");
    assert!(active, "refused disable leaves the owner active");
    assert_eq!(audit_count(&state, org_id, "org_user.deactivated").await, 0);

    // A viewer cannot run the disable action through the seam.
    let response = seam_node(
        &app,
        org_id,
        viewer,
        "user.disable",
        json!({}),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(response.status(), 403, "permission matrix refusal");
    assert_eq!(
        body_json(response).await["error"]["reason"],
        json!("forbidden")
    );
    assert!(audit_count(&state, org_id, "workflow.node_denied").await >= 1);
    let row = sqlx::query("SELECT is_active FROM users WHERE id = $1")
        .bind(leaver)
        .fetch_one(&state.pool)
        .await
        .expect("leaver row");
    assert!(
        row.get::<bool, _>("is_active"),
        "denied disable wrote nothing"
    );

    // Owner disables the leaver through the permission-checked seam.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "user.disable",
        json!({}),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    let disabled = body_json(response).await;
    assert_eq!(disabled["output"]["alreadyInactive"], json!(false));
    assert_eq!(disabled["output"]["userId"], json!(leaver));
    let row = sqlx::query("SELECT is_active FROM users WHERE id = $1")
        .bind(leaver)
        .fetch_one(&state.pool)
        .await
        .expect("leaver row after disable");
    assert!(!row.get::<bool, _>("is_active"));
    assert!(
        audit_count(&state, org_id, "org_user.deactivated").await >= 1,
        "deactivation is audited"
    );
    assert!(
        audit_count(&state, org_id, "org_user.deleted").await == 0,
        "disable never deletes"
    );

    // Repeating the action is idempotent and does not duplicate the audit row.
    let first_audit = audit_count(&state, org_id, "org_user.deactivated").await;
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "user.disable",
        json!({}),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["output"]["alreadyInactive"],
        json!(true)
    );
    assert_eq!(
        audit_count(&state, org_id, "org_user.deactivated").await,
        first_audit
    );
    let row = sqlx::query("SELECT count(*)::bigint AS n FROM users WHERE id = $1")
        .bind(leaver)
        .fetch_one(&state.pool)
        .await
        .expect("user row");
    assert_eq!(row.get::<i64, _>("n"), 1, "history is preserved");
    let _ = owner;
}

// ===========================================================================
// 3. Inventory links, reassignment, revocations and portal disable
// ===========================================================================

#[tokio::test]
async fn inventory_reassignment_revocations_and_portal_disable_are_real_and_idempotent() {
    let (state, app) = boot().await;
    let (owner, org_id, owner_id) = fresh_org(&app, "offboard-actions").await;
    let leaver = add_user_with_role(&state, org_id, "technician", "Leaver").await;
    let receiver = add_user_with_role(&state, org_id, "technician", "Receiver").await;
    let viewer = add_user_with_role(&state, org_id, "read_only", "Viewer").await;

    // Real records associated with the leaver: an API key, share link, ticket
    // and project task.
    let api_key_id = Uuid::now_v7();
    let key_hash = format!("{}{}", Uuid::now_v7().simple(), Uuid::now_v7().simple());
    let share_id = Uuid::now_v7();
    let token_hash = format!("{}{}", Uuid::now_v7().simple(), Uuid::now_v7().simple());
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        core_db::webhooks::insert_api_key(
            &mut *tx,
            api_key_id,
            org_id,
            "Leaver sync key",
            &key_hash,
            "mrl_leaver",
            &["tickets:read".to_string()],
            leaver,
            None,
        )
        .await
        .expect("api key insert");
        core_db::share_links::insert(
            &mut *tx,
            &core_db::share_links::NewShareLink {
                id: share_id,
                org_id,
                subject_kind: core_domain::entities::ShareSubjectKind::SecretRecord,
                subject_id: Uuid::now_v7(),
                token_hash: token_hash.clone(),
                label: "Office VPN code".into(),
                created_by: leaver,
                expires_at: Utc::now() + Duration::days(7),
            },
        )
        .await
        .expect("share link insert");
        tx.commit().await.expect("commit seed");
    }

    let board = default_board_id(&app, &owner).await;
    let response = send(
        &app,
        Method::POST,
        "/api/v1/tickets",
        Some(&owner),
        Some(json!({
            "board_id": board,
            "title": "Leaver's open ticket",
            "priority": "p3",
            "assignee_id": leaver,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "ticket create");
    let ticket_id: Uuid = body_json(response).await["id"]
        .as_str()
        .expect("ticket id")
        .parse()
        .unwrap();

    let response = send(
        &app,
        Method::POST,
        "/api/v1/projects",
        Some(&owner),
        Some(json!({
            "name": format!("Leaver handover {}", Uuid::now_v7().simple()),
            "billing_method": "non_billable",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "project create");
    let project_id: Uuid = body_json(response).await["id"]
        .as_str()
        .expect("project id")
        .parse()
        .unwrap();
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/projects/{project_id}/tasks"),
        Some(&owner),
        Some(json!({
            "title": "Leaver's open task",
            "assignee_id": leaver,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "task create");
    let task_id: Uuid = body_json(response).await["id"]
        .as_str()
        .expect("task id")
        .parse()
        .unwrap();

    // Inventory lists the real records and never returns key material.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "user.offboardingInventory",
        json!({}),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    let inventory = body_json(response).await;
    let output = &inventory["output"];
    assert_eq!(output["userId"], json!(leaver));
    assert_eq!(output["apiKeys"][0]["id"], json!(api_key_id));
    assert_eq!(output["shareLinks"][0]["id"], json!(share_id));
    assert_eq!(output["shareLinks"][0]["label"], json!("Office VPN code"));
    assert!(output["openTickets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["id"] == json!(ticket_id)));
    assert!(output["projectTasks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["id"] == json!(task_id)));
    assert!(
        !inventory.to_string().contains(&key_hash),
        "inventory never returns key material"
    );
    assert!(!inventory.to_string().contains(&token_hash));

    // Reassignment moves open tickets and project tasks through normal writes.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "user.reassignOpenWork",
        json!({
            "toUserId": receiver,
            "includeTickets": true,
            "includeProjectTasks": true,
        }),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    let reassigned = body_json(response).await;
    assert!(reassigned["output"]["reassignedTicketIds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == &json!(ticket_id)));
    assert!(reassigned["output"]["reassignedProjectTaskIds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|id| id == &json!(task_id)));
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/tickets/{ticket_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["assignee_id"],
        json!(receiver),
        "ticket reassigned through the normal write path"
    );
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let row = sqlx::query("SELECT assignee_id FROM project_tasks WHERE id = $1")
        .bind(task_id)
        .fetch_one(&mut *tx)
        .await
        .expect("task row");
    assert_eq!(row.get::<Option<Uuid>, _>("assignee_id"), Some(receiver));
    tx.commit().await.expect("commit");

    // Repeat reassignment is a no-op.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "user.reassignOpenWork",
        json!({ "toUserId": receiver }),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["output"]["tickets"], json!(0));

    // API keys and owned share links are revoked, repeatable, audited.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "apiKey.revokeOwned",
        json!({}),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    let revoked_keys = body_json(response).await;
    assert_eq!(revoked_keys["output"]["revokedIds"], json!([api_key_id]));
    assert!(
        !revoked_keys.to_string().contains(&key_hash),
        "revoke response never returns key material"
    );
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "apiKey.revokeOwned",
        json!({}),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(body_json(response).await["output"]["count"], json!(0));

    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "secret.revokeOwnedShares",
        json!({}),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    let revoked_shares = body_json(response).await;
    assert_eq!(
        revoked_shares["output"]["revokedShareIds"],
        json!([share_id])
    );
    assert!(!revoked_shares.to_string().contains(&token_hash));
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "secret.revokeOwnedShares",
        json!({}),
        seam_context("user", Some(leaver), json!({})),
    )
    .await;
    assert_eq!(body_json(response).await["output"]["count"], json!(0));
    assert!(
        audit_count(&state, org_id, "apikey.revoked").await >= 1,
        "api key revoke audited"
    );
    assert!(
        audit_count(&state, org_id, "share_link.revoked").await >= 1,
        "share revoke audited"
    );

    // Portal disable resolves the portal user from the client subject and
    // email, requires portal admin permission, and preserves the row.
    let client_id = create_client(&app, &owner, "Portal Offboarding Client").await;
    let portal_email = format!("contact-{}@offboarding.test", Uuid::now_v7().simple());
    let portal_user_id = create_portal_user(&app, &owner, client_id, &portal_email).await;
    let params = json!({ "email": portal_email.clone() });
    let context = seam_context(
        "client",
        Some(client_id),
        json!({ "portal_user_email": portal_email.clone() }),
    );

    // A read-only viewer lacks the portal admin grant.
    let response = seam_node(
        &app,
        org_id,
        viewer,
        "portalUser.disable",
        params.clone(),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 403);
    assert_eq!(
        body_json(response).await["error"]["reason"],
        json!("forbidden")
    );

    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "portalUser.disable",
        params.clone(),
        context.clone(),
    )
    .await;
    assert_eq!(response.status(), 200, "portal user disabled");
    let disabled = body_json(response).await;
    assert_eq!(disabled["output"]["portalUserId"], json!(portal_user_id));
    assert_eq!(disabled["output"]["status"], json!("disabled"));
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let row = core_db::portal::get_portal_user(&mut *tx, org_id, portal_user_id)
        .await
        .expect("portal user row");
    tx.commit().await.expect("commit");
    assert_eq!(
        row.status,
        core_domain::entities::PortalUserStatus::Disabled,
        "portal user row preserved as disabled"
    );
    assert!(
        audit_count(&state, org_id, "portal.user_updated").await >= 1,
        "portal disable audited"
    );

    // Repeating portal disable is idempotent.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "portalUser.disable",
        params,
        context,
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["output"]["status"],
        json!("disabled")
    );
    let _ = owner;
}

// ===========================================================================
// 4. Task evidence/waiver gating and cross-org isolation
// ===========================================================================

#[tokio::test]
async fn offboarding_task_evidence_waiver_gating_and_org_isolation() {
    let (state, app) = boot().await;
    let (owner, org_id, owner_id) = fresh_org(&app, "offboard-tasks").await;
    let target = add_user_with_role(&state, org_id, "technician", "Leaver").await;

    let template = core_domain::workflow_templates::get("offboarding").expect("template");
    let doc = core_domain::workflow_document::WorkflowDocument::parse(&template.document)
        .expect("document validates");
    let review = doc.node("staff_final_review").expect("final review node");
    let evidence = review
        .params
        .get("evidence")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let checklist = review
        .params
        .get("checklist")
        .cloned()
        .unwrap_or_else(|| json!([]));

    let run_id = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let run = core_db::workflow_runs::insert_run(
            &mut tx,
            org_id,
            &core_db::workflow_runs::NewRun {
                rule_id: None,
                rule_name: "Offboarding".into(),
                rule_version: 1,
                rule_definition: template.document.clone(),
                catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
                trigger: core_domain::workflow_runs::RunTrigger::Manual,
                trigger_event_id: None,
                trigger_job_id: None,
                trigger_user_id: Some(owner_id),
                owner_user_id: Some(owner_id),
                subject_kind: Some("user".into()),
                subject_id: Some(target),
                inputs: json!({}),
                schedule_id: None,
                schedule_slot: None,
                resumed_from: None,
                resume_cursor: None,
            },
            core_domain::workflow_runs::RunStatus::Running,
        )
        .await
        .expect("run insert");
        tx.commit().await.expect("commit");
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
                rule_id: None,
                node_id: format!("staff_final_review_{index}"),
                iteration: 0,
                title: "Final access review".into(),
                instructions: Some("Confirm every offboarding item.".into()),
                assignee_kind: "user".into(),
                assignee_user_id: Some(owner_id),
                assignee_role: None,
                subject_kind: Some("user".into()),
                subject_id: Some(target),
                client_id: None,
                due_at: Some(Utc::now() + Duration::hours(48)),
                expires_at: Utc::now() + Duration::days(7),
                form: json!([]),
                checklist: checklist.clone(),
                evidence: evidence.clone(),
            },
        )
        .await
        .expect("task insert");
        tx.commit().await.expect("commit");
    }

    // Completion requires the evidence note declared on the template task.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&owner),
        Some(json!({ "fields": {}, "files": [] })),
    )
    .await;
    assert_eq!(response.status(), 422, "completion requires evidence note");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&owner),
        Some(json!({
            "note": "All access removed and evidence recorded.",
            "fields": {},
            "files": [],
        })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let completed = body_json(response).await;
    assert_eq!(completed["task"]["status"], json!("completed"));
    assert_eq!(completed["task"]["completed_by"], json!(owner_id));

    // Waiving requires a real recorded reason and records the actor.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/waive", task_ids[1]),
        Some(&owner),
        Some(json!({ "reason": "   " })),
    )
    .await;
    assert_eq!(response.status(), 422, "waiver requires a reason");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/waive", task_ids[1]),
        Some(&owner),
        Some(json!({ "reason": "Device recovery scheduled with the client" })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let waived = body_json(response).await;
    assert_eq!(waived["task"]["status"], json!("waived"));
    assert_eq!(
        waived["task"]["waiver_reason"],
        json!("Device recovery scheduled with the client")
    );
    assert_eq!(waived["task"]["completed_by"], json!(owner_id));

    // Another org cannot read or act on the task (RLS + tenant scope).
    let (other, _, _) = fresh_org(&app, "offboard-other").await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{}", task_ids[0]),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "other org cannot read the task");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[1]),
        Some(&other),
        Some(json!({ "note": "Wrong org", "fields": {}, "files": [] })),
    )
    .await;
    assert_eq!(response.status(), 404, "other org cannot complete the task");
}
