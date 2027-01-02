//! HTTP, seam and DB flows for the new-device onboarding default workflow
//! (#410).
//!
//! Purpose: the shipped `new-device-onboarding` template seeds paused,
//! creates a device asset through the normal asset path when started from a
//! client, links an existing asset, refuses duplicate tags and serials as a
//! typed conflict, refuses a second active run and non-admin starts, gates
//! human-task completion/waivers on typed evidence, and enforces ClientScope
//! and org isolation on tasks and starts.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use axum::Router;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use core_domain::workflow_tasks::HumanTaskSpec;
use serde_json::{json, Value};
use uuid::Uuid;

const INTERNAL_TOKEN: &str = "new-device-internal-token";
const PASSWORD: &str = "correct-horse-battery";

async fn boot() -> (AppState, Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([67; 32]);
        config.internal_token = Some(INTERNAL_TOKEN.to_string());
    })
    .await;
    let app = core_api::routes::build_router(state.clone());
    (state, app)
}

async fn me(app: &Router, token: &str) -> (Uuid, Uuid) {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    (
        body["org_id"].as_str().unwrap().parse().unwrap(),
        body["user_id"].as_str().unwrap().parse().unwrap(),
    )
}

async fn fresh_org(app: &Router, prefix: &str) -> (String, Uuid, Uuid) {
    let slug = format!("{prefix}-{}", Uuid::now_v7().simple());
    let token = register_org_token(app, "Device Co", &slug).await;
    let (org_id, user_id) = me(app, &token).await;
    (token, org_id, user_id)
}

fn template() -> core_domain::workflow_templates::WorkflowTemplate {
    core_domain::workflow_templates::get("new-device-onboarding")
        .expect("new-device-onboarding template ships")
}

fn template_node_params(node_id: &str) -> Value {
    template().document["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|node| node["id"] == json!(node_id))
        .unwrap_or_else(|| panic!("template node {node_id} exists"))["params"]
        .clone()
}

async fn create_client(app: &Router, token: &str, name: &str) -> Uuid {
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
    assert_eq!(response.status(), 200, "client create");
    body_json(response).await["id"]
        .as_str()
        .expect("client id")
        .parse()
        .expect("client uuid")
}

async fn create_site(app: &Router, token: &str, client_id: Uuid, name: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/sites"),
        Some(token),
        Some(json!({ "name": name })),
    )
    .await;
    assert_eq!(response.status(), 200, "site create");
    body_json(response).await["id"]
        .as_str()
        .expect("site id")
        .parse()
        .expect("site uuid")
}

async fn enabled_workflow(app: &Router, token: &str) -> Uuid {
    let response = send(
        app,
        Method::GET,
        "/api/v1/workflows/documents",
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let documents = body_json(response).await;
    let installed = documents["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|doc| doc["template_key"] == json!("new-device-onboarding"))
        .expect("new-device-onboarding is seeded by default");
    assert_eq!(installed["lifecycle_state"], json!("paused"));
    assert_eq!(installed["enabled"], json!(false));
    let workflow_id: Uuid = installed["id"].as_str().unwrap().parse().unwrap();
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/setup/confirm"),
        Some(token),
        Some(json!({ "enable": true })),
    )
    .await;
    assert_eq!(response.status(), 200, "confirm setup enables the workflow");
    assert_eq!(body_json(response).await["enabled"], json!(true));
    workflow_id
}

async fn count_assets(state: &AppState, org_id: Uuid) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 =
        sqlx::query_scalar("SELECT count(*)::bigint FROM device_assets WHERE org_id = $1")
            .bind(org_id)
            .fetch_one(&mut *tx)
            .await
            .expect("asset count");
    tx.commit().await.expect("commit");
    count
}

