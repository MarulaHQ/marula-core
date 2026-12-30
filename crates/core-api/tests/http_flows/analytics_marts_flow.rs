//! Dataset manifest and financial/client gate flow for the curated analytics
//! marts (#423). Drives the real router against Postgres.

use crate::common::{body_json, register_org, send, test_state};
use axum::http::Method;
use core_api::state::AppState;
use serde_json::{json, Value};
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
) -> String {
    let password = "analytics-password-1234";
    let hash = core_api::auth::password::hash(password).expect("hash");
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let role_id: Uuid = if let Some(permissions) = permissions {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO roles (id, org_id, name, builtin, permissions, is_system) \
             VALUES ($1, $2, $3, NULL, $4, false)",
        )
        .bind(id)
        .bind(org_id)
        .bind(role_name)
        .bind(permissions)
        .execute(&mut *tx)
        .await
        .expect("custom role");
        id
    } else {
        sqlx::query_scalar("SELECT id FROM roles WHERE org_id = $1 AND builtin = $2")
            .bind(org_id)
            .bind(role_name)
            .fetch_one(&mut *tx)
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
    body_json(response).await["access_token"]
        .as_str()
        .expect("token")
        .to_string()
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
    let readonly = token_for_role(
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
    let author = token_for_role(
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
