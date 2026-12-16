//! The ledger's views are server filters, driven through the REAL core-api
//! router against a real Postgres.
//!
//! Purpose: prove that `assignee_id`, `unassigned` and `archived_only` narrow
//! the request, and that `x-total-count` answers the view. The adversarial
//! distribution is the defect this closes — the first org-wide page belongs to
//! nobody the caller owns, so a client that fetched that page and filtered it
//! in the browser showed an empty "My queue" while the caller had fifty open
//! tickets.
//!
//! Non-purpose: the shape of the two SQL predicates (the core-db unit tests
//! assert those fragments) and the page's render guard (its vitest suite
//! asserts the query each view sends).

use crate::common::{body_json, register_org, send, test_state};
use axum::http::Method;
use axum::Router;
use serde_json::{json, Value};
use uuid::Uuid;

async fn an_org(app: &Router) -> String {
    let slug = format!("ledger-views-{}", Uuid::now_v7().simple());
    register_org(app, "Ledger Views Co", &slug).await["access_token"]
        .as_str()
        .expect("access token")
        .to_string()
}

async fn me(app: &Router, token: &str) -> String {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200);
    body_json(response).await["user_id"]
        .as_str()
        .expect("user id")
        .to_string()
}

/// The seeded default board and its first status, which every ticket needs.
async fn board_and_status(app: &Router, token: &str) -> (String, String) {
    let response = send(app, Method::GET, "/api/v1/boards", Some(token), None).await;
    assert_eq!(response.status(), 200);
    let boards = body_json(response).await;
    let board_id = boards
        .as_array()
        .and_then(|b| b.first())
        .and_then(|b| b["id"].as_str())
        .expect("a seeded default board")
        .to_string();

    let response = send(
        app,
        Method::GET,
        &format!("/api/v1/boards/{board_id}/statuses"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let statuses = body_json(response).await;
    let status_id = statuses
        .as_array()
        .and_then(|s| s.first())
        .and_then(|s| s["id"].as_str())
        .expect("the board has a status")
        .to_string();
    (board_id, status_id)
}

async fn create_ticket(
    app: &Router,
    token: &str,
    board_id: &str,
    status_id: &str,
    title: &str,
    priority: &str,
    assignee_id: Option<&str>,
) -> String {
    let response = send(
        app,
        Method::POST,
        "/api/v1/tickets",
        Some(token),
        Some(json!({
            "board_id": board_id,
            "status_id": status_id,
            "title": title,
            "priority": priority,
            "assignee_id": assignee_id,
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "ticket create must succeed");
    body_json(response).await["id"]
        .as_str()
        .expect("ticket id")
        .to_string()
}

async fn archive(app: &Router, token: &str, id: &str) {
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/tickets/{id}/archive"),
        Some(token),
        Some(json!({ "archived": true })),
    )
    .await;
    assert_eq!(response.status(), 200, "archive must succeed");
}

/// GET a ledger page: status, the `x-total-count` the footer reads, and rows.
async fn ledger(app: &Router, token: &str, query: &str) -> (u16, Option<u64>, Value) {
    let response = send(
        app,
        Method::GET,
        &format!("/api/v1/tickets?{query}"),
        Some(token),
        None,
    )
    .await;
    let status = response.status().as_u16();
    let total = response
        .headers()
        .get("x-total-count")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok());
    (status, total, body_json(response).await)
}

fn rows(body: &Value) -> &Vec<Value> {
    body.as_array().expect("the list is a plain array")
}

fn assignees(body: &Value) -> Vec<Option<&str>> {
    rows(body)
        .iter()
        .map(|row| row["assignee_id"].as_str())
        .collect()
}

#[tokio::test]
async fn a_ledger_view_narrows_the_request_and_the_total() {
    let (_state, app) = test_state().await;
    let token = an_org(&app).await;
    let user_id = me(&app, &token).await;
    let (board_id, status_id) = board_and_status(&app, &token).await;

    // The adversarial distribution: the fifty rows that sort FIRST org-wide
    // belong to nobody, and the caller's fifty are behind them.
    for n in 0..50 {
        create_ticket(
            &app,
            &token,
            &board_id,
            &status_id,
            &format!("Queue {n}"),
            "p1",
            None,
        )
        .await;
    }
    let mut mine = Vec::new();
    for n in 0..50 {
        mine.push(
            create_ticket(
                &app,
                &token,
                &board_id,
                &status_id,
                &format!("Owned {n}"),
                "p3",
                Some(&user_id),
            )
            .await,
        );
    }
    // Two of the caller's rows move to the archive half.
    archive(&app, &token, &mine[0]).await;
    archive(&app, &token, &mine[1]).await;

    // The all-rows page really is somebody else's work: a client that filtered
    // this page in the browser would show an empty "My queue".
    let (status, total, body) = ledger(&app, &token, "limit=50").await;
    assert_eq!(status, 200);
    assert_eq!(total, Some(98), "50 guarded rows + 48 live owned rows");
    assert_eq!(rows(&body).len(), 50);
    assert!(
        assignees(&body).iter().all(|a| a.is_none()),
        "the first org-wide page belongs to nobody, which is the defect"
    );

    // "My queue" asks the server for the caller's rows, so the page is the
    // caller's page — full, with the archived pair excluded.
    let (status, total, body) =
        ledger(&app, &token, &format!("limit=50&assignee_id={user_id}")).await;
    assert_eq!(status, 200);
    assert_eq!(total, Some(48));
    assert_eq!(rows(&body).len(), 48, "one page fills the view");
    assert!(
        assignees(&body)
            .iter()
            .all(|a| *a == Some(user_id.as_str())),
        "every row is the caller's"
    );
    assert!(
        rows(&body).iter().all(|r| r["archived_at"].is_null()),
        "the archive half stays out of the live view"
    );

    // The queue view is its own predicate.
    let (status, total, body) = ledger(&app, &token, "limit=50&unassigned=true").await;
    assert_eq!(status, 200);
    assert_eq!(total, Some(50));
    assert_eq!(rows(&body).len(), 50);
    assert!(assignees(&body).iter().all(|a| a.is_none()));

    // The archive view is the other half, and nothing live leaks into it.
    let (status, total, body) = ledger(&app, &token, "limit=50&archived_only=true").await;
    assert_eq!(status, 200);
    assert_eq!(total, Some(2));
    assert_eq!(rows(&body).len(), 2);
    assert!(rows(&body).iter().all(|r| !r["archived_at"].is_null()));

    // Two opposite ends of one axis are a client mistake, not a preference.
    let (status, _total, body) = ledger(
        &app,
        &token,
        &format!("limit=50&assignee_id={user_id}&unassigned=true"),
    )
    .await;
    assert_eq!(status, 400, "the pair is refused");
    assert_eq!(body["error"]["reason"], "validation_failed");
}