async fn add_user_with_role(
    state: &AppState,
    org_id: Uuid,
    builtin: Option<&str>,
    custom_role_id: Option<Uuid>,
    label: &str,
) -> (Uuid, String) {
    let email = format!("{label}-{}@device.test", Uuid::now_v7().simple());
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
        None => sqlx::query_scalar("SELECT id FROM roles WHERE org_id = $1 AND builtin = $2")
            .bind(org_id)
            .bind(builtin.expect("builtin role"))
            .fetch_one(&mut *tx)
            .await
            .expect("builtin role exists"),
    };
    core_db::users::assign_role(&mut *tx, user_id, role_id)
        .await
        .expect("role assign");
    tx.commit().await.expect("commit user");
    (user_id, email)
}

async fn login(app: &Router, email: &str, password: &str) -> String {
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

async fn seam_node(
    app: &Router,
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

async fn seed_run(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    workflow_id: Uuid,
    asset_id: Uuid,
    client_id: Uuid,
) -> Uuid {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let run = core_db::workflow_runs::insert_run(
        &mut tx,
        org_id,
        &core_db::workflow_runs::NewRun {
            rule_id: Some(workflow_id),
            rule_name: "New-device onboarding".into(),
            rule_version: 1,
            rule_definition: template().document,
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: core_domain::workflow_runs::RunTrigger::Manual,
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(user_id),
            owner_user_id: Some(user_id),
            subject_kind: Some("asset".into()),
            subject_id: Some(asset_id),
            inputs: json!({ "client_id": client_id }),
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
    run.id
}

#[tokio::test]
async fn template_seeds_and_start_from_client_creates_asset_with_duplicate_refusal() {
    let (state, app) = boot().await;
    let slug = format!("device-start-{}", Uuid::now_v7().simple());
    let (owner, org_id, user_id) = fresh_org(&app, &slug).await;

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
    let template_view = catalogue["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["key"] == json!("new-device-onboarding"))
        .expect("new-device-onboarding template is shipped");
    assert_eq!(template_view["version"], json!(1));
    assert_eq!(template_view["subject_kind"], json!("asset"));
    assert_eq!(template_view["trigger_kind"], json!("manual"));
    assert_eq!(template_view["execution_mode"], json!("deterministic"));
    assert_eq!(template_view["install_by_default"], json!(true));
    assert_eq!(
        template_view["document"]["duplicate_policy"],
        json!("refuse_active")
    );
    assert_eq!(template_view["document"]["subject_kinds"], json!(["asset"]));
    assert_eq!(template_view["document"]["allow_new_subject"], json!(true));
    let installed = template_view["installed"].as_array().expect("installed");
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0]["lifecycle_state"], json!("paused"));

    let workflow_id = enabled_workflow(&app, &owner).await;
    let client_id = create_client(&app, &owner, "Device Onboarding Client").await;
    let site_id = create_site(&app, &owner, client_id, "HQ").await;
    let key = Uuid::now_v7().to_string();
    let payload = json!({
        "subject_kind": "asset",
        "idempotency_key": key,
        "inputs": {
            "client_id": client_id.to_string(),
            "site_id": site_id.to_string(),
            "device_name": "Reception laptop",
            "device_type": "laptop",
            "device_tag": "NB-0142",
            "device_serial": "SN-0142",
        },
    });
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(payload.clone()),
    )
    .await;
    assert_eq!(response.status(), 200, "start creates the asset and run");
    let started = body_json(response).await;
    assert_eq!(started["subject_kind"], json!("asset"));
    let asset_id: Uuid = started["subject_id"]
        .as_str()
        .expect("created asset subject id")
        .parse()
        .unwrap();
    let job_id: Uuid = started["job_id"].as_str().expect("job id").parse().unwrap();

    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let asset = sqlx::query(
        "SELECT client_id, site_id, tag, name, kind, scope, fields->>'serial' AS serial
           FROM device_assets WHERE org_id = $1 AND id = $2",
    )
    .bind(org_id)
    .bind(asset_id)
    .fetch_one(&mut *tx)
    .await
    .expect("created asset row");
    use sqlx::Row;
    assert_eq!(asset.get::<Option<Uuid>, _>("client_id"), Some(client_id));
    assert_eq!(asset.get::<Option<Uuid>, _>("site_id"), Some(site_id));
    assert_eq!(asset.get::<String, _>("tag"), "NB-0142");
    assert_eq!(asset.get::<String, _>("name"), "Reception laptop");
    assert_eq!(asset.get::<String, _>("kind"), "laptop");
    assert_eq!(asset.get::<String, _>("scope"), "client");
    assert_eq!(
        asset.get::<Option<String>, _>("serial").as_deref(),
        Some("SN-0142")
    );
    let audit_count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM audit_events
          WHERE org_id = $1 AND action = 'asset.created' AND entity_id = $2
            AND detail->>'via_workflow_start' = 'true'",
    )
    .bind(org_id)
    .bind(asset_id.to_string())
    .fetch_one(&mut *tx)
    .await
    .expect("audit count");
    assert_eq!(audit_count, 1);
    let outbox_count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM outbox_events
          WHERE org_id = $1 AND event_type = 'asset.created' AND entity_id = $2",
    )
    .bind(org_id)
    .bind(asset_id.to_string())
    .fetch_one(&mut *tx)
    .await
    .expect("outbox count");
    assert_eq!(outbox_count, 1);
    let job = sqlx::query("SELECT kind, payload FROM jobs WHERE id = $1")
        .bind(job_id)
        .fetch_one(&mut *tx)
        .await
        .expect("job");
    let job_payload: Value = job.get("payload");
    assert_eq!(
        job.get::<String, _>("kind"),
        core_domain::workflow_runs::WORKFLOW_RESUME_JOB
    );
    assert_eq!(job_payload["subject_kind"], json!("asset"));
    assert_eq!(job_payload["subject_id"], json!(asset_id.to_string()));
    assert_eq!(job_payload["starter_user_id"], json!(user_id.to_string()));
    tx.commit().await.expect("commit");

    // Idempotent replay returns the same asset and job, creating no second row.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(payload),
    )
    .await;
    assert_eq!(response.status(), 200, "idempotent replay");
    let replay = body_json(response).await;
    assert_eq!(replay["subject_id"], started["subject_id"]);
    assert_eq!(replay["job_id"], started["job_id"]);
    assert_eq!(count_assets(&state, org_id).await, 1);

    // Duplicate tag is a typed conflict and creates no second row.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "asset",
            "idempotency_key": Uuid::now_v7().to_string(),
            "inputs": {
                "client_id": client_id.to_string(),
                "device_name": "Another laptop",
                "device_type": "laptop",
                "device_tag": "NB-0142",
                "device_serial": "SN-9999",
            },
        })),
    )
    .await;
    assert_eq!(response.status(), 409, "duplicate tag refused");
    let duplicate_body = body_json(response).await;
    assert!(
        duplicate_body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("already exists"),
        "duplicate refusal names the conflict: {duplicate_body}"
    );
    assert_eq!(count_assets(&state, org_id).await, 1);

    // Duplicate serial (normalized) is also refused.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "asset",
            "idempotency_key": Uuid::now_v7().to_string(),
            "inputs": {
                "client_id": client_id.to_string(),
                "device_name": "Another laptop",
                "device_tag": "NB-0143",
                "device_serial": "sn 0142",
            },
        })),
    )
    .await;
    assert_eq!(response.status(), 409, "duplicate serial refused");
    assert_eq!(count_assets(&state, org_id).await, 1);

    // Linking an existing asset creates nothing.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "asset",
            "subject_id": asset_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "link existing asset");
    assert_eq!(
        body_json(response).await["subject_id"],
        json!(asset_id.to_string())
    );
    assert_eq!(count_assets(&state, org_id).await, 1);

    // A second active run on the same asset is refused.
    let active_run_id = seed_run(&state, org_id, user_id, workflow_id, asset_id, client_id).await;
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "asset",
            "subject_id": asset_id,
        })),
    )
    .await;
    assert_eq!(response.status(), 409, "second active run refused");
    assert!(!active_run_id.is_nil());

    // A technician lacks admin:edit and cannot start the workflow.
    let (_tech_id, tech_email) =
        add_user_with_role(&state, org_id, Some("technician"), None, "tech").await;
    let tech = login(&app, &tech_email, PASSWORD).await;
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&tech),
        Some(json!({
            "subject_kind": "asset",
            "subject_id": asset_id,
        })),
    )
    .await;
    assert_eq!(response.status(), 403, "technician cannot start");
}

