//! HTTP and seam flows for the built-in Ticket triage & routing template
//! (`ticket-triage`): default seeding and trigger metadata, start dedupe and
//! active-run refusal, validated field/SLA/routing writes and typed refusals,
//! first-response verification (with no fabricated response), human-task
//! completion and waiver, and permission/RLS boundaries.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use axum::Router;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use core_domain::workflow_tasks::HumanTaskSpec;
use serde_json::{json, Value};
use uuid::Uuid;

const INTERNAL_TOKEN: &str = "ticket-triage-internal-token";
const PASSWORD: &str = "correct-horse-battery";

async fn boot() -> (AppState, Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([61; 32]);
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
    let token = register_org_token(app, "Triage Co", &slug).await;
    let (org_id, user_id) = me(app, &token).await;
    (token, org_id, user_id)
}

fn template() -> core_domain::workflow_templates::WorkflowTemplate {
    core_domain::workflow_templates::get("ticket-triage").expect("ticket-triage template ships")
}

fn template_document() -> Value {
    template().document
}

fn template_node_params(node_id: &str) -> Value {
    template_document()["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|node| node["id"] == json!(node_id))
        .unwrap_or_else(|| panic!("template node {node_id} exists"))["params"]
        .clone()
}

fn lookup_path(value: &Value, path: &str) -> Value {
    path.split('.')
        .filter(|segment| !segment.is_empty())
        .fold(value.clone(), |current, segment| {
            current.get(segment).cloned().unwrap_or(Value::Null)
        })
}

/// Resolves the template's `$ref` params the same way the executor does, so
/// the tests drive the shipped nodes rather than hand-written copies.
fn resolve_params(value: &Value, inputs: &Value, node_outputs: &Value) -> Value {
    if let Some(object) = value.as_object() {
        if object.len() == 1 {
            if let Some(body) = object.get("$ref").and_then(Value::as_object) {
                let path = body.get("path").and_then(Value::as_str).unwrap_or("");
                let from = body.get("from").and_then(Value::as_str);
                return match from {
                    Some("inputs") => lookup_path(inputs, path),
                    Some("nodes") | None => {
                        let node = body.get("node").and_then(Value::as_str).unwrap_or("");
                        lookup_path(node_outputs.get(node).unwrap_or(&Value::Null), path)
                    }
                    other => panic!("unexpected ref namespace {other:?}"),
                };
            }
        }
        return Value::Object(
            object
                .iter()
                .map(|(key, child)| (key.clone(), resolve_params(child, inputs, node_outputs)))
                .collect(),
        );
    }
    if let Some(items) = value.as_array() {
        return Value::Array(
            items
                .iter()
                .map(|item| resolve_params(item, inputs, node_outputs))
                .collect(),
        );
    }
    value.clone()
}

async fn default_board(app: &Router, token: &str) -> Uuid {
    let nav = body_json(send(app, Method::GET, "/api/boards/nav", Some(token), None).await).await;
    nav[0]["id"].as_str().unwrap().parse().expect("board id")
}

async fn create_ticket(app: &Router, token: &str, board: Uuid, title: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/tickets",
        Some(token),
        Some(json!({ "board_id": board, "title": title, "priority": "p3" })),
    )
    .await;
    assert_eq!(response.status(), 200, "create ticket");
    body_json(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .expect("ticket id")
}

async fn ticket_json(app: &Router, token: &str, ticket_id: Uuid) -> Value {
    let response = send(
        app,
        Method::GET,
        &format!("/api/tickets/{ticket_id}"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "get ticket");
    body_json(response).await
}

async fn ticket_sla(app: &Router, token: &str, ticket_id: Uuid) -> Value {
    let response = send(
        app,
        Method::GET,
        &format!("/api/tickets/{ticket_id}/sla"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "get ticket sla");
    body_json(response).await
}

async fn seam_node(
    app: &Router,
    org_id: Uuid,
    actor: Uuid,
    node_id: &str,
    params: Value,
    ticket_id: Uuid,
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
            "context": {
                "event": { "ticket_id": ticket_id },
                "event_type": "ticket.created",
                "run_id": Uuid::now_v7(),
                "subject_kind": "ticket",
                "subject_id": ticket_id,
            },
        })),
    )
    .await
}

