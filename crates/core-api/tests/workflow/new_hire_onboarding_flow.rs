//! HTTP + DB flows for the new-hire onboarding default workflow (#412).
//!
//! Covers default seeding and simulation, starting a new hire through the
//! normal invitation path (inactive user, roles, hashed invite token, invite
//! email, event, audit and run linkage), typed duplicate/invalid-role
//! refusals that create nothing, idempotent replay, acceptance observation
//! through `user.onboardingStatus`, task evidence and waiver gates, and
//! permission/RLS refusals.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use core_domain::workflow_runs::WORKFLOW_RESUME_JOB;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const INTERNAL_TOKEN: &str = "new-hire-internal-token";
const PASSWORD: &str = "correct-horse-battery";

async fn boot() -> (AppState, axum::Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([82; 32]);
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
    let token = register_org_token(app, "New Hire Co", &slug).await;
    let (org_id, user_id) = me(app, &token).await;
    (token, org_id, user_id)
}

async fn use_and_enable_template(app: &axum::Router, token: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/workflows/templates/new-hire-onboarding/use",
        Some(token),
        Some(json!({})),
    )
    .await;
    assert_eq!(response.status(), 200, "use new-hire template");
    let body = body_json(response).await;
    assert_eq!(body["template_key"], json!("new-hire-onboarding"));
    let id: Uuid = body["id"].as_str().expect("workflow id").parse().unwrap();
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{id}/setup/confirm"),
        Some(token),
        Some(json!({ "enable": true })),
    )
    .await;
    assert_eq!(response.status(), 200, "confirm setup");
    assert_eq!(body_json(response).await["enabled"], json!(true));
    id
}

fn start_payload(email: &str, key: Option<&str>, manager: Option<Uuid>) -> Value {
    let mut body = json!({
        "subject_kind": "user",
        "inputs": {
            "employee_name": "Ada Newhire",
            "employee_email": email,
            "role": "technician",
            "additional_roles": "senior_tech",
            "start_date": "2027-02-01",
            "equipment_notes": "Laptop and toolbox",
            "licence_notes": "Microsoft 365 E3",
            "required_training": "Security policy"
        }
    });
    if let Some(manager) = manager {
        body["inputs"]["manager_user_id"] = json!(manager.to_string());
    }
    if let Some(key) = key {
        body["idempotency_key"] = json!(key);
    }
    body
}

async fn org_count(state: &AppState, org_id: Uuid, sql: &str) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar(sql)
        .bind(org_id)
        .fetch_one(&mut *tx)
        .await
        .expect("count");
    tx.commit().await.expect("commit");
    count
}

async fn org_count_uuid(state: &AppState, org_id: Uuid, id: Uuid, sql: &str) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar(sql)
        .bind(org_id)
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .expect("count");
    tx.commit().await.expect("commit");
    count
}

async fn org_count_entity(state: &AppState, org_id: Uuid, entity_id: &str, sql: &str) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar(sql)
        .bind(org_id)
        .bind(entity_id)
        .fetch_one(&mut *tx)
        .await
        .expect("count");
    tx.commit().await.expect("commit");
    count
}

async fn org_count_text(state: &AppState, org_id: Uuid, text: &str, sql: &str) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar(sql)
        .bind(org_id)
        .bind(text)
        .fetch_one(&mut *tx)
        .await
        .expect("count");
    tx.commit().await.expect("commit");
    count
}