#[tokio::test]
async fn asset_create_seam_refuses_duplicates_and_respects_client_scope() {
    let (state, app) = boot().await;
    let slug = format!("device-seam-{}", Uuid::now_v7().simple());
    let (owner, org_id, owner_id) = fresh_org(&app, &slug).await;
    let client_id = create_client(&app, &owner, "Seam Client").await;
    let context = |client: Uuid| {
        json!({
            "event": { "client_id": client },
            "event_type": "workflow.manual",
            "run_id": Uuid::now_v7(),
            "subject_kind": "client",
            "subject_id": client,
            "subject": { "id": client, "client_id": client },
            "inputs": {},
        })
    };
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "asset.create",
        json!({
            "clientId": client_id,
            "name": "Warehouse scanner",
            "tag": "SCAN-01",
            "kind": "scanner",
            "serial": "SC-100",
        }),
        context(client_id),
    )
    .await;
    assert_eq!(response.status(), 200, "asset.create creates the row");
    let created = body_json(response).await;
    let asset_id: Uuid = created["output"]["assetId"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(created["output"]["created"], json!(true));
    assert_eq!(created["output"]["clientId"], json!(client_id.to_string()));

    // Duplicate tag and serial are typed 409 conflicts, not second rows.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "asset.create",
        json!({
            "clientId": client_id,
            "name": "Duplicate scanner",
            "tag": "SCAN-01",
            "serial": "SC-200",
        }),
        context(client_id),
    )
    .await;
    assert_eq!(response.status(), 409, "duplicate tag at seam");
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "asset.create",
        json!({
            "clientId": client_id,
            "name": "Duplicate serial",
            "tag": "SCAN-02",
            "serial": "sc-100",
        }),
        context(client_id),
    )
    .await;
    assert_eq!(response.status(), 409, "duplicate serial at seam");
    assert_eq!(count_assets(&state, org_id).await, 1);

    // Linking the same existing asset succeeds and reports created=false.
    let response = seam_node(
        &app,
        org_id,
        owner_id,
        "asset.create",
        json!({ "assetId": asset_id, "clientId": client_id }),
        context(client_id),
    )
    .await;
    assert_eq!(response.status(), 200, "link existing asset");
    let linked = body_json(response).await;
    assert_eq!(linked["output"]["assetId"], json!(asset_id.to_string()));
    assert_eq!(linked["output"]["created"], json!(false));

    // Restricting the client hides it from a custom role that has the asset
    // create grant but is outside the restricted list.
    let restricted_client = create_client(&app, &owner, "Restricted Device Client").await;
    let other_user = Uuid::now_v7();
    let role_id = Uuid::now_v7();
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        sqlx::query("UPDATE clients SET restricted_to = $1::jsonb WHERE org_id = $2 AND id = $3")
            .bind(json!([other_user]))
            .bind(org_id)
            .bind(restricted_client)
            .execute(&mut *tx)
            .await
            .expect("restrict client");
        sqlx::query(
            "INSERT INTO roles (id, org_id, name, builtin, permissions, is_system)
             VALUES ($1, $2, 'Device Creator', NULL, $3, false)",
        )
        .bind(role_id)
        .bind(org_id)
        .bind(json!([
            {"matrix": {"module": "clients", "action": "create"}},
            {"matrix": {"module": "clients", "action": "edit"}},
            {"matrix": {"module": "admin", "action": "view"}},
        ]))
        .execute(&mut *tx)
        .await
        .expect("custom role");
        tx.commit().await.expect("commit role");
    }
    let (creator_id, creator_email) =
        add_user_with_role(&state, org_id, None, Some(role_id), "creator").await;
    let response = seam_node(
        &app,
        org_id,
        creator_id,
        "asset.create",
        json!({
            "clientId": restricted_client,
            "name": "Blocked device",
            "tag": "BLOCK-01",
        }),
        context(restricted_client),
    )
    .await;
    assert!(
        response.status() == 404 || response.status() == 403,
        "restricted client refused at seam: {}",
        response.status()
    );
    assert_eq!(count_assets(&state, org_id).await, 1);
    assert!(!creator_email.is_empty());
}

