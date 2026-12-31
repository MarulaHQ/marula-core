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

// ---------------------------------------------------------------------------
// #419-#422 analytics report endpoints and #424 BI dataset connectors
// ---------------------------------------------------------------------------

fn day_offset(days: i64) -> String {
    (chrono::Utc::now().date_naive() + chrono::Duration::days(days))
        .format("%Y-%m-%d")
        .to_string()
}

async fn create_client_for_reports(
    app: &axum::Router,
    token: &str,
    name: &str,
    started: &str,
) -> String {
    let response = send(
        app,
        Method::POST,
        "/api/v1/clients",
        Some(token),
        Some(json!({
            "name": name,
            "lifecycle_started_on": started,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "create client");
    body_json(response).await["id"]
        .as_str()
        .expect("client id")
        .to_string()
}

async fn create_contract_for_reports(
    app: &axum::Router,
    token: &str,
    client_id: &str,
    amount: i64,
) -> String {
    let response = send(
        app,
        Method::POST,
        "/api/v1/contracts",
        Some(token),
        Some(json!({
            "client_id": client_id,
            "number": format!("AN-{}", Uuid::now_v7().simple()),
            "name": "Analytics recurring contract",
            "contract_type": "recurring",
            "status": "active",
            "currency": "USD",
            "effective_from": day_offset(-60),
            "billing_frequency": "monthly",
            "billing_anchor": day_offset(-60),
            "amount_minor": amount,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "create contract");
    body_json(response).await["id"]
        .as_str()
        .expect("contract id")
        .to_string()
}

async fn create_ticket_without_client(app: &axum::Router, token: &str) -> String {
    let boards = body_json(send(app, Method::GET, "/api/v1/boards", Some(token), None).await).await;
    let board_id = boards
        .as_array()
        .expect("boards")
        .iter()
        .find(|b| b["is_default"] == true)
        .expect("default board")["id"]
        .as_str()
        .expect("board id")
        .to_string();
    let response = send(
        app,
        Method::POST,
        "/api/v1/tickets",
        Some(token),
        Some(json!({
            "board_id": board_id,
            "title": "Analytics nullable-key ticket",
            "priority": "p3",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "create ticket");
    body_json(response).await["id"]
        .as_str()
        .expect("ticket id")
        .to_string()
}

async fn create_time_entry_for_reports(
    app: &axum::Router,
    token: &str,
    ticket_id: &str,
    days_ago: i64,
) {
    let started = chrono::Utc::now() - chrono::Duration::days(days_ago);
    let response = send(
        app,
        Method::POST,
        "/api/v1/time-entries",
        Some(token),
        Some(json!({
            "ticket_id": ticket_id,
            "started_at": started,
            "ended_at": started + chrono::Duration::minutes(60),
            "billable": true,
            "notes": "analytics nullable key fixture",
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "create time entry");
}

async fn send_x_api_key(
    app: &axum::Router,
    method: Method,
    uri: &str,
    key: &str,
) -> axum::response::Response {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("x-api-key", key)
        .body(axum::body::Body::empty())
        .unwrap();
    tower::ServiceExt::oneshot(app.clone(), request)
        .await
        .unwrap()
}

#[tokio::test]
async fn analytics_reports_serve_shapes_and_enforce_financial_client_gates() {
    let (state, app) = test_state().await;
    let slug = format!("analytics-reports-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Analytics Reports", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    // Pin coverage to the start of the current month so the MRR variance is
    // deterministic on any calendar day (a mid-month cutover is partial).
    sqlx::query!(
        "INSERT INTO contract_revenue_coverage (org_id, coverage_starts_on, origin) \
         VALUES ($1, date_trunc('month', now() AT TIME ZONE 'UTC')::date, 'live') \
         ON CONFLICT (org_id) DO NOTHING",
        org_id,
    )
    .execute(&state.pool)
    .await
    .expect("pin coverage to month start");
    let client_id =
        create_client_for_reports(&app, &owner, "Cohort Client", &day_offset(-60)).await;
    let _contract_id = create_contract_for_reports(&app, &owner, &client_id, 100_000).await;

    // Owner sees the four report surfaces with typed envelopes.
    let utilization = send(
        &app,
        Method::GET,
        "/api/v1/analytics/utilization?group_by=client&bucket=month",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(utilization.status(), 200, "utilization");
    let util = body_json(utilization).await;
    assert_eq!(util["kind"], json!("utilization"));
    assert!(util["rows"].is_array());
    assert!(
        util["summary"]["utilization_pct"].is_null()
            || util["summary"]["utilization_pct"].is_number()
    );
    assert!(util["warnings"].is_array());

    let entries = send(
        &app,
        Method::GET,
        "/api/v1/analytics/utilization/entries",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(entries.status(), 200, "utilization entries");
    assert!(body_json(entries).await["rows"].is_array());

    let mrr = send(
        &app,
        Method::GET,
        "/api/v1/analytics/mrr-variance",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(mrr.status(), 200, "mrr variance");
    let mrr_body = body_json(mrr).await;
    assert_eq!(mrr_body["kind"], json!("mrr_variance"));
    let mrr_rows = mrr_body["rows"].as_array().expect("mrr rows");
    assert_eq!(mrr_rows.len(), 12, "default trailing 12 month buckets");
    let current = mrr_rows.last().expect("current month");
    assert_eq!(current["expected_base_minor"], json!(100_000));
    assert_eq!(current["actual_base_minor"], json!(0));
    assert_eq!(current["variance_base_minor"], json!(-100_000));
    assert_eq!(current["partial_coverage"], json!(false));
    assert!(mrr_body["coverage_starts_on"].is_string());

    for group_by in ["client", "contract", "service_type"] {
        let profitability = send(
            &app,
            Method::GET,
            &format!("/api/v1/analytics/profitability?group_by={group_by}&direction=desc"),
            Some(&owner),
            None,
        )
        .await;
        assert_eq!(profitability.status(), 200, "profitability {group_by}");
        let profit = body_json(profitability).await;
        assert_eq!(profit["kind"], json!("profitability"));
        assert_eq!(profit["group_by"], json!(group_by));
        assert!(profit["rows"].is_array());
        assert!(profit["summary"]["revenue_base_minor"].is_number());
    }

    let facts = send(
        &app,
        Method::GET,
        "/api/v1/analytics/profitability/facts",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(facts.status(), 200, "profitability facts");
    assert!(body_json(facts).await["rows"].is_array());

    // Dataset paging over a view whose primary key has nullable columns
    // (client_id / work_type): the cursor must round-trip NULL and continue.
    let ticket_id = create_ticket_without_client(&app, &owner).await;
    create_time_entry_for_reports(&app, &owner, &ticket_id, 1).await;
    create_time_entry_for_reports(&app, &owner, &ticket_id, 2).await;
    let activity_page1 = send(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/utilisation_activity_daily/data?limit=1",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(activity_page1.status(), 200, "nullable-key dataset page 1");
    let activity_page1_body = body_json(activity_page1).await;
    assert_eq!(activity_page1_body["row_count"], json!(1));
    assert!(
        activity_page1_body["rows"][0]["client_id"].is_null(),
        "fixture row has a nullable primary-key column"
    );
    let activity_cursor = activity_page1_body["next_cursor"]
        .as_str()
        .expect("nullable-key next cursor")
        .to_string();
    let activity_page2 = send(
        &app,
        Method::GET,
        &format!(
            "/api/v1/analytics/datasets/utilisation_activity_daily/data?limit=1&cursor={activity_cursor}"
        ),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(activity_page2.status(), 200, "nullable-key dataset page 2");
    let activity_page2_body = body_json(activity_page2).await;
    assert_eq!(activity_page2_body["row_count"], json!(1));
    assert_ne!(
        activity_page1_body["page_sha256"],
        activity_page2_body["page_sha256"]
    );

    let cohorts = send(
        &app,
        Method::GET,
        "/api/v1/analytics/churn-cohorts",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(cohorts.status(), 200, "churn cohorts");
    let cohort_body = body_json(cohorts).await;
    assert_eq!(cohort_body["kind"], json!("churn_cohorts"));
    assert!(cohort_body["cohorts"].is_array());
    let cohort_rows = cohort_body["cohorts"].as_array().expect("cohort rows");
    assert!(
        !cohort_rows.is_empty(),
        "seeded client produces a cohort row"
    );
    assert_eq!(cohort_rows[0]["cohort_size"], json!(1));
    assert!(cohort_body["periods"].is_array());
    assert!(cohort_body["revenue_coverage_starts_on"].is_string());

    // A read-only role gets utilization (reporting:view) but typed 403s on
    // the financial and client-cohort surfaces.
    let (_, readonly) = token_for_role(
        &state,
        &app,
        org_id,
        &format!("ro-{}@analytics.test", Uuid::now_v7().simple()),
        "read_only",
        None,
    )
    .await;
    let ro_util = send(
        &app,
        Method::GET,
        "/api/v1/analytics/utilization",
        Some(&readonly),
        None,
    )
    .await;
    assert_eq!(ro_util.status(), 200, "read-only utilization");
    for path in [
        "/api/v1/analytics/mrr-variance",
        "/api/v1/analytics/profitability",
        "/api/v1/analytics/churn-cohorts",
        "/api/v1/bi-connections",
    ] {
        let response = send(&app, Method::GET, path, Some(&readonly), None).await;
        assert_eq!(response.status(), 403, "gate on {path}");
    }

    // Restricted-client visibility: a client restricted to the owner is hidden
    // from another financial viewer's profitability and cohort rows.
    let owner_id = body_json(send(&app, Method::GET, "/api/v1/me", Some(&owner), None).await).await
        ["user_id"]
        .as_str()
        .expect("owner user id")
        .to_string();
    sqlx::query("UPDATE clients SET restricted_to = $1 WHERE org_id = $2 AND id = $3")
        .bind(json!([owner_id]))
        .bind(org_id)
        .bind(Uuid::parse_str(&client_id).unwrap())
        .execute(&state.pool)
        .await
        .expect("restrict client");
    let finance_role = json!([
        {"matrix": {"module": "reporting", "action": "view"}},
        {"matrix": {"module": "clients", "action": "view"}},
        {"matrix": {"module": "invoicing", "action": "view"}},
        "view_financials"
    ]);
    let (_, finance) = token_for_role(
        &state,
        &app,
        org_id,
        &format!("fin-{}@analytics.test", Uuid::now_v7().simple()),
        "Analytics Finance",
        Some(finance_role),
    )
    .await;
    let restricted_fin = send(
        &app,
        Method::GET,
        "/api/v1/analytics/churn-cohorts",
        Some(&finance),
        None,
    )
    .await;
    assert_eq!(restricted_fin.status(), 200, "finance viewer cohort call");
    let restricted_body = body_json(restricted_fin).await;
    assert!(
        restricted_body["cohorts"]
            .as_array()
            .expect("cohorts")
            .is_empty(),
        "restricted client excluded: {restricted_body}"
    );
    let hidden_filter = send(
        &app,
        Method::GET,
        &format!("/api/v1/analytics/profitability?client_id={client_id}"),
        Some(&finance),
        None,
    )
    .await;
    assert_eq!(
        hidden_filter.status(),
        404,
        "restricted client filter hides"
    );
}

#[tokio::test]
async fn mrr_variance_marks_a_mid_month_cutover_partial_and_withholds_variance() {
    let (state, app) = test_state().await;
    let slug = format!("mrr-cutover-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "MRR Cutover", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    sqlx::query!(
        "INSERT INTO contract_revenue_coverage (org_id, coverage_starts_on, origin) \
         VALUES ($1, date_trunc('month', now() AT TIME ZONE 'UTC')::date + 1, 'live')",
        org_id,
    )
    .execute(&state.pool)
    .await
    .expect("seed mid-month coverage");
    let client_id =
        create_client_for_reports(&app, &owner, "Cutover Client", &day_offset(-60)).await;
    let _contract_id = create_contract_for_reports(&app, &owner, &client_id, 100_000).await;
    let month = chrono::Utc::now()
        .date_naive()
        .format("%Y-%m-01")
        .to_string();
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/analytics/mrr-variance?from={month}&to={month}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "mrr variance");
    let body = body_json(response).await;
    let row = &body["rows"][0];
    assert_eq!(row["pre_coverage"], json!(false));
    assert_eq!(row["partial_coverage"], json!(true));
    assert_eq!(row["expected_complete"], json!(false));
    assert_eq!(row["actual_complete"], json!(false));
    assert!(row["variance_base_minor"].is_null());
    assert!(body["summary"]["variance_base_minor"].is_null());
    assert!(
        body["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .any(|w| w.as_str().is_some_and(|s| s.contains("partial"))),
        "cutover warning: {body}"
    );
}

#[tokio::test]
async fn bi_connections_mint_scoped_dataset_feed_and_rotate_read_only_keys() {
    let (state, app) = test_state().await;
    let slug = format!("bi-conn-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "BI Connectors", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    let _ = create_client_for_reports(&app, &owner, "BI Client", &day_offset(-30)).await;
    let client_id = create_client_for_reports(&app, &owner, "BI Client 2", &day_offset(-30)).await;
    let _ = create_contract_for_reports(&app, &owner, &client_id, 50_000).await;
    let _ = create_contract_for_reports(&app, &owner, &client_id, 70_000).await;
    // A second user gives the capacity mart at least two rows for cursor paging.
    let _ = token_for_role(
        &state,
        &app,
        org_id,
        &format!("bi-user-{}@bi.test", Uuid::now_v7().simple()),
        "read_only",
        None,
    )
    .await;

    // Create a non-financial connection: raw key returned once, never stored.
    let created = send(
        &app,
        Method::POST,
        "/api/v1/bi-connections",
        Some(&owner),
        Some(json!({
            "label": "Metabase prod",
            "target_kind": "metabase",
            "config": { "base_url": "https://bi.example.test", "workspace": "Finance" },
            "enabled": true,
            "include_financial": false
        })),
    )
    .await;
    assert_eq!(created.status(), 201, "create BI connection");
    let created_body = body_json(created).await;
    let raw_key = created_body["raw_key"]
        .as_str()
        .expect("raw key")
        .to_string();
    assert!(raw_key.starts_with("mrl_"));
    let conn_id = created_body["id"]
        .as_str()
        .expect("connection id")
        .to_string();
    assert_eq!(created_body["credential_active"], json!(true));
    assert_eq!(
        created_body["credential_prefix"].as_str().unwrap().len(),
        12
    );
    assert_eq!(created_body["credential_scopes"], json!(["analytics:read"]));

    let list = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/bi-connections",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(list["connections"].as_array().unwrap().len(), 1);
    assert!(
        list["connections"][0]["raw_key"].is_null(),
        "raw key never listed"
    );
    assert_eq!(list["connections"][0]["label"], json!("Metabase prod"));

    // Test action records a typed result on the connection.
    let tested = send(
        &app,
        Method::POST,
        &format!("/api/v1/bi-connections/{conn_id}/test"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(tested.status(), 200, "test connection");
    let tested_body = body_json(tested).await;
    assert_eq!(tested_body["ok"], json!(true), "{tested_body}");
    assert!(tested_body["checks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|c| c["passed"] == true));

    // The non-financial machine key sees non-financial datasets only.
    let datasets = send_x_api_key(&app, Method::GET, "/api/v1/analytics/datasets", &raw_key).await;
    assert_eq!(datasets.status(), 200, "dataset list with api key");
    let datasets_body = body_json(datasets).await;
    let slugs: Vec<&str> = datasets_body["datasets"]
        .as_array()
        .expect("datasets")
        .iter()
        .map(|d| d["slug"].as_str().expect("slug"))
        .collect();
    assert!(slugs.contains(&"utilisation_capacity_daily"));
    assert!(
        !slugs.contains(&"profitability_daily"),
        "financial dataset filtered"
    );
    assert!(
        !slugs.contains(&"contract_revenue_versions"),
        "financial dataset filtered"
    );
    let financial_data = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/profitability_daily/data",
        &raw_key,
    )
    .await;
    assert_eq!(financial_data.status(), 403, "financial dataset gate");
    let schema = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/utilisation_capacity_daily",
        &raw_key,
    )
    .await;
    assert_eq!(schema.status(), 200, "schema for allowed dataset");

    // Known column data endpoint pages deterministically; unknown column/filter refuse.
    let page1 = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/utilisation_capacity_daily/data?limit=1",
        &raw_key,
    )
    .await;
    assert_eq!(page1.status(), 200, "dataset data page 1");
    let page1_body = body_json(page1).await;
    assert_eq!(page1_body["row_count"], json!(1));
    assert!(
        page1_body["total_rows"].as_i64().unwrap_or(0) >= 2,
        "capacity mart has a row per user"
    );
    let cursor = page1_body["next_cursor"]
        .as_str()
        .expect("next cursor")
        .to_string();
    let page2 = send_x_api_key(
        &app,
        Method::GET,
        &format!(
            "/api/v1/analytics/datasets/utilisation_capacity_daily/data?limit=1&cursor={cursor}"
        ),
        &raw_key,
    )
    .await;
    assert_eq!(page2.status(), 200, "dataset data page 2");
    let page2_body = body_json(page2).await;
    assert_eq!(page2_body["row_count"], json!(1));
    assert_ne!(page1_body["page_sha256"], page2_body["page_sha256"]);

    let unknown_column = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/utilisation_capacity_daily/data?columns=not_a_column",
        &raw_key,
    )
    .await;
    assert_eq!(unknown_column.status(), 422, "unknown column refuses");
    let empty_columns = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/utilisation_capacity_daily/data?columns=",
        &raw_key,
    )
    .await;
    assert_eq!(
        empty_columns.status(),
        422,
        "explicit empty columns refuses"
    );
    let unknown_filter = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/utilisation_capacity_daily/data?filters=%7B%22not_a_column%22%3A%22x%22%7D",
        &raw_key,
    )
    .await;
    assert_eq!(unknown_filter.status(), 422, "unknown filter refuses");
    let unknown_dataset = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/not_a_dataset/data",
        &raw_key,
    )
    .await;
    assert_eq!(unknown_dataset.status(), 404, "unknown dataset refuses");

    let csv = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/utilisation_capacity_daily/data?format=csv&limit=1",
        &raw_key,
    )
    .await;
    assert_eq!(csv.status(), 200, "csv export");
    assert_eq!(
        csv.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/csv; charset=utf-8")
    );
    assert!(csv.headers().get("x-next-cursor").is_some());

    // Rotate: old key is revoked immediately, new key keeps the same scope.
    let rotated = send(
        &app,
        Method::POST,
        &format!("/api/v1/bi-connections/{conn_id}/credential"),
        Some(&owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(rotated.status(), 200, "rotate credential");
    let rotated_body = body_json(rotated).await;
    let new_key = rotated_body["raw_key"]
        .as_str()
        .expect("new raw key")
        .to_string();
    assert_ne!(new_key, raw_key);
    assert_eq!(rotated_body["credential_scopes"], json!(["analytics:read"]));
    let old_key_after_rotate =
        send_x_api_key(&app, Method::GET, "/api/v1/analytics/datasets", &raw_key).await;
    assert_eq!(
        old_key_after_rotate.status(),
        401,
        "rotated-out key revoked"
    );
    let new_key_works =
        send_x_api_key(&app, Method::GET, "/api/v1/analytics/datasets", &new_key).await;
    assert_eq!(new_key_works.status(), 200, "rotated key works");

    // The analytics scope grants Clients View internally for dataset gates,
    // but the machine scope boundary keeps it away from `/api/clients`.
    let clients_denied = send_x_api_key(&app, Method::GET, "/api/v1/clients", &new_key).await;
    assert_eq!(
        clients_denied.status(),
        403,
        "analytics-only key cannot read clients"
    );
    let combined = send(
        &app,
        Method::POST,
        "/api/v1/api-keys",
        Some(&owner),
        Some(json!({
            "name": "Analytics plus clients",
            "scopes": ["analytics:read", "clients:read"]
        })),
    )
    .await;
    assert_eq!(combined.status(), 201, "combined-scope key created");
    let combined_key = body_json(combined).await["raw_key"]
        .as_str()
        .expect("combined raw key")
        .to_string();
    let clients_allowed = send_x_api_key(&app, Method::GET, "/api/v1/clients", &combined_key).await;
    assert_eq!(
        clients_allowed.status(),
        200,
        "a key that separately holds clients:read keeps client access"
    );

    // A financial connection mints the additional scope and can read financial data.
    let financial_created = send(
        &app,
        Method::POST,
        "/api/v1/bi-connections",
        Some(&owner),
        Some(json!({
            "label": "Power BI finance",
            "target_kind": "power_bi",
            "config": { "workspace": "Analytics" },
            "include_financial": true
        })),
    )
    .await;
    assert_eq!(financial_created.status(), 201);
    let financial_body = body_json(financial_created).await;
    let financial_key = financial_body["raw_key"]
        .as_str()
        .expect("financial raw key")
        .to_string();
    assert_eq!(
        financial_body["credential_scopes"],
        json!(["analytics:read", "analytics:financial:read"])
    );
    let financial_list = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets",
        &financial_key,
    )
    .await;
    let financial_list_body = body_json(financial_list).await;
    assert!(financial_list_body["datasets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["slug"] == "profitability_daily"));
    let financial_read = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/profitability_daily/data?limit=5",
        &financial_key,
    )
    .await;
    assert_eq!(financial_read.status(), 200, "financial dataset read");

    // Rotating a financial connection down to non-financial persists the new
    // scope list, and a later rotation without an override keeps it narrowed.
    let narrowed = send(
        &app,
        Method::POST,
        &format!(
            "/api/v1/bi-connections/{}/credential",
            financial_body["id"]
                .as_str()
                .expect("financial connection id")
        ),
        Some(&owner),
        Some(json!({ "include_financial": false })),
    )
    .await;
    assert_eq!(narrowed.status(), 200, "narrow financial credential");
    let narrowed_body = body_json(narrowed).await;
    assert_eq!(
        narrowed_body["credential_scopes"],
        json!(["analytics:read"])
    );
    let narrowed_key = narrowed_body["raw_key"]
        .as_str()
        .expect("narrowed raw key")
        .to_string();
    let financial_denied_again = send_x_api_key(
        &app,
        Method::GET,
        "/api/v1/analytics/datasets/profitability_daily/data",
        &narrowed_key,
    )
    .await;
    assert_eq!(
        financial_denied_again.status(),
        403,
        "narrowed rotation loses financial scope"
    );
    let rotated_again = send(
        &app,
        Method::POST,
        &format!(
            "/api/v1/bi-connections/{}/credential",
            financial_body["id"]
                .as_str()
                .expect("financial connection id")
        ),
        Some(&owner),
        Some(json!({})),
    )
    .await;
    assert_eq!(rotated_again.status(), 200, "rotate without override");
    assert_eq!(
        body_json(rotated_again).await["credential_scopes"],
        json!(["analytics:read"]),
        "later rotation keeps the persisted narrowed scopes"
    );

    // Update and delete: delete revokes the credential too.
    let patched = send(
        &app,
        Method::PATCH,
        &format!("/api/v1/bi-connections/{conn_id}"),
        Some(&owner),
        Some(json!({ "enabled": false, "label": "Metabase paused" })),
    )
    .await;
    assert_eq!(patched.status(), 200, "patch connection");
    let patched_body = body_json(patched).await;
    assert_eq!(patched_body["enabled"], json!(false));
    assert_eq!(patched_body["label"], json!("Metabase paused"));
    let disabled_key =
        send_x_api_key(&app, Method::GET, "/api/v1/analytics/datasets", &new_key).await;
    assert_eq!(
        disabled_key.status(),
        403,
        "disabled connection's credential is refused"
    );
    let disabled_test = send(
        &app,
        Method::POST,
        &format!("/api/v1/bi-connections/{conn_id}/test"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(disabled_test.status(), 200, "test disabled connection");
    let disabled_test_body = body_json(disabled_test).await;
    assert_eq!(
        disabled_test_body["ok"],
        json!(false),
        "a disabled connection must not pass its test: {disabled_test_body}"
    );
    assert!(
        disabled_test_body["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "connection_enabled" && c["passed"] == false),
        "the enabled check is reported separately"
    );
    let deleted = send(
        &app,
        Method::DELETE,
        &format!("/api/v1/bi-connections/{conn_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(deleted.status(), 204, "delete connection");
    let key_after_delete =
        send_x_api_key(&app, Method::GET, "/api/v1/analytics/datasets", &new_key).await;
    assert_eq!(
        key_after_delete.status(),
        401,
        "deleted connection key revoked"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_bi_credential_rotations_leave_only_the_final_key_active() {
    let (state, app) = test_state().await;
    let slug = format!("bi-race-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "BI Race", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    let label = "Concurrent rotation";
    let created = send(
        &app,
        Method::POST,
        "/api/v1/bi-connections",
        Some(&owner),
        Some(json!({
            "label": label,
            "target_kind": "metabase",
            "config": {},
            "enabled": true,
            "include_financial": false
        })),
    )
    .await;
    assert_eq!(created.status(), 201, "create connection");
    let conn_id = body_json(created).await["id"]
        .as_str()
        .expect("connection id")
        .to_string();
    let path = format!("/api/v1/bi-connections/{conn_id}/credential");
    let (app_a, app_b) = (app.clone(), app.clone());
    let (owner_a, owner_b) = (owner.clone(), owner.clone());
    let (path_a, path_b) = (path.clone(), path.clone());
    let (first, second) = tokio::join!(
        send(
            &app_a,
            Method::POST,
            &path_a,
            Some(&owner_a),
            Some(json!({}))
        ),
        send(
            &app_b,
            Method::POST,
            &path_b,
            Some(&owner_b),
            Some(json!({}))
        )
    );
    assert_eq!(first.status(), 200, "first concurrent rotation");
    assert_eq!(second.status(), 200, "second concurrent rotation");
    let key_a = body_json(first).await["raw_key"]
        .as_str()
        .expect("first raw key")
        .to_string();
    let key_b = body_json(second).await["raw_key"]
        .as_str()
        .expect("second raw key")
        .to_string();

    let active = sqlx::query_scalar!(
        r#"SELECT count(*) AS "active!" FROM api_keys WHERE org_id = $1 AND name = $2 AND revoked_at IS NULL"#,
        org_id,
        format!("BI: {label}"),
    )
    .fetch_one(&state.pool)
    .await
    .expect("count active keys");
    assert_eq!(active, 1, "only the final rotated key may stay active");

    let a = send_x_api_key(&app, Method::GET, "/api/v1/analytics/datasets", &key_a).await;
    let b = send_x_api_key(&app, Method::GET, "/api/v1/analytics/datasets", &key_b).await;
    let working = (a.status() == 200) as i64 + (b.status() == 200) as i64;
    assert_eq!(working, 1, "exactly one returned key is usable");
}

#[tokio::test]
async fn each_named_bi_recipe_walks_manifest_pages_and_csv_export() {
    let (state, app) = test_state().await;
    let slug = format!("bi-recipe-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "BI Recipes", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    // A second user gives the capacity mart at least two rows to page over.
    let _ = token_for_role(
        &state,
        &app,
        org_id,
        &format!("recipe-user-{}@bi.test", Uuid::now_v7().simple()),
        "read_only",
        None,
    )
    .await;

    for target_kind in ["metabase", "superset", "power_bi"] {
        let created = send(
            &app,
            Method::POST,
            "/api/v1/bi-connections",
            Some(&owner),
            Some(json!({
                "label": format!("Recipe {target_kind}"),
                "target_kind": target_kind,
                "config": {},
                "enabled": true,
                "include_financial": false
            })),
        )
        .await;
        assert_eq!(created.status(), 201, "{target_kind} connection");
        let raw_key = body_json(created).await["raw_key"]
            .as_str()
            .expect("raw key")
            .to_string();

        let manifest =
            send_x_api_key(&app, Method::GET, "/api/v1/analytics/datasets", &raw_key).await;
        assert_eq!(manifest.status(), 200, "{target_kind} manifest");
        let manifest_body = body_json(manifest).await;
        assert_eq!(manifest_body["manifest_version"], json!("1"));
        assert!(manifest_body["datasets"]
            .as_array()
            .expect("datasets")
            .iter()
            .any(|d| d["slug"] == "utilisation_capacity_daily"));

        let schema = send_x_api_key(
            &app,
            Method::GET,
            "/api/v1/analytics/datasets/utilisation_capacity_daily",
            &raw_key,
        )
        .await;
        assert_eq!(schema.status(), 200, "{target_kind} schema");
        assert_eq!(
            body_json(schema).await["slug"],
            json!("utilisation_capacity_daily")
        );

        let page1 = send_x_api_key(
            &app,
            Method::GET,
            "/api/v1/analytics/datasets/utilisation_capacity_daily/data?limit=1",
            &raw_key,
        )
        .await;
        assert_eq!(page1.status(), 200, "{target_kind} page 1");
        let page1_body = body_json(page1).await;
        assert_eq!(page1_body["row_count"], json!(1));
        let cursor = page1_body["next_cursor"]
            .as_str()
            .expect("next cursor")
            .to_string();
        let page2 = send_x_api_key(
            &app,
            Method::GET,
            &format!(
                "/api/v1/analytics/datasets/utilisation_capacity_daily/data?limit=1&cursor={cursor}"
            ),
            &raw_key,
        )
        .await;
        assert_eq!(page2.status(), 200, "{target_kind} page 2");
        let page2_body = body_json(page2).await;
        assert_eq!(page2_body["row_count"], json!(1));
        assert_ne!(page1_body["page_sha256"], page2_body["page_sha256"]);

        let csv = send_x_api_key(
            &app,
            Method::GET,
            "/api/v1/analytics/datasets/utilisation_capacity_daily/data?format=csv&limit=5",
            &raw_key,
        )
        .await;
        assert_eq!(csv.status(), 200, "{target_kind} csv export");
        assert_eq!(
            csv.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/csv; charset=utf-8")
        );
        assert!(csv.headers().get("x-row-count").is_some());
    }
}

#[tokio::test]
async fn analytics_marts_save_and_pin_through_definition_and_dashboard_cards() {
    let (_state, app) = test_state().await;
    let slug = format!("marts-save-pin-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Marts Save Pin", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();

    let specs = [
        (
            "Utilization trend",
            json!({
                "view": "utilisation_activity_daily",
                "filters": [],
                "group_by": ["day"],
                "measures": [{"agg": "sum", "column": "logged_minutes"}],
                "viz": "line"
            }),
        ),
        (
            "MRR movements",
            json!({
                "view": "contract_revenue_movements",
                "filters": [],
                "group_by": ["movement"],
                "measures": [{"agg": "sum", "column": "delta_base_mrr_amount_minor"}],
                "viz": "bar"
            }),
        ),
        (
            "Profitability by client",
            json!({
                "view": "profitability_daily",
                "filters": [],
                "group_by": ["client_id"],
                "measures": [{"agg": "sum", "column": "revenue_base_minor"}],
                "viz": "bar"
            }),
        ),
        (
            "Client cohort months",
            json!({
                "view": "client_cohort_facts",
                "filters": [],
                "group_by": ["month"],
                "measures": [{"agg": "count"}],
                "viz": "table"
            }),
        ),
    ];
    let mut widget_ids = Vec::new();
    for (name, spec) in specs {
        let created = send(
            &app,
            Method::POST,
            "/api/v1/report-definitions",
            Some(&owner),
            Some(json!({
                "name": name,
                "spec": spec,
                "card": { "window_days": 30 },
                "scope": "org",
                "idempotency_key": Uuid::now_v7().to_string()
            })),
        )
        .await;
        assert_eq!(created.status(), 200, "save {name}");
        let id = body_json(created).await["id"]
            .as_str()
            .expect("definition id")
            .to_string();
        widget_ids.push(format!("definition:{id}"));
    }

    let arrangement = json!({
        "version": 2,
        "widgets": widget_ids
            .iter()
            .map(|id| json!({ "id": id, "size": { "span": "half", "height": "regular" } }))
            .collect::<Vec<_>>()
    });
    let put = send(
        &app,
        Method::PUT,
        "/api/settings/user",
        Some(&owner),
        Some(json!({
            "key": "dashboards.widgets",
            "value": arrangement.to_string()
        })),
    )
    .await;
    assert_eq!(put.status(), 200, "pin saved reports");

    let snapshot = send(
        &app,
        Method::GET,
        "/api/dashboards/me/snapshot",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(snapshot.status(), 200, "pinned dashboard snapshot");
    let body = body_json(snapshot).await;
    for widget_id in &widget_ids {
        assert!(
            body["widgets"][widget_id]["rows"].is_array(),
            "pinned card {widget_id} runs through the dashboard contract: {body}"
        );
    }
}