async fn triage_workflow_id(app: &Router, token: &str) -> Uuid {
    let response = send(
        app,
        Method::GET,
        "/api/v1/workflows/documents",
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "list workflow documents");
    let body = body_json(response).await;
    body["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|doc| doc["template_key"] == json!("ticket-triage"))
        .expect("ticket-triage installs by default")["id"]
        .as_str()
        .expect("workflow id")
        .parse()
        .expect("workflow uuid")
}

async fn insert_active_run(
    state: &AppState,
    org_id: Uuid,
    user_id: Uuid,
    workflow_id: Uuid,
    ticket_id: Uuid,
) -> Uuid {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let run = core_db::workflow_runs::insert_run(
        &mut tx,
        org_id,
        &core_db::workflow_runs::NewRun {
            rule_id: Some(workflow_id),
            rule_name: "Ticket triage & routing".into(),
            rule_version: 1,
            rule_definition: template_document(),
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: core_domain::workflow_runs::RunTrigger::Manual,
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(user_id),
            owner_user_id: Some(user_id),
            subject_kind: Some("ticket".into()),
            subject_id: Some(ticket_id),
            inputs: json!({}),
            schedule_id: None,
            schedule_slot: None,
            resumed_from: None,
            resume_cursor: None,
        },
        core_domain::workflow_runs::RunStatus::Running,
    )
    .await
    .expect("insert active run");
    tx.commit().await.expect("commit run");
    run.id
}

async fn insert_template_task(
    state: &AppState,
    org_id: Uuid,
    workflow_id: Uuid,
    run_id: Uuid,
    ticket_id: Uuid,
    node_id: &str,
) -> Uuid {
    let params = template_node_params(node_id);
    let spec = HumanTaskSpec::from_params(&params).expect("template human task spec validates");
    let task_id = Uuid::now_v7();
    let now = Utc::now();
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    core_db::workflow_tasks::insert_task(
        &mut tx,
        task_id,
        &core_db::workflow_tasks::NewTask {
            org_id,
            run_id,
            rule_id: Some(workflow_id),
            node_id: node_id.to_string(),
            iteration: 0,
            title: spec.title.clone(),
            instructions: spec.instructions.clone(),
            assignee_kind: "any".into(),
            assignee_user_id: None,
            assignee_role: Some("*".into()),
            subject_kind: Some("ticket".into()),
            subject_id: Some(ticket_id),
            client_id: None,
            due_at: Some(now + Duration::hours(8)),
            expires_at: now + Duration::hours(72),
            form: serde_json::to_value(&spec.fields).expect("form"),
            checklist: serde_json::to_value(&spec.checklist).expect("checklist"),
            evidence: serde_json::to_value(&spec.evidence).expect("evidence"),
        },
    )
    .await
    .expect("insert task");
    tx.commit().await.expect("commit task");
    task_id
}

// ===========================================================================
// 1. Template seed, trigger metadata, manual start dedupe and active refusal
// ===========================================================================

#[tokio::test]
async fn triage_template_seeds_paused_and_manual_start_dedupes_and_refuses_active() {
    let (state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "triage-seed").await;

    let catalogue = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/workflows/templates",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let listed = catalogue["templates"]
        .as_array()
        .expect("templates")
        .iter()
        .find(|t| t["key"] == json!("ticket-triage"))
        .expect("ticket-triage is in the shipped catalogue");
    assert_eq!(listed["version"], json!(1));
    assert_eq!(listed["subject_kind"], json!("ticket"));
    assert_eq!(listed["trigger_kind"], json!("event"));
    assert_eq!(listed["trigger_event"], json!("ticket.created"));
    assert_eq!(listed["execution_mode"], json!("deterministic"));
    assert_eq!(listed["install_by_default"], json!(true));
    assert_eq!(listed["external_side_effects"], json!(true));
    assert!(listed["steps"].as_array().is_some_and(|s| !s.is_empty()));
    assert!(listed["inputs"].as_array().is_some_and(|i| !i.is_empty()));
    assert_eq!(
        listed["installed"].as_array().map(Vec::len),
        Some(1),
        "default install exists for the registering org"
    );

    let docs = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/workflows/documents",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let installed = docs["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|d| d["template_key"] == json!("ticket-triage"))
        .expect("installed triage workflow");
    let workflow_id: Uuid = installed["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(installed["enabled"], json!(false));
    assert_eq!(installed["lifecycle_state"], json!("paused"));
    assert_eq!(installed["trigger_event"], json!("ticket.created"));
    assert_eq!(
        installed["definition"]["duplicate_policy"],
        json!("refuse_active")
    );
    assert_eq!(
        installed["definition"]["execution_mode"],
        json!("deterministic")
    );

    let board = default_board(&app, &owner).await;
    let ticket_a = create_ticket(&app, &owner, board, "Triage manual start").await;
    let ticket_b = create_ticket(&app, &owner, board, "Triage dedupe and active").await;

    // Manual start accepts the ticket subject and optional inputs, and queues
    // exactly one start job carrying those inputs.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "ticket",
            "subject_id": ticket_a,
            "inputs": { "priority": "p2", "tag": "network", "needs_follow_up": true }
        })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let started = body_json(response).await;
    let job_id: Uuid = started["job_id"].as_str().expect("job id").parse().unwrap();
    assert_eq!(started["status"], json!("queued"));
    assert_eq!(started["subject_id"], json!(ticket_a.to_string()));
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let payload: Value = sqlx::query_scalar("SELECT payload FROM jobs WHERE id = $1")
        .bind(job_id)
        .fetch_one(&mut *tx)
        .await
        .expect("job payload");
    tx.commit().await.expect("commit");
    assert_eq!(payload["op"], json!("start"));
    assert_eq!(payload["trigger_kind"], json!("manual"));
    assert_eq!(payload["subject_id"], json!(ticket_a.to_string()));
    assert_eq!(payload["inputs"]["priority"], json!("p2"));
    assert_eq!(payload["inputs"]["tag"], json!("network"));
    assert_eq!(payload["inputs"]["needs_follow_up"], json!(true));

    // Invalid input values are refused before queueing.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({
            "subject_kind": "ticket",
            "subject_id": ticket_a,
            "inputs": { "priority": "p9" }
        })),
    )
    .await;
    assert_eq!(response.status(), 422, "unknown priority input is refused");

    // A repeated start with the same idempotency key replays the first job and
    // queues nothing new for that ticket.
    let key = format!("triage-{}", Uuid::now_v7());
    let request = json!({
        "subject_kind": "ticket",
        "subject_id": ticket_b,
        "inputs": {},
        "idempotency_key": key,
    });
    let first = body_json(
        send(
            &app,
            Method::POST,
            &format!("/api/v1/workflows/documents/{workflow_id}/run"),
            Some(&owner),
            Some(request.clone()),
        )
        .await,
    )
    .await;
    let replay = body_json(
        send(
            &app,
            Method::POST,
            &format!("/api/v1/workflows/documents/{workflow_id}/run"),
            Some(&owner),
            Some(request),
        )
        .await,
    )
    .await;
    assert_eq!(
        first["job_id"], replay["job_id"],
        "replay returns the same job"
    );
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let jobs_for_ticket: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND kind = $2 \
         AND payload->>'subject_id' = $3",
    )
    .bind(org_id)
    .bind(core_domain::workflow_runs::WORKFLOW_RESUME_JOB)
    .bind(ticket_b.to_string())
    .fetch_one(&mut *tx)
    .await
    .expect("count jobs");
    tx.commit().await.expect("commit");
    assert_eq!(jobs_for_ticket, 1, "the deduped retry adds no second job");

    // An active run for the ticket refuses a second start with a typed 409.
    let _run_id = insert_active_run(&state, org_id, user_id, workflow_id, ticket_b).await;
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({ "subject_kind": "ticket", "subject_id": ticket_b })),
    )
    .await;
    assert_eq!(
        response.status(),
        409,
        "active triage run refuses another start"
    );
    let body = body_json(response).await;
    assert!(body.to_string().contains("already has an active run"));
}