#[tokio::test]
async fn task_evidence_waiver_completion_and_rls_refusals() {
    let (state, app) = boot().await;
    let slug = format!("device-tasks-{}", Uuid::now_v7().simple());
    let (owner, org_id, user_id) = fresh_org(&app, &slug).await;
    let workflow_id = enabled_workflow(&app, &owner).await;
    let client_id = create_client(&app, &owner, "Task Client").await;
    let key = Uuid::now_v7().to_string();
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "asset",
            "idempotency_key": key,
            "inputs": {
                "client_id": client_id.to_string(),
                "device_name": "Front desk PC",
                "device_tag": "PC-020",
                "device_serial": "PC-SN-020",
            },
        })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let asset_id: Uuid = body_json(response).await["subject_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let run_id = seed_run(&state, org_id, user_id, workflow_id, asset_id, client_id).await;
    let now = Utc::now();
    let task_ids = [Uuid::now_v7(), Uuid::now_v7()];
    for (index, task_id) in task_ids.iter().enumerate() {
        let node_id = if index == 0 {
            "confirm_asset_task"
        } else {
            "label_task"
        };
        let params = template_node_params(node_id);
        let spec = HumanTaskSpec::from_params(&params).expect("template task spec valid");
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        core_db::workflow_tasks::insert_task(
            &mut tx,
            *task_id,
            &core_db::workflow_tasks::NewTask {
                org_id,
                run_id,
                rule_id: Some(workflow_id),
                node_id: node_id.into(),
                iteration: 0,
                title: spec.title,
                instructions: spec.instructions,
                assignee_kind: "starter".into(),
                assignee_user_id: Some(user_id),
                assignee_role: None,
                subject_kind: Some("asset".into()),
                subject_id: Some(asset_id),
                client_id: Some(client_id),
                due_at: Some(now + Duration::days(1)),
                expires_at: now + Duration::days(7),
                form: params["fields"].clone(),
                checklist: params["checklist"].clone(),
                evidence: params["evidence"].clone(),
            },
        )
        .await
        .expect("task");
        tx.commit().await.expect("commit task");
    }

    // Inbox shows both asset tasks.
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks?status=open&subject_kind=asset&subject_id={asset_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await["tasks"].as_array().map(Vec::len),
        Some(2)
    );

    // Completion without evidence fields or note is refused.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&owner),
        Some(json!({ "note": "" })),
    )
    .await;
    assert_eq!(response.status(), 422, "evidence note and fields required");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[0]),
        Some(&owner),
        Some(json!({
            "note": "Asset record checked against the client.",
            "fields": {
                "asset_verified": "confirmed",
                "asset_evidence": "PC-020 on Task Client",
            },
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "complete with typed evidence");
    let completed = body_json(response).await;
    assert_eq!(completed["task"]["status"], json!("completed"));
    assert_eq!(
        completed["task"]["completed_by"],
        json!(user_id.to_string())
    );

    // Waiver needs a non-blank reason and records the actor.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/waive", task_ids[1]),
        Some(&owner),
        Some(json!({ "reason": "   " })),
    )
    .await;
    assert_eq!(response.status(), 422, "waiver needs a reason");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/waive", task_ids[1]),
        Some(&owner),
        Some(json!({ "reason": "Client prints labels in their own building" })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let waived = body_json(response).await;
    assert_eq!(waived["task"]["status"], json!("waived"));
    assert_eq!(
        waived["task"]["waiver_reason"],
        json!("Client prints labels in their own building")
    );

    // A technician is not entitled to the starter's task; another org cannot
    // see it under RLS.
    let (_tech_id, tech_email) =
        add_user_with_role(&state, org_id, Some("technician"), None, "tech").await;
    let tech = login(&app, &tech_email, PASSWORD).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{}", task_ids[0]),
        Some(&tech),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "non-assignee cannot see the task");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{}/complete", task_ids[1]),
        Some(&tech),
        Some(json!({ "note": "Not mine" })),
    )
    .await;
    assert_eq!(response.status(), 403, "non-assignee cannot complete");

    let other_slug = format!("device-other-{}", Uuid::now_v7().simple());
    let other = register_org_token(&app, "Other Device Co", &other_slug).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{}", task_ids[0]),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "another org cannot see the task");

    // A restricted client's task is hidden from a staff user outside its list.
    let restricted_client = create_client(&app, &owner, "Restricted Task Client").await;
    let restricted_asset = {
        let response = send(
            &app,
            Method::POST,
            "/api/v1/assets",
            Some(&owner),
            Some(json!({
                "client_id": restricted_client,
                "tag": "RESTR-01",
                "name": "Restricted device",
            })),
        )
        .await;
        assert_eq!(response.status(), 200);
        body_json(response).await["id"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .unwrap()
    };
    let other_user = Uuid::now_v7();
    let task_id = Uuid::now_v7();
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        sqlx::query("UPDATE clients SET restricted_to = $1::jsonb WHERE org_id = $2 AND id = $3")
            .bind(json!([other_user]))
            .bind(org_id)
            .bind(restricted_client)
            .execute(&mut *tx)
            .await
            .expect("restrict client");
        core_db::workflow_tasks::insert_task(
            &mut tx,
            task_id,
            &core_db::workflow_tasks::NewTask {
                org_id,
                run_id,
                rule_id: Some(workflow_id),
                node_id: "monitoring_task".into(),
                iteration: 1,
                title: "Restricted task".into(),
                instructions: None,
                assignee_kind: "any".into(),
                assignee_user_id: None,
                assignee_role: None,
                subject_kind: Some("asset".into()),
                subject_id: Some(restricted_asset),
                client_id: Some(restricted_client),
                due_at: None,
                expires_at: Utc::now() + Duration::days(7),
                form: json!([]),
                checklist: json!([]),
                evidence: json!({}),
            },
        )
        .await
        .expect("restricted task");
        tx.commit().await.expect("commit restricted task");
    }
    let role_id = Uuid::now_v7();
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        sqlx::query(
            "INSERT INTO roles (id, org_id, name, builtin, permissions, is_system)
             VALUES ($1, $2, 'Device Viewer', NULL, $3, false)",
        )
        .bind(role_id)
        .bind(org_id)
        .bind(json!([
            {"matrix": {"module": "clients", "action": "view"}},
            {"matrix": {"module": "admin", "action": "view"}},
        ]))
        .execute(&mut *tx)
        .await
        .expect("custom role");
        tx.commit().await.expect("commit role");
    }
    let (_viewer_id, viewer_email) =
        add_user_with_role(&state, org_id, None, Some(role_id), "viewer").await;
    let viewer = login(&app, &viewer_email, PASSWORD).await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{task_id}"),
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "restricted client task is hidden");
}
