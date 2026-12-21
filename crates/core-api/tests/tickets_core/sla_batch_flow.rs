//! Batch SLA clock read (`GET /api/tickets/sla?ids=<csv>`) through the real
//! router against Postgres.
//!
//! Purpose: the ledger turns a page of rows into ONE batch request instead of
//! one request per row. The contract worth pinning:
//!
//!   * each visible id gets the same `TicketSlaStatus` shape the single
//!     `/api/tickets/{id}/sla` route returns;
//!   * duplicates collapse, order follows the caller's list;
//!   * a missing, cross-org or restricted-client id is that id's `null`
//!     (the batch form of the single route's 404), never a stranger's clock;
//!   * empty, malformed or over-100 input is a typed 422 `validation_failed`,
//!     never a silently truncated answer;
//!   * the single-ticket route stays and keeps its own visibility rule.
//!
//! Non-purpose: calendar cache behavior in isolation and the query plan (the
//! `EXPLAIN` measurement lives with the perf harness).

use crate::common::{body_json, register_org_token, send, test_state as boot_state};
use axum::Router;
use core_api::state::AppState;
use serde_json::{json, Value};
use uuid::Uuid;

async fn default_board_id(app: &Router, token: &str) -> String {
    let response = send(
        app,
        axum::http::Method::GET,
        "/api/boards/nav",
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    body.as_array()
        .expect("nav array")
        .iter()
        .find(|b| b["is_default"] == true)
        .and_then(|b| b["id"].as_str())
        .expect("default board id")
        .to_string()
}

async fn create_ticket(
    app: &Router,
    token: &str,
    board_id: &str,
    title: &str,
    client_id: Option<&str>,
) -> Value {
    let mut payload = json!({
        "board_id": board_id,
        "title": title,
        "priority": "p3",
        "idempotency_key": Uuid::now_v7().to_string(),
    });
    if let Some(client_id) = client_id {
        payload["client_id"] = json!(client_id);
    }
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/tickets",
        Some(token),
        Some(payload),
    )
    .await;
    assert_eq!(response.status(), 200, "ticket create must succeed");
    body_json(response).await
}

async fn single_sla(app: &Router, token: &str, ticket_id: &str) -> (u16, Value) {
    let response = send(
        app,
        axum::http::Method::GET,
        &format!("/api/tickets/{ticket_id}/sla"),
        Some(token),
        None,
    )
    .await;
    let status = response.status().as_u16();
    (status, body_json(response).await)
}

async fn batch_sla(app: &Router, token: &str, ids: &[String]) -> (u16, Value) {
    let response = send(
        app,
        axum::http::Method::GET,
        &format!("/api/tickets/sla?ids={}", ids.join(",")),
        Some(token),
        None,
    )
    .await;
    let status = response.status().as_u16();
    (status, body_json(response).await)
}

/// Seeds a technician who can view tickets but is not an admin, so the
/// restricted-client rule is the only thing hiding the client.
async fn technician_token(state: &AppState, app: &Router, org_id: Uuid, slug: &str) -> String {
    let user_id = Uuid::now_v7();
    let email = format!("tech@{slug}.test");
    let password = "correct-horse-battery";
    let hash = core_api::auth::password::hash(password).expect("hash");
    core_db::users::create_user(&state.pool, user_id, org_id, &email, "Tech", &hash, "UTC")
        .await
        .expect("technician");
    let roles = core_db::roles::list_roles(&state.pool, org_id)
        .await
        .expect("roles");
    let technician = roles
        .iter()
        .find(|role| role.builtin.as_deref() == Some("technician"))
        .expect("the technician preset is seeded at registration");
    core_db::users::assign_role(&state.pool, user_id, technician.id)
        .await
        .expect("assign role");
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(response.status(), 200, "technician login");
    body_json(response).await["access_token"]
        .as_str()
        .expect("access token")
        .to_string()
}