// ===========================================================================
// 2. Validated field, SLA, routing and assignment writes with typed refusals
// ===========================================================================

#[tokio::test]
async fn triage_actions_write_validated_fields_and_refuse_invalid_choices() {
    let (state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "triage-actions").await;
    let board = default_board(&app, &owner).await;
    let ticket = create_ticket(&app, &owner, board, "Triage actions ticket").await;
    let short = Uuid::now_v7().simple().to_string();
    let short = &short[..8];

    let type_id: Uuid = {
        let response = send(
            &app,
            Method::POST,
            "/api/taxonomy/types",
            Some(&owner),
            Some(json!({ "name": format!("Incident {short}") })),
        )
        .await;
        assert_eq!(response.status(), 200, "create type");
        body_json(response).await["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    };
    let category_id: Uuid = {
        let response = send(
            &app,
            Method::POST,
            "/api/taxonomy/categories",
            Some(&owner),
            Some(json!({ "name": format!("Hardware {short}") })),
        )
        .await;
        assert_eq!(response.status(), 200, "create category");
        body_json(response).await["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    };
    let retired_type: Uuid = {
        let response = send(
            &app,
            Method::POST,
            "/api/taxonomy/types",
            Some(&owner),
            Some(json!({ "name": format!("Retired {short}") })),
        )
        .await;
        assert_eq!(response.status(), 200);
        let id: Uuid = body_json(response).await["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let response = send(
            &app,
            Method::POST,
            &format!("/api/taxonomy/types/{id}/retire"),
            Some(&owner),
            Some(json!({})),
        )
        .await;
        assert_eq!(response.status(), 200, "retire type");
        id
    };
    let tag_name = format!("net-{short}");
    let response = send(
        &app,
        Method::POST,
        "/api/tags",
        Some(&owner),
        Some(json!({ "name": tag_name })),
    )
    .await;
    assert_eq!(response.status(), 200, "create tag");
    let target_board: Uuid = {
        let response = send(
            &app,
            Method::POST,
            "/api/boards",
            Some(&owner),
            Some(json!({ "name": format!("Routing {short}"), "is_default": false })),
        )
        .await;
        assert_eq!(response.status(), 200, "create target board");
        body_json(response).await["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    };

    // Type and category update through ticket.update, validated and active.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.update",
        resolve_params(
            &template_node_params("set_type"),
            &json!({ "type_id": type_id.to_string() }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "set type");
    let out = body_json(response).await;
    assert_eq!(out["output"]["changed"], json!(["type_id"]));
    assert_eq!(
        ticket_json(&app, &owner, ticket).await["type_id"],
        json!(type_id.to_string())
    );

    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.update",
        resolve_params(
            &template_node_params("set_category"),
            &json!({ "category_id": category_id.to_string() }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "set category");
    assert_eq!(
        ticket_json(&app, &owner, ticket).await["category_id"],
        json!(category_id.to_string())
    );

    // Unknown and retired taxonomy ids are typed refusals, leaving the ticket alone.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.update",
        resolve_params(
            &template_node_params("set_type"),
            &json!({ "type_id": Uuid::now_v7().to_string() }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 422, "unknown type id refuses");
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.update",
        resolve_params(
            &template_node_params("set_type"),
            &json!({ "type_id": retired_type.to_string() }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 422, "retired type id refuses");
    assert!(
        body_json(response).await.to_string().contains("retired"),
        "refusal names the retired taxonomy node"
    );
    assert_eq!(
        ticket_json(&app, &owner, ticket).await["type_id"],
        json!(type_id.to_string())
    );

    // Tag set resolves org tags by name; an unknown tag refuses.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.setTags",
        resolve_params(
            &template_node_params("set_tag"),
            &json!({ "tag": tag_name }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "set tag");
    assert_eq!(
        body_json(response).await["output"]["tags"],
        json!([tag_name])
    );
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.setTags",
        resolve_params(
            &template_node_params("set_tag"),
            &json!({ "tag": "missing-tag" }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 422, "unknown tag refuses");

    // Priority setter accepts the four tiers and refuses anything else.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.setPriority",
        resolve_params(
            &template_node_params("set_priority"),
            &json!({ "priority": "p2" }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "set priority");
    assert_eq!(
        ticket_json(&app, &owner, ticket).await["priority"],
        json!("p2")
    );
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.setPriority",
        resolve_params(
            &template_node_params("set_priority"),
            &json!({ "priority": "p9" }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 422, "unknown priority refuses");

    // Default SLA recalculation applies the org policy and returns due dates.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.applySla",
        resolve_params(
            &template_node_params("apply_default_sla"),
            &json!({}),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "apply default sla");
    let sla_out = body_json(response).await;
    assert_eq!(sla_out["output"]["recalculated"], json!(true));
    assert!(sla_out["output"]["firstResponseDue"].is_string());
    assert!(sla_out["output"]["resolutionDue"].is_string());
    let sla = ticket_sla(&app, &owner, ticket).await;
    assert_eq!(sla["applied"], json!(true));
    assert!(sla["state"]["first_response_due"].is_string());
    assert!(sla["state"]["first_responded_at"].is_null());

    // Invalid SLA policy id is refused.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.applySla",
        resolve_params(
            &template_node_params("apply_policy_sla"),
            &json!({ "sla_policy_id": Uuid::now_v7().to_string() }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 422, "unknown sla policy refuses");

    // Move to board with a named target status runs through the board move path.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.moveToBoard",
        resolve_params(
            &template_node_params("move_board_status"),
            &json!({ "board_id": target_board.to_string(), "status": "In Progress" }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "move board with status");
    let moved = body_json(response).await;
    assert_eq!(moved["output"]["boardId"], json!(target_board.to_string()));
    assert_eq!(moved["output"]["status"], json!("In Progress"));
    let after_move = ticket_json(&app, &owner, ticket).await;
    assert_eq!(after_move["board_id"], json!(target_board.to_string()));

    // Assignee must be an active member; a valid assignment sticks.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.assign",
        resolve_params(
            &template_node_params("assign_ticket"),
            &json!({ "assignee_id": user_id.to_string() }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "assign active user");
    assert_eq!(
        ticket_json(&app, &owner, ticket).await["assignee_id"],
        json!(user_id.to_string())
    );
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.assign",
        resolve_params(
            &template_node_params("assign_ticket"),
            &json!({ "assignee_id": Uuid::now_v7().to_string() }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 422, "unknown assignee refuses");

    // Permission boundary: a read-only member cannot run the manual start and
    // the seam refuses the same write node for that author, with an audit row.
    let email = format!("readonly-{short}@triage.test");
    let viewer = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let role: Uuid =
            sqlx::query_scalar("SELECT id FROM roles WHERE org_id = $1 AND builtin = $2")
                .bind(org_id)
                .bind("read_only")
                .fetch_one(&mut *tx)
                .await
                .expect("read_only role");
        let id = Uuid::now_v7();
        core_db::users::create_user(
            &mut *tx,
            id,
            org_id,
            &email,
            "Read Only",
            &core_api::auth::password::hash(PASSWORD).expect("hash"),
            "UTC",
        )
        .await
        .expect("create viewer");
        core_db::users::assign_role(&mut *tx, id, role)
            .await
            .expect("assign role");
        tx.commit().await.expect("commit");
        id
    };
    let login = body_json(
        send(
            &app,
            Method::POST,
            "/api/auth/login",
            None,
            Some(json!({ "email": email, "password": PASSWORD })),
        )
        .await,
    )
    .await;
    let viewer_token = login["access_token"].as_str().expect("viewer token");
    let workflow_id = triage_workflow_id(&app, &owner).await;
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(viewer_token),
        Some(json!({ "subject_kind": "ticket", "subject_id": ticket })),
    )
    .await;
    assert_eq!(response.status(), 403, "manual start requires admin edit");

    let response = seam_node(
        &app,
        org_id,
        viewer,
        "ticket.setPriority",
        resolve_params(
            &template_node_params("set_priority"),
            &json!({ "priority": "p1" }),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(
        response.status(),
        403,
        "read-only author cannot set priority"
    );
    assert_eq!(
        ticket_json(&app, &owner, ticket).await["priority"],
        json!("p2")
    );
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let denied: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM audit_events WHERE org_id = $1 AND action = 'workflow.node_denied'",
    )
    .bind(org_id)
    .fetch_one(&mut *tx)
    .await
    .expect("count denied audit");
    tx.commit().await.expect("commit");
    assert!(denied >= 1, "the permission refusal is audited");
}

// ===========================================================================
// 3. First-response linkage: a real staff comment is required, never fabricated
// ===========================================================================

#[tokio::test]
async fn first_response_verification_requires_and_links_a_real_staff_comment() {
    let (_state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "triage-response").await;
    let board = default_board(&app, &owner).await;
    let ticket = create_ticket(&app, &owner, board, "First response boundary").await;

    let before = ticket_sla(&app, &owner, ticket).await;
    assert!(before["state"]["first_responded_at"].is_null());

    // No comment yet: verification refuses with a typed validation error.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.verifyFirstResponse",
        resolve_params(
            &template_node_params("verify_response"),
            &json!({}),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 422, "no response refuses verification");
    assert!(body_json(response)
        .await
        .to_string()
        .contains("no real staff-authored response"));

    // Workflow-authored comments carry no staff author, so they never satisfy
    // the first-response check.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.internalNote",
        json!({ "body": "Workflow internal note" }),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "workflow note");
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.comment",
        json!({ "body": "Workflow client reply" }),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "workflow comment");
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.verifyFirstResponse",
        resolve_params(
            &template_node_params("verify_response"),
            &json!({}),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(
        response.status(),
        422,
        "workflow-authored comments do not count as a staff response"
    );

    // A real staff-authored comment is linked as the first response.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/tickets/{ticket}/comments"),
        Some(&owner),
        Some(json!({ "body": "We have started on your request.", "kind": "client_visible" })),
    )
    .await;
    assert_eq!(response.status(), 200, "add staff comment");
    let staff_comment = body_json(response).await;
    let staff_comment_id = staff_comment["id"]
        .as_str()
        .expect("comment id")
        .to_string();

    let response = seam_node(
        &app,
        org_id,
        user_id,
        "ticket.verifyFirstResponse",
        resolve_params(
            &template_node_params("verify_response"),
            &json!({}),
            &json!({}),
        ),
        ticket,
    )
    .await;
    assert_eq!(response.status(), 200, "verify first response");
    let verified = body_json(response).await;
    assert_eq!(verified["output"]["verified"], json!(true));
    assert_eq!(verified["output"]["commentId"], json!(staff_comment_id));
    assert!(verified["output"]["respondedAt"].is_string());

    let after = ticket_sla(&app, &owner, ticket).await;
    assert!(after["state"]["first_responded_at"].is_string());
}

// ===========================================================================
// 4. Human tasks: completion evidence, waiver reason, resume queue and scope
// ===========================================================================

#[tokio::test]
async fn triage_human_tasks_gate_completion_and_waiver_with_scope() {
    let (state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "triage-tasks").await;
    let board = default_board(&app, &owner).await;
    let ticket = create_ticket(&app, &owner, board, "Triage task ticket").await;
    let workflow_id = triage_workflow_id(&app, &owner).await;
    let run_id = insert_active_run(&state, org_id, user_id, workflow_id, ticket).await;

    let response_task = insert_template_task(
        &state,
        org_id,
        workflow_id,
        run_id,
        ticket,
        "record_response",
    )
    .await;
    let follow_up_task = insert_template_task(
        &state,
        org_id,
        workflow_id,
        run_id,
        ticket,
        "follow_up_task",
    )
    .await;

    let inbox = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/workflow-tasks?status=open",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let tasks = inbox["tasks"].as_array().expect("tasks");
    let record = tasks
        .iter()
        .find(|t| t["id"] == json!(response_task.to_string()))
        .expect("response task in inbox");
    assert_eq!(record["title"], json!("Record the first response"));
    assert_eq!(record["subject_id"], json!(ticket.to_string()));
    assert_eq!(record["assignee_kind"], json!("any"));
    assert!(record["checklist"]
        .as_array()
        .is_some_and(|c| !c.is_empty()));
    let follow = tasks
        .iter()
        .find(|t| t["id"] == json!(follow_up_task.to_string()))
        .expect("follow-up task in inbox");
    assert!(
        follow["form"]
            .as_array()
            .is_some_and(|fields| fields.iter().any(|f| f["key"] == json!("waiting_status"))),
        "follow-up task carries the waiting status field"
    );

    // Evidence note and required form fields gate completion.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{response_task}/complete"),
        Some(&owner),
        Some(json!({ "fields": {}, "files": [] })),
    )
    .await;
    assert_eq!(response.status(), 422, "missing evidence note refuses");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{response_task}/complete"),
        Some(&owner),
        Some(json!({
            "note": "Replied to the client",
            "fields": { "first_response_channel": "ticket_comment" },
            "files": []
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        422,
        "missing required long-text field refuses"
    );

    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{response_task}/complete"),
        Some(&owner),
        Some(json!({
            "note": "Replied to the client",
            "fields": {
                "first_response_channel": "ticket_comment",
                "first_response_summary": "Told the client we began triage."
            },
            "files": []
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "complete response task");
    let completed = body_json(response).await;
    assert_eq!(completed["task"]["status"], json!("completed"));
    assert_eq!(
        completed["task"]["completed_by"],
        json!(user_id.to_string())
    );
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{response_task}/complete"),
        Some(&owner),
        Some(json!({ "note": "Again", "fields": {}, "files": [] })),
    )
    .await;
    assert_eq!(response.status(), 409, "double completion is a conflict");

    // Waiver requires a real reason and records the reason.
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{follow_up_task}/waive"),
        Some(&owner),
        Some(json!({ "reason": "   " })),
    )
    .await;
    assert_eq!(response.status(), 422, "blank waiver reason refuses");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{follow_up_task}/waive"),
        Some(&owner),
        Some(json!({ "reason": "Client already supplied the missing details" })),
    )
    .await;
    assert_eq!(response.status(), 200, "waive follow-up task");
    let waived = body_json(response).await;
    assert_eq!(waived["task"]["status"], json!("waived"));
    assert_eq!(
        waived["task"]["waiver_reason"],
        json!("Client already supplied the missing details")
    );

    // Each decision enqueues one resume job for the parked run.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let jobs: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND kind = $2 \
         AND payload->>'run_id' = $3",
    )
    .bind(org_id)
    .bind(core_domain::workflow_runs::WORKFLOW_RESUME_JOB)
    .bind(run_id.to_string())
    .fetch_one(&mut *tx)
    .await
    .expect("count resume jobs");
    tx.commit().await.expect("commit");
    assert_eq!(jobs, 2, "one resume job per completed and waived task");

    // RLS: another organisation cannot read or complete the task.
    let (other, _, _) = fresh_org(&app, "triage-other").await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{response_task}"),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "cross-org task read is invisible");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{follow_up_task}/waive"),
        Some(&other),
        Some(json!({ "reason": "Not my task" })),
    )
    .await;
    assert_eq!(
        response.status(),
        404,
        "cross-org task mutation is invisible"
    );
}
