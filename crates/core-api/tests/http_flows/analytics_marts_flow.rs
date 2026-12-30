//! Dataset manifest and financial/client gate flow for the curated analytics
//! marts (#423). Drives the real router against Postgres.

use crate::common::{body_json, register_org, send, test_state};
use axum::http::Method;
use core_api::routes::{chat_runner as ChatRunner, report_authoring};
use core_api::state::AppState;
use serde_json::{json, Value};
use std::sync::Arc;
use uuid::Uuid;

async fn me_org_id(app: &axum::Router, token: &str) -> Uuid {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200);
    Uuid::parse_str(
        body_json(response).await["org_id"]
            .as_str()
            .expect("org_id"),
    )
    .expect("uuid")
}

async fn token_for_role(
    state: &AppState,
    app: &axum::Router,
    org_id: Uuid,
    email: &str,
    role_name: &str,
    permissions: Option<Value>,
) -> (Uuid, String) {
    let password = "analytics-password-1234";
    let hash = core_api::auth::password::hash(password).expect("hash");
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let role_id: Uuid = if let Some(permissions) = permissions {
        let id = Uuid::now_v7();
        core_db::roles::insert_forked_role(&mut tx, id, org_id, role_name, None, &permissions)
            .await
            .expect("custom role");
        id
    } else {
        core_db::org_users::find_builtin_role_id(&mut *tx, org_id, role_name)
            .await
            .expect("builtin role")
    };
    let user_id = Uuid::now_v7();
    core_db::users::create_user(
        &mut *tx,
        user_id,
        org_id,
        email,
        "Analytics User",
        &hash,
        "UTC",
    )
    .await
    .expect("user");
    core_db::users::assign_role(&mut *tx, user_id, role_id)
        .await
        .expect("assign role");
    tx.commit().await.expect("commit");
    let response = send(
        app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(response.status(), 200, "login");
    let token = body_json(response).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    (user_id, token)
}

fn financial_spec() -> Value {
    json!({
        "view": "profitability_daily",
        "filters": [],
        "group_by": ["client_id"],
        "measures": [{"agg": "sum", "column": "revenue_base_minor"}],
        "viz": "bar"
    })
}

fn utilisation_spec() -> Value {
    json!({
        "view": "utilisation_capacity_daily",
        "filters": [],
        "group_by": ["user_id"],
        "measures": [{"agg": "sum", "column": "expected_minutes"}],
        "viz": "bar"
    })
}

#[tokio::test]
async fn manifest_lists_marts_with_measures_gates_and_metric_definitions() {
    let (_state, app) = test_state().await;
    let slug = format!("marts-manifest-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Marts Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();

    let response = send(
        &app,
        Method::GET,
        "/api/v1/report-catalog/datasets",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "manifest is served");
    let manifest = body_json(response).await;
    assert_eq!(manifest["manifest_version"], "1");
    let datasets = manifest["datasets"].as_array().expect("datasets");
    for slug in [
        "tickets",
        "client_margin",
        "utilisation_capacity_daily",
        "utilisation_activity_daily",
        "team_membership",
        "profitability_revenue_facts",
        "profitability_cost_facts",
        "profitability_daily",
        "invoice_payment_facts",
        "client_cohort_facts",
        "client_lifecycle",
        "client_lifecycle_events",
        "contract_revenue_versions",
        "contract_revenue_movements",
        "contract_revenue_coverage",
    ] {
        assert!(
            datasets.iter().any(|d| d["slug"] == slug),
            "manifest misses {slug}"
        );
    }
    let profit = datasets
        .iter()
        .find(|d| d["slug"] == "profitability_daily")
        .expect("profitability_daily");
    assert_eq!(profit["gate"], "financial");
    assert_eq!(
        profit["grain"],
        "one row per org, UTC day, client, contract and service type"
    );
    assert!(profit["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "financial:read"));
    assert!(!profit["measures"].as_array().unwrap().is_empty());
    assert!(!profit["columns"].as_array().unwrap().is_empty());
    assert!(!profit["example_sql"].as_str().unwrap().is_empty());
    let metrics = manifest["metric_definitions"].as_array().expect("metrics");
    assert!(metrics.iter().any(|m| m["key"] == "expected_minutes"));
    assert!(metrics.iter().any(|m| m["key"] == "margin_base"));

    // The builder catalog hides financial marts from a role without the
    // financial gates, while still serving the utilisation mart.
    let org_id = me_org_id(&app, &owner).await;
    let (_, readonly) = token_for_role(
        &_state,
        &app,
        org_id,
        &format!("ro-{}@marts.test", Uuid::now_v7().simple()),
        "read_only",
        None,
    )
    .await;
    let catalog = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/report-catalog",
            Some(&readonly),
            None,
        )
        .await,
    )
    .await;
    let views: Vec<&str> = catalog["views"]
        .as_array()
        .expect("views")
        .iter()
        .map(|v| v["view"].as_str().expect("view"))
        .collect();
    assert!(views.contains(&"utilisation_capacity_daily"));
    assert!(!views.contains(&"profitability_daily"));
    // The catalog remains readable as data metadata for reporting:view.
    let manifest_as_ro = send(
        &app,
        Method::GET,
        "/api/v1/report-catalog/datasets",
        Some(&readonly),
        None,
    )
    .await;
    assert_eq!(manifest_as_ro.status(), 200);
}

#[tokio::test]
async fn financial_mart_save_and_run_require_financial_gates() {
    let (state, app) = test_state().await;
    let slug = format!("marts-gates-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Marts Gates", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    let author_role = json!([
        {"matrix": {"module": "reporting", "action": "view"}},
        {"matrix": {"module": "reporting", "action": "create"}},
        {"matrix": {"module": "reporting", "action": "edit"}},
        {"matrix": {"module": "reporting", "action": "delete"}}
    ]);
    let (_, author) = token_for_role(
        &state,
        &app,
        org_id,
        &format!("author-{}@marts.test", Uuid::now_v7().simple()),
        "Analytics Author",
        Some(author_role),
    )
    .await;

    // Creating a definition on a financial mart is a typed 403 before any write.
    let fin_create = send(
        &app,
        Method::POST,
        "/api/v1/report-definitions",
        Some(&author),
        Some(json!({
            "name": "Financial by client",
            "spec": financial_spec(),
            "scope": "self",
            "idempotency_key": Uuid::now_v7().to_string()
        })),
    )
    .await;
    assert_eq!(fin_create.status(), 403, "financial authoring gate");

    // The same author can save an utilisation mart definition.
    let util_create = send(
        &app,
        Method::POST,
        "/api/v1/report-definitions",
        Some(&author),
        Some(json!({
            "name": "Expected capacity",
            "spec": utilisation_spec(),
            "scope": "self",
            "idempotency_key": Uuid::now_v7().to_string()
        })),
    )
    .await;
    assert_eq!(util_create.status(), 200, "utilisation definition saves");
    assert_eq!(
        body_json(util_create).await["spec"]["view"],
        json!("utilisation_capacity_daily")
    );

    // Inline preview obeys the same gate.
    let fin_run = send(
        &app,
        Method::POST,
        "/api/v1/reports/run-spec",
        Some(&author),
        Some(json!({"spec": financial_spec()})),
    )
    .await;
    assert_eq!(fin_run.status(), 403, "financial run-spec gate");
    let util_run = send(
        &app,
        Method::POST,
        "/api/v1/reports/run-spec",
        Some(&author),
        Some(json!({"spec": utilisation_spec()})),
    )
    .await;
    assert_eq!(util_run.status(), 200, "utilisation run-spec succeeds");

    // Admin can author the financial mart.
    let owner_fin = send(
        &app,
        Method::POST,
        "/api/v1/report-definitions",
        Some(&owner),
        Some(json!({
            "name": "Owner financial",
            "spec": financial_spec(),
            "scope": "org",
            "idempotency_key": Uuid::now_v7().to_string()
        })),
    )
    .await;
    assert_eq!(owner_fin.status(), 200);
}

async fn seed_ai_admission(app: &axum::Router, owner: &str, user_id: Uuid, hex: &str) {
    let response = send(
        app,
        Method::PUT,
        "/api/settings/org",
        Some(owner),
        Some(json!({ "key": "ai.features_enabled", "value": true })),
    )
    .await;
    assert_eq!(response.status(), 200, "master switch on");
    let response = send(
        app,
        Method::PUT,
        "/api/settings/ai/catalog",
        Some(owner),
        Some(json!({
            "provider": "openai",
            "model": "marula-test-chat",
            "label": "Marts Authoring Test",
            "capabilities": ["chat", "completion", "tools"],
            "cost_weight": 1,
            "idempotency_key": format!("marts-cat-{hex}"),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "catalog seed");
    let response = send(
        app,
        Method::PUT,
        "/api/settings/ai/credentials",
        Some(owner),
        Some(json!({
            "provider": "openai",
            "kind": "api_key",
            "secret": "sk-marts-authoring-test",
            "label": "org openai",
            "idempotency_key": format!("marts-cred-{hex}"),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "credential seed");
    let response = send(
        app,
        Method::PUT,
        "/api/settings/ai/grants",
        Some(owner),
        Some(json!({
            "surface_key": "general_chat",
            "grantee_kind": "user",
            "user_id": user_id.to_string(),
            "idempotency_key": format!("marts-grant-{hex}"),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "surface grant");
}

fn final_turn(content: &str) -> ChatRunner::ModelTurn {
    ChatRunner::ModelTurn {
        content: content.to_string(),
        tool_calls: Vec::new(),
        prompt_tokens: 100,
        completion_tokens: 40,
    }
}

#[tokio::test]
async fn authoring_verifier_refuses_financial_candidate_before_running_it() {
    let (state, app) = test_state().await;
    let slug = format!("marts-author-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Marts Authoring", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    let author_role = json!([
        {"matrix": {"module": "reporting", "action": "view"}},
        {"matrix": {"module": "reporting", "action": "create"}}
    ]);
    let (user_id, reporter) = token_for_role(
        &state,
        &app,
        org_id,
        &format!("reporter-{}@marts.test", Uuid::now_v7().simple()),
        "Analytics Reporter",
        Some(author_role),
    )
    .await;
    seed_ai_admission(&app, &owner, user_id, "reporter").await;

    let financial_spec = json!({
        "view": "profitability_daily",
        "filters": [],
        "group_by": [],
        "measures": [{"agg": "count"}],
        "viz": "stat"
    });
    let permitted_spec = json!({
        "view": "tickets",
        "filters": [],
        "group_by": [],
        "measures": [{"agg": "count"}],
        "viz": "stat"
    });
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![
            ChatRunner::ModelTurn {
                content: String::new(),
                tool_calls: vec![ChatRunner::ToolCallReq {
                    id: "v1".to_string(),
                    name: report_authoring::VERIFY_DRAFT_TOOL.to_string(),
                    arguments: json!({
                        "spec": financial_spec,
                        "card": { "window_days": 30 }
                    }),
                }],
                prompt_tokens: 40,
                completion_tokens: 10,
            },
            final_turn(
                &json!({
                    "name": "Permitted tickets total",
                    "spec": permitted_spec,
                    "card": { "window_days": 30 }
                })
                .to_string(),
            ),
        ])),
    );

    let response = send(
        &app,
        Method::POST,
        "/api/reports/author",
        Some(&reporter),
        Some(json!({
            "surface_key": "general_chat",
            "transcript": "Count tickets, and try a profitability total first."
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "permitted draft is returned");
    let body = body_json(response).await;
    assert_eq!(
        body["valid"],
        json!(true),
        "permitted draft validates: {body}"
    );
    assert_eq!(
        body["tool_calls"][0]["outcome"],
        json!("findings"),
        "the financial candidate is refused by the verifier, not reported clean: {body}"
    );
    assert_eq!(body["draft"]["spec"]["view"], json!("tickets"));
}

#[tokio::test]
async fn dashboard_definition_widget_omits_financial_definition_without_gate() {
    let (state, app) = test_state().await;
    let slug = format!("marts-dash-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Marts Dashboard", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;

    let created = send(
        &app,
        Method::POST,
        "/api/v1/report-definitions",
        Some(&owner),
        Some(json!({
            "name": "Financial by client",
            "spec": financial_spec(),
            "scope": "org",
            "idempotency_key": Uuid::now_v7().to_string()
        })),
    )
    .await;
    assert_eq!(
        created.status(),
        200,
        "owner saves the financial definition"
    );
    let def_id = body_json(created).await["id"]
        .as_str()
        .expect("definition id")
        .to_string();

    let viewer_role = json!([
        {"matrix": {"module": "reporting", "action": "view"}}
    ]);
    let (_, viewer) = token_for_role(
        &state,
        &app,
        org_id,
        &format!("viewer-{}@marts.test", Uuid::now_v7().simple()),
        "Dashboard Viewer",
        Some(viewer_role),
    )
    .await;

    let widget_id = format!("definition:{def_id}");
    let arrangement = json!({
        "version": 2,
        "widgets": [
            {"id": widget_id, "size": {"span": "full", "height": "tall"}}
        ]
    });
    for token in [&viewer, &owner] {
        let put = send(
            &app,
            Method::PUT,
            "/api/settings/user",
            Some(token),
            Some(json!({
                "key": "dashboards.widgets",
                "value": arrangement.to_string()
            })),
        )
        .await;
        assert_eq!(put.status(), 200, "arrangement write");
    }

    let viewer_snapshot = send(
        &app,
        Method::GET,
        "/api/dashboards/me/snapshot",
        Some(&viewer),
        None,
    )
    .await;
    assert_eq!(viewer_snapshot.status(), 200);
    let viewer_body = body_json(viewer_snapshot).await;
    assert!(
        viewer_body["widgets"].get(&widget_id).is_none(),
        "viewer without financial gates must not receive the widget: {viewer_body}"
    );
    assert!(
        !viewer_body["order"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == widget_id.as_str()),
        "forbidden widget is not ordered: {viewer_body}"
    );

    let owner_snapshot = send(
        &app,
        Method::GET,
        "/api/dashboards/me/snapshot",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(owner_snapshot.status(), 200);
    let owner_body = body_json(owner_snapshot).await;
    assert!(
        owner_body["widgets"][&widget_id]["rows"].is_array(),
        "owner with the gate still sees the widget: {owner_body}"
    );
}