fn seam_context(kind: &str, subject_id: Uuid, inputs: Value) -> Value {
    let subject = json!({
        "id": subject_id,
        "user_id": subject_id,
        "display_name": "Ada Newhire",
        "email": "ada@example.test",
        "is_active": false,
    });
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

async fn invite_and_accept_technician(
    app: &axum::Router,
    owner: &str,
    slug: &str,
) -> (Uuid, String) {
    let email = format!("tech-{slug}-{}@newhire.test", Uuid::now_v7().simple());
    let response = send(
        app,
        Method::POST,
        "/api/v1/org/users",
        Some(owner),
        Some(json!({
            "email": email,
            "display_name": "Technician",
            "role": "technician",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "invite technician");
    let invite = body_json(response).await;
    let user_id: Uuid = invite["id"].as_str().expect("user id").parse().unwrap();
    let setup_token = invite["invite"]["setup_token"]
        .as_str()
        .expect("setup token")
        .to_string();
    let accept = send(
        app,
        Method::POST,
        "/api/v1/org/users/accept-invite",
        None,
        Some(json!({
            "token": setup_token,
            "password": PASSWORD,
            "timezone": "UTC",
        })),
    )
    .await;
    assert_eq!(accept.status(), 200, "accept invite");
    let token = body_json(accept).await["access_token"]
        .as_str()
        .expect("technician token")
        .to_string();
    (user_id, token)
}

// ===========================================================================
// 1. Template seeding, typed refusals, invite path and idempotent start
// ===========================================================================

#[tokio::test]
async fn new_hire_template_seeds_and_start_invites_user_once_through_normal_path() {
    let (state, app) = boot().await;
    let slug = format!("newhire-start-{}", Uuid::now_v7().simple());
    let (owner, org_id, owner_id) = fresh_org(&app, &slug).await;

    // Seeded catalogue entry: deterministic, default, paused with lineage.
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
        .find(|t| t["key"] == json!("new-hire-onboarding"))
        .expect("new-hire-onboarding is shipped");
    assert_eq!(template["subject_kind"], json!("user"));
    assert_eq!(template["trigger_kind"], json!("manual"));
    assert_eq!(template["execution_mode"], json!("deterministic"));
    assert_eq!(template["install_by_default"], json!(true));
    assert_eq!(template["external_side_effects"], json!(true));
    assert_eq!(template["document"]["allow_new_subject"], json!(true));
    assert_eq!(
        template["document"]["duplicate_policy"],
        json!("refuse_active")
    );
    assert_eq!(template["installed"][0]["lifecycle_state"], json!("paused"));
    let input_keys: Vec<&str> = template["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["key"].as_str())
        .collect();
    for key in [
        "employee_name",
        "employee_email",
        "role",
        "additional_roles",
        "start_date",
        "manager_user_id",
        "equipment_notes",
        "licence_notes",
        "required_training",
    ] {
        assert!(input_keys.contains(&key), "template input {key}");
    }

    let workflow_id = use_and_enable_template(&app, &owner).await;

    // Missing idempotency key, missing email, invalid role and duplicate email
    // all refuse before creating any user, invite, job or email.
    let email = format!("ada-{}@newhire.test", Uuid::now_v7().simple());
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(start_payload(&email, None, Some(owner_id))),
    )
    .await;
    assert_eq!(
        response.status(),
        422,
        "new user start needs idempotency key"
    );

    let bad_role_email = format!("bad-role-{}@newhire.test", Uuid::now_v7().simple());
    let mut payload = start_payload(&bad_role_email, Some(&Uuid::now_v7().to_string()), None);
    payload["inputs"]["role"] = json!("wizard");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(payload),
    )
    .await;
    assert_eq!(response.status(), 422);
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("invalid_org_role"));

    let missing_email = start_payload(&email, Some(&Uuid::now_v7().to_string()), None);
    let mut missing_email = missing_email;
    missing_email["inputs"]
        .as_object_mut()
        .unwrap()
        .remove("employee_email");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(missing_email),
    )
    .await;
    assert_eq!(response.status(), 422);
    assert_eq!(
        body_json(response).await["error"]["reason"],
        json!("validation_failed")
    );

    // An existing user email is a typed duplicate refusal before any create.
    let existing_email = format!("existing-{}@newhire.test", Uuid::now_v7().simple());
    let response = send(
        &app,
        Method::POST,
        "/api/v1/org/users",
        Some(&owner),
        Some(json!({
            "email": existing_email,
            "display_name": "Existing Person",
            "role": "technician",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let before_users = org_count(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM users WHERE org_id = $1",
    )
    .await;
    let before_invites = org_count(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM user_invites WHERE org_id = $1",
    )
    .await;
    let before_jobs = org_count(
        &state,
        org_id,
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1",
    )
    .await;
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(start_payload(
            &existing_email,
            Some(&Uuid::now_v7().to_string()),
            None,
        )),
    )
    .await;
    assert_eq!(response.status(), 409, "duplicate email refuses typed");
    assert_eq!(
        body_json(response).await["error"]["reason"],
        json!("user_email_taken")
    );
    assert_eq!(
        org_count(
            &state,
            org_id,
            "SELECT count(*)::bigint FROM users WHERE org_id = $1"
        )
        .await,
        before_users,
        "duplicate refusal creates no user"
    );
    assert_eq!(
        org_count(
            &state,
            org_id,
            "SELECT count(*)::bigint FROM user_invites WHERE org_id = $1"
        )
        .await,
        before_invites,
        "duplicate refusal creates no invite"
    );
    assert_eq!(
        org_count(
            &state,
            org_id,
            "SELECT count(*)::bigint FROM jobs WHERE org_id = $1"
        )
        .await,
        before_jobs,
        "duplicate refusal queues no job"
    );
    // The refused attempts above created no user at all for their emails.
    assert_eq!(
        org_count_text(
            &state,
            org_id,
            &email,
            "SELECT count(*)::bigint FROM users WHERE org_id = $1 AND email = $2"
        )
        .await,
        0
    );
    assert_eq!(
        org_count_text(
            &state,
            org_id,
            &bad_role_email,
            "SELECT count(*)::bigint FROM users WHERE org_id = $1 AND email = $2"
        )
        .await,
        0
    );

    // Valid start creates the inactive invited user, both roles, hashed
    // token, invite email, event, audit and the queued run job.
    let key = Uuid::now_v7().to_string();
    let payload = start_payload(&email, Some(&key), Some(owner_id));
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(payload.clone()),
    )
    .await;
    assert_eq!(response.status(), 200, "new hire start");
    let first = body_json(response).await;
    let user_id: Uuid = first["subject_id"]
        .as_str()
        .expect("created user id")
        .parse()
        .unwrap();
    assert_eq!(first["subject_kind"], json!("user"));
    let setup_token = first["invite"]["setup_token"]
        .as_str()
        .expect("setup token returned once")
        .to_string();
    assert!(!setup_token.is_empty());
    let job_id: Uuid = first["job_id"].as_str().expect("job id").parse().unwrap();

    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let user: (bool, String, String, String) = sqlx::query_as(
        "SELECT is_active, password_hash, email, display_name FROM users WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .expect("created user row");
    assert!(!user.0, "the invited user starts inactive");
    assert!(user.1.starts_with("$invited$"), "no usable password is set");
    assert_eq!(user.2, email);
    assert_eq!(user.3, "Ada Newhire");
    let roles: Vec<String> = sqlx::query_scalar(
        "SELECT r.builtin FROM user_roles ur JOIN roles r ON r.id = ur.role_id \
         WHERE r.org_id = $1 AND ur.user_id = $2 AND r.builtin IS NOT NULL ORDER BY r.builtin",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await
    .expect("roles");
    assert!(roles.contains(&"technician".to_string()));
    assert!(roles.contains(&"senior_tech".to_string()));
    let invite: (String, Option<chrono::DateTime<Utc>>, chrono::DateTime<Utc>) = sqlx::query_as(
        "SELECT token_hash, used_at, expires_at FROM user_invites WHERE org_id = $1 AND user_id = $2",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .expect("invite row");
    let expected_hash: String = Sha256::digest(setup_token.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(invite.0, expected_hash, "only the token hash is stored");
    assert!(invite.1.is_none(), "invite is unused before acceptance");
    assert!(invite.2 > Utc::now(), "invite expires in the future");
    let job: (String, Value) =
        sqlx::query_as("SELECT kind, payload FROM jobs WHERE org_id = $1 AND id = $2")
            .bind(org_id)
            .bind(job_id)
            .fetch_one(&mut *tx)
            .await
            .expect("job row");
    assert_eq!(job.0, WORKFLOW_RESUME_JOB);
    assert_eq!(job.1["op"], json!("start"));
    assert_eq!(job.1["subject_kind"], json!("user"));
    assert_eq!(job.1["subject_id"], json!(user_id.to_string()));
    assert_eq!(job.1["starter_user_id"], json!(owner_id.to_string()));
    assert_eq!(job.1["event"]["subject"]["is_active"], json!(false));
    assert_eq!(job.1["event"]["inputs"]["employee_email"], json!(email));
    let audit_detail: Value = sqlx::query_scalar(
        "SELECT detail FROM audit_events WHERE org_id = $1 AND action = 'workflow.new_hire_invited' AND entity_id = $2",
    )
    .bind(org_id)
    .bind(user_id.to_string())
    .fetch_one(&mut *tx)
    .await
    .expect("workflow invite audit");
    assert_eq!(audit_detail["requested_by"], json!(owner_id.to_string()));
    let roles_audit: Vec<String> = audit_detail["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(roles_audit.contains(&"technician".to_string()));
    assert!(roles_audit.contains(&"senior_tech".to_string()));
    tx.commit().await.expect("commit");

    assert_eq!(
        org_count_entity(
            &state,
            org_id,
            &user_id.to_string(),
            "SELECT count(*)::bigint FROM audit_events WHERE org_id = $1 AND action = 'org_user.invited' AND entity_id = $2"
        )
        .await,
        1
    );
    assert_eq!(
        org_count_entity(
            &state,
            org_id,
            &user_id.to_string(),
            "SELECT count(*)::bigint FROM outbox_events WHERE org_id = $1 AND event_type = 'user.invited' AND entity_id = $2"
        )
        .await,
        1
    );
    assert_eq!(
        org_count_text(
            &state,
            org_id,
            &email,
            "SELECT count(*)::bigint FROM email_messages WHERE org_id = $1 AND direction = 'outbound' AND $2 = ANY(to_addresses)"
        )
        .await,
        1,
        "the invitation email was queued through the normal ledger"
    );

    // Replaying the same key and payload returns the same user/job/token and
    // creates no second user, invite, job, event or email.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(payload.clone()),
    )
    .await;
    assert_eq!(response.status(), 200, "idempotent replay");
    let replay = body_json(response).await;
    assert_eq!(replay["subject_id"], json!(user_id.to_string()));
    assert_eq!(replay["job_id"], json!(job_id.to_string()));
    assert_eq!(
        replay["invite"]["setup_token"],
        json!(setup_token),
        "replay returns the same setup token"
    );
    assert_eq!(
        org_count(
            &state,
            org_id,
            "SELECT count(*)::bigint FROM user_invites WHERE org_id = $1"
        )
        .await,
        before_invites + 1
    );
    assert_eq!(
        org_count_uuid(
            &state,
            org_id,
            user_id,
            "SELECT count(*)::bigint FROM users WHERE org_id = $1 AND id = $2"
        )
        .await,
        1
    );
    assert_eq!(
        org_count_text(
            &state,
            org_id,
            &email,
            "SELECT count(*)::bigint FROM email_messages WHERE org_id = $1 AND direction = 'outbound' AND $2 = ANY(to_addresses)"
        )
        .await,
        1,
        "replay queues no second invitation email"
    );

    // Same key with a different payload is a typed conflict.
    let mut changed = payload.clone();
    changed["inputs"]["employee_name"] = json!("Someone Else");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(changed),
    )
    .await;
    assert_eq!(response.status(), 409);
    assert_eq!(
        body_json(response).await["error"]["reason"],
        json!("idempotency_key_reused")
    );

    // The invited person accepts through the public accept-invite route.
    let accept = send(
        &app,
        Method::POST,
        "/api/v1/org/users/accept-invite",
        None,
        Some(json!({
            "token": setup_token,
            "password": PASSWORD,
            "timezone": "UTC",
        })),
    )
    .await;
    assert_eq!(accept.status(), 200, "invite acceptance works");
    let active: bool = sqlx::query_scalar("SELECT is_active FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&state.pool)
        .await
        .expect("user active");
    assert!(active);

    // The onboarding status node observes acceptance and real roles without
    // returning any token material.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "user.onboardingStatus",
        json!({}),
        seam_context("user", user_id, json!({})),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    let output = &body["output"];
    assert_eq!(output["userId"], json!(user_id.to_string()));
    assert_eq!(output["isActive"], json!(true));
    assert_eq!(output["inviteState"], json!("active"));
    let observed_roles: Vec<&str> = output["roles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(observed_roles.contains(&"technician"));
    assert!(observed_roles.contains(&"senior_tech"));
    let text = body.to_string();
    assert!(!text.contains(&setup_token), "never returns setup token");
    assert!(!text.contains(&expected_hash), "never returns token hash");
}

#[tokio::test]
async fn onboarding_template_simulates_starter_and_manager_tasks_and_is_applicable() {
    let (_state, app) = boot().await;
    let slug = format!("newhire-sim-{}", Uuid::now_v7().simple());
    let (owner, _org_id, owner_id) = fresh_org(&app, &slug).await;
    let workflow_id = use_and_enable_template(&app, &owner).await;

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/simulate"),
        Some(&owner),
        Some(json!({
            "subject_kind": "user",
            "inputs": {
                "employee_name": "Sim Person",
                "employee_email": format!("sim-{}@newhire.test", Uuid::now_v7().simple()),
                "role": "technician",
                "manager_user_id": owner_id.to_string()
            }
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "manager simulation");
    let sim = body_json(response).await;
    assert_eq!(sim["mode"], json!("deterministic"));
    assert_eq!(sim["uses_ai"], json!(false));
    let ids: Vec<&str> = sim["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["node_id"].as_str())
        .collect();
    for expected in [
        "invite_status",
        "manager_account_role_task",
        "manager_idp_account_task",
        "manager_licences_task",
        "manager_equipment_task",
        "manager_training_signoff_task",
        "manager_final_review_task",
        "done",
    ] {
        assert!(ids.contains(&expected), "missing manager step {expected}");
    }
    assert_eq!(sim["human_tasks"].as_array().map(Vec::len), Some(6));
    for task in sim["human_tasks"].as_array().unwrap() {
        assert_eq!(task["assignee"]["kind"], json!("user"));
        assert_eq!(task["assignee"]["userId"], json!(owner_id.to_string()));
        assert!(task["dueAt"].is_string());
        assert_eq!(task["evidence"]["requireNote"], json!(true));
    }

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/simulate"),
        Some(&owner),
        Some(json!({
            "subject_kind": "user",
            "inputs": {
                "employee_name": "Sim Person",
                "employee_email": format!("sim-{}@newhire.test", Uuid::now_v7().simple()),
                "role": "technician"
            }
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "starter simulation");
    let starter_sim = body_json(response).await;
    let ids: Vec<&str> = starter_sim["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["node_id"].as_str())
        .collect();
    for expected in [
        "starter_account_role_task",
        "starter_idp_account_task",
        "starter_licences_task",
        "starter_equipment_task",
        "starter_training_signoff_task",
        "starter_final_review_task",
    ] {
        assert!(ids.contains(&expected), "missing starter step {expected}");
    }
    assert_eq!(starter_sim["human_tasks"].as_array().map(Vec::len), Some(6));
    for task in starter_sim["human_tasks"].as_array().unwrap() {
        assert_eq!(task["assignee"]["kind"], json!("starter"));
    }

    // The enabled workflow is applicable to an existing user record, so the
    // user record panel can show its run and tasks.
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflows/applicable?subject_kind=user&subject_id={owner_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let applicable = body_json(response).await;
    assert!(applicable["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["id"] == json!(workflow_id.to_string())));
}

// ===========================================================================
// 2. Task evidence, waivers, permissions and RLS isolation
// ===========================================================================

#[tokio::test]
async fn onboarding_tasks_require_evidence_and_waiver_records_actor_and_org_scope() {
    let (state, app) = boot().await;
    let slug = format!("newhire-tasks-{}", Uuid::now_v7().simple());
    let (owner, org_id, owner_id) = fresh_org(&app, &slug).await;
    let workflow_id = use_and_enable_template(&app, &owner).await;

    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let run = core_db::workflow_runs::insert_run(
        &mut tx,
        org_id,
        &core_db::workflow_runs::NewRun {
            rule_id: Some(workflow_id),
            rule_name: "New-hire onboarding".into(),
            rule_version: 1,
            rule_definition: core_domain::workflow_templates::get("new-hire-onboarding")
                .expect("template")
                .document,
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: core_domain::workflow_runs::RunTrigger::Manual,
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(owner_id),
            owner_user_id: Some(owner_id),
            subject_kind: Some("user".into()),
            subject_id: Some(owner_id),
            inputs: json!({}),
            schedule_id: None,
            schedule_slot: None,
            resumed_from: None,
            resume_cursor: None,
        },
        core_domain::workflow_runs::RunStatus::Running,
    )
    .await
    .expect("run");
    tx.commit().await.expect("commit run");

    let now = Utc::now();
    let idp_task = Uuid::now_v7();
    let training_task = Uuid::now_v7();
    for (task_id, node_id, title, form, evidence) in [
        (
            idp_task,
            "starter_idp_account_task",
            "Set up identity-provider account",
            json!([
                { "key": "provider", "type": "text", "required": true },
                { "key": "username", "type": "text", "required": true },
                { "key": "completed_on", "type": "date", "required": true }
            ]),
            json!({ "requireNote": true, "requiredFields": ["provider", "username", "completed_on"] }),
        ),
        (
            training_task,
            "starter_training_signoff_task",
            "Complete training and policy sign-off",
            json!([
                { "key": "acknowledged_by", "type": "text", "required": true },
                { "key": "acknowledged_on", "type": "date", "required": true },
                { "key": "training_summary", "type": "long_text", "required": true }
            ]),
            json!({
                "requireNote": true,
                "requiredFields": ["acknowledged_by", "acknowledged_on", "training_summary"]
            }),
        ),
    ] {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        core_db::workflow_tasks::insert_task(
            &mut tx,
            task_id,
            &core_db::workflow_tasks::NewTask {
                org_id,
                run_id: run.id,
                rule_id: Some(workflow_id),
                node_id: node_id.into(),
                iteration: 0,
                title: title.into(),
                instructions: Some("Complete the onboarding step with evidence.".into()),
                assignee_kind: "user".into(),
                assignee_user_id: Some(owner_id),
                assignee_role: None,
                subject_kind: Some("user".into()),
                subject_id: Some(owner_id),
                client_id: None,
                due_at: Some(now + Duration::days(2)),
                expires_at: now + Duration::days(7),
                form,
                checklist: json!(["Record what was done"]),
                evidence,
            },
        )
        .await
        .expect("task");
        tx.commit().await.expect("commit task");
    }

    // Completion without the required note/fields is refused.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{idp_task}/complete"),
        Some(&owner),
        Some(json!({ "note": "Done but without fields" })),
    )
    .await;
    assert_eq!(response.status(), 422, "required fields gate completion");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{idp_task}/complete"),
        Some(&owner),
        Some(json!({
            "fields": {
                "provider": "Entra ID",
                "username": "ada@newhire.test",
                "completed_on": "2027-02-01"
            }
        })),
    )
    .await;
    assert_eq!(response.status(), 422, "evidence note is required");

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{idp_task}/complete"),
        Some(&owner),
        Some(json!({
            "note": "Identity-provider account confirmed in Entra ID.",
            "fields": {
                "provider": "Entra ID",
                "username": "ada@newhire.test",
                "completed_on": "2027-02-01"
            }
        })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let completed = body_json(response).await;
    assert_eq!(completed["task"]["status"], json!("completed"));
    assert_eq!(
        completed["task"]["completed_by"],
        json!(owner_id.to_string())
    );
    assert!(completed["task"]["completed_at"].is_string());
    assert_eq!(
        completed["task"]["completion_fields"]["provider"],
        json!("Entra ID")
    );

    // A second completion is a typed conflict.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{idp_task}/complete"),
        Some(&owner),
        Some(json!({ "note": "Again", "fields": {} })),
    )
    .await;
    assert_eq!(response.status(), 409);

    // Waiver needs a reason and records the actor.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{training_task}/waive"),
        Some(&owner),
        Some(json!({ "reason": "   " })),
    )
    .await;
    assert_eq!(response.status(), 422);
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{training_task}/waive"),
        Some(&owner),
        Some(json!({ "reason": "Completed in the previous quarter" })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let waived = body_json(response).await;
    assert_eq!(waived["task"]["status"], json!("waived"));
    assert_eq!(
        waived["task"]["waiver_reason"],
        json!("Completed in the previous quarter")
    );
    assert_eq!(waived["task"]["completed_by"], json!(owner_id.to_string()));

    // A technician is not entitled to see or complete the task, and cannot
    // start the new-hire workflow.
    let (tech_id, tech_token) = invite_and_accept_technician(&app, &owner, &slug).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{idp_task}"),
        Some(&tech_token),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "non-assignee cannot see the task");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{training_task}/complete"),
        Some(&tech_token),
        Some(json!({ "note": "Not mine" })),
    )
    .await;
    assert_eq!(response.status(), 403, "non-assignee cannot complete");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&tech_token),
        Some(start_payload(
            &format!("blocked-{}@newhire.test", Uuid::now_v7().simple()),
            Some(&Uuid::now_v7().to_string()),
            None,
        )),
    )
    .await;
    assert_eq!(response.status(), 403, "technician cannot start onboarding");

    // The internal onboarding status node refuses an actor without admin
    // edit and writes nothing.
    let response = seam_node(
        &app,
        org_id,
        tech_id,
        "user.onboardingStatus",
        json!({}),
        seam_context("user", owner_id, json!({})),
    )
    .await;
    assert_eq!(response.status(), 403, "seam permission refusal");
    assert_eq!(
        body_json(response).await["error"]["reason"],
        json!("forbidden")
    );

    // Another org cannot see or act on the task and the seam action is
    // scoped to its own org.
    let other_slug = format!("newhire-other-{}", Uuid::now_v7().simple());
    let other = register_org_token(&app, "Other Co", &other_slug).await;
    let (other_org_id, other_owner_id) = me(&app, &other).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{idp_task}"),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
    let response = seam_node(
        &app,
        other_org_id,
        other_owner_id,
        "user.onboardingStatus",
        json!({ "userId": owner_id }),
        seam_context("user", owner_id, json!({})),
    )
    .await;
    assert_eq!(
        response.status(),
        404,
        "cross-org user is invisible under RLS"
    );
}