#[tokio::test]
async fn batch_returns_visible_clocks_in_order_and_nulls_hidden_ids() {
    let (_state, app) = boot_state().await;
    let slug = format!("sla-batch-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "SLA Batch Co", &slug).await;
    let board_id = default_board_id(&app, &token).await;

    let ticket_a = create_ticket(&app, &token, &board_id, "VPN flapping", None).await;
    let ticket_b = create_ticket(&app, &token, &board_id, "Mail queue stuck", None).await;
    let id_a = ticket_a["id"].as_str().unwrap().to_string();
    let id_b = ticket_b["id"].as_str().unwrap().to_string();

    let (single_status, single_a) = single_sla(&app, &token, &id_a).await;
    assert_eq!(single_status, 200, "the single-ticket route stays");
    assert_eq!(single_a["applied"], true);

    let missing = Uuid::now_v7().to_string();
    let (status, body) = batch_sla(
        &app,
        &token,
        &[id_a.clone(), id_b.clone(), id_a.clone(), missing.clone()],
    )
    .await;
    assert_eq!(status, 200, "batch body: {body}");
    let statuses = body["statuses"].as_array().expect("statuses array");
    assert_eq!(statuses.len(), 3, "duplicates collapse, order is preserved");
    assert_eq!(statuses[0]["ticket_id"], json!(id_a));
    assert_eq!(statuses[1]["ticket_id"], json!(id_b));
    assert_eq!(statuses[2]["ticket_id"], json!(missing));

    let a = &statuses[0]["status"];
    assert_eq!(a["applied"], true);
    assert_eq!(
        a["state"], single_a["state"],
        "same state as the single route"
    );
    assert_eq!(a["breached"], single_a["breached"]);
    assert_eq!(a["paused"], single_a["paused"]);
    let single_minutes = single_a["minutes_remaining"].as_i64().expect("minutes");
    let batch_minutes = a["minutes_remaining"].as_i64().expect("minutes");
    assert!(
        (single_minutes - batch_minutes).abs() <= 1,
        "batch and single clocks agree within a minute boundary"
    );
    assert_eq!(statuses[1]["status"]["applied"], true);
    assert!(
        statuses[2]["status"].is_null(),
        "a missing id answers null rather than an error or another ticket's clock"
    );

    // Cross-org: a ticket from another org is invisible, exactly like a
    // missing one.
    let other_slug = format!("sla-batch-other-{}", Uuid::now_v7().simple());
    let other_token = register_org_token(&app, "Other Org", &other_slug).await;
    let other_board = default_board_id(&app, &other_token).await;
    let foreign = create_ticket(&app, &other_token, &other_board, "Foreign ticket", None).await;
    let foreign_id = foreign["id"].as_str().unwrap().to_string();
    let (cross_status, cross_body) =
        batch_sla(&app, &token, std::slice::from_ref(&foreign_id)).await;
    assert_eq!(cross_status, 200);
    assert!(
        cross_body["statuses"][0]["status"].is_null(),
        "cross-org id must not leak a clock"
    );
    let (own_status, own_body) = batch_sla(&app, &other_token, &[id_a, foreign_id.clone()]).await;
    assert_eq!(own_status, 200);
    assert!(own_body["statuses"][0]["status"].is_null());
    assert_eq!(own_body["statuses"][1]["status"]["applied"], true);
}

#[tokio::test]
async fn restricted_client_ticket_is_null_in_batch_and_404_on_single_route() {
    let (state, app) = boot_state().await;
    let slug = format!("sla-restricted-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Restricted SLA Co", &slug).await;
    let me =
        body_json(send(&app, axum::http::Method::GET, "/api/me", Some(&token), None).await).await;
    let owner_id: Uuid = serde_json::from_value(me["user_id"].clone()).expect("owner id");
    let org_id: Uuid = serde_json::from_value(me["org_id"].clone()).expect("org id");
    let tech = technician_token(&state, &app, org_id, &slug).await;
    let board_id = default_board_id(&app, &token).await;

    let restricted_client = Uuid::now_v7();
    let restricted_to = json!([owner_id]);
    sqlx::query!(
        "INSERT INTO clients (id, org_id, name, restricted_to) VALUES ($1, $2, $3, $4)",
        restricted_client,
        org_id,
        "Restricted Co",
        restricted_to
    )
    .execute(&state.pool)
    .await
    .expect("restricted client");

    let restricted_ticket = create_ticket(
        &app,
        &token,
        &board_id,
        "Restricted client ticket",
        Some(&restricted_client.to_string()),
    )
    .await;
    let open_ticket = create_ticket(&app, &token, &board_id, "Open ticket", None).await;
    let restricted_id = restricted_ticket["id"].as_str().unwrap().to_string();
    let open_id = open_ticket["id"].as_str().unwrap().to_string();

    // Owner (admin) sees both clocks.
    let (owner_status, owner_body) =
        batch_sla(&app, &token, &[restricted_id.clone(), open_id.clone()]).await;
    assert_eq!(owner_status, 200);
    assert_eq!(owner_body["statuses"][0]["status"]["applied"], true);
    assert_eq!(owner_body["statuses"][1]["status"]["applied"], true);

    // Technician sees the open clock and gets null in place of the restricted one.
    let (tech_status, tech_body) =
        batch_sla(&app, &tech, &[restricted_id.clone(), open_id.clone()]).await;
    assert_eq!(tech_status, 200, "technician batch: {tech_body}");
    assert!(
        tech_body["statuses"][0]["status"].is_null(),
        "restricted client's ticket must not reveal its clock"
    );
    assert_eq!(tech_body["statuses"][1]["status"]["applied"], true);

    // The single route keeps returning 404 for the same ticket.
    let (single_status, _) = single_sla(&app, &tech, &restricted_id).await;
    assert_eq!(single_status, 404);
}

#[tokio::test]
async fn malformed_or_over_bound_ids_are_typed_validation_errors() {
    let (_state, app) = boot_state().await;
    let slug = format!("sla-invalid-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "SLA Invalid Co", &slug).await;

    let missing_param = send(
        &app,
        axum::http::Method::GET,
        "/api/tickets/sla",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(missing_param.status(), 422);
    assert_eq!(
        body_json(missing_param).await["error"]["reason"],
        "validation_failed"
    );

    for query in ["ids=", "ids=not-a-uuid", "ids=,,,"] {
        let response = send(
            &app,
            axum::http::Method::GET,
            &format!("/api/tickets/sla?{query}"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(response.status(), 422, "query={query}");
        let body = body_json(response).await;
        assert_eq!(
            body["error"]["reason"], "validation_failed",
            "query={query}"
        );
        assert!(
            body.get("statuses").is_none(),
            "a refused batch must not look like a partial answer"
        );
    }

    // 100 ids is the inclusive bound and is answered; 101 is refused whole.
    let hundred: Vec<String> = (0..100).map(|_| Uuid::now_v7().to_string()).collect();
    let (ok_status, ok_body) = batch_sla(&app, &token, &hundred).await;
    assert_eq!(ok_status, 200, "100 ids sit inside the bound");
    assert_eq!(ok_body["statuses"].as_array().unwrap().len(), 100);
    assert!(ok_body["statuses"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["status"].is_null()));

    let mut over: Vec<String> = hundred;
    over.push(Uuid::now_v7().to_string());
    let (over_status, over_body) = batch_sla(&app, &token, &over).await;
    assert_eq!(over_status, 422, "101 ids must be refused, not truncated");
    assert_eq!(over_body["error"]["reason"], "validation_failed");
    assert!(over_body.get("statuses").is_none());
}
