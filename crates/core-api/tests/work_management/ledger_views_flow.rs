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

use crate::common::{body_json, connect, register_org, send, test_state};
use axum::http::Method;
use axum::Router;
use serde_json::{json, Value};
use uuid::Uuid;

/// Invites one member with a preset role and redeems the invite.
async fn invite_with_role(app: &Router, owner: &str, role: &str) -> String {
    let email = format!("{role}-{}@test.local", Uuid::now_v7().simple());
    let invite = body_json(
        send(
            app,
            Method::POST,
            "/api/org/users",
            Some(owner),
            Some(json!({
                "email": email,
                "display_name": role,
                "role": role,
            })),
        )
        .await,
    )
    .await;
    let setup_token = invite["invite"]["setup_token"]
        .as_str()
        .expect("setup token")
        .to_string();
    let accept = send(
        app,
        Method::POST,
        "/api/org/users/accept-invite",
        None,
        Some(json!({ "token": setup_token, "password": "another-correct-horse" })),
    )
    .await;
    assert_eq!(
        accept.status().as_u16(),
        200,
        "redemption must succeed: {role}"
    );
    body_json(accept).await["access_token"]
        .as_str()
        .expect("access token")
        .to_string()
}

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

async fn org_of(app: &Router, token: &str) -> String {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200);
    body_json(response).await["org_id"]
        .as_str()
        .expect("org id")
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
    assert_eq!(status, 422, "the pair is refused");
    assert_eq!(body["error"]["reason"], "validation_failed");
}

#[tokio::test]
async fn an_empty_ledger_page_answers_zero_with_no_cap_marker() {
    let (_state, app) = test_state().await;
    let token = an_org(&app).await;
    let empty_board = Uuid::now_v7();
    for projection in ["", "&fields=summary"] {
        let (status, total, capped, body) = ledger_headers(
            &app,
            &token,
            &format!("limit=50&board_id={empty_board}{projection}"),
        )
        .await;
        assert_eq!(status, 200, "projection {projection}");
        assert_eq!(total.as_deref(), Some("0"));
        assert_eq!(capped, None);
        assert!(rows(&body).is_empty(), "projection {projection}");
    }
}

/// GET a ledger page returning the pagination headers verbatim.
async fn ledger_headers(
    app: &Router,
    token: &str,
    query: &str,
) -> (u16, Option<String>, Option<String>, Value) {
    let response = send(
        app,
        Method::GET,
        &format!("/api/v1/tickets?{query}"),
        Some(token),
        None,
    )
    .await;
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let status = response.status().as_u16();
    let total = header("x-total-count");
    let capped = header("x-total-capped");
    (status, total, capped, body_json(response).await)
}

#[tokio::test]
async fn a_total_past_the_cap_is_bounded_unless_exact_is_requested() {
    let (_state, app) = test_state().await;
    let token = an_org(&app).await;
    let (board_id, status_id) = board_and_status(&app, &token).await;
    let seed = create_ticket(&app, &token, &board_id, &status_id, "Seed", "p3", None).await;

    let pool = connect(
        &std::env::var("MARULA_TEST_DATABASE_URL")
            .or_else(|_| std::env::var("DATABASE_URL"))
            .expect("test database url"),
    )
    .await
    .expect("connect");
    let org_id: Uuid = org_of(&app, &token).await.parse().expect("org id");
    let _ = seed;
    sqlx::query!(
        "INSERT INTO tickets (id, org_id, number, board_id, status_id, title, priority, category) \
         SELECT gen_random_uuid(), $1, 'CAP-' || g, $2::uuid, $3::uuid, 'Capped ' || g, 'p3', 'open' \
         FROM generate_series(1, 1005) g",
        org_id,
        Uuid::parse_str(&board_id).expect("board id"),
        Uuid::parse_str(&status_id).expect("status id")
    )
    .execute(&pool)
    .await
    .expect("seed capped rows");

    // The default count stops at the cap and says so.
    let (status, total, capped, body) = ledger_headers(&app, &token, "limit=50").await;
    assert_eq!(status, 200);
    assert_eq!(total.as_deref(), Some("1000"));
    assert_eq!(capped.as_deref(), Some("true"));
    assert_eq!(rows(&body).len(), 50);

    // An exact count pays for the whole predicate and drops the cap marker.
    let (status, total, capped, _body) =
        ledger_headers(&app, &token, "limit=50&exact_total=1").await;
    assert_eq!(status, 200);
    assert_eq!(total.as_deref(), Some("1006"));
    assert_eq!(capped, None);
}

#[tokio::test]
async fn the_summary_projection_omits_body_and_embeds_the_names() {
    let (_state, app) = test_state().await;
    let token = an_org(&app).await;
    let me_response = send(&app, Method::GET, "/api/v1/me", Some(&token), None).await;
    assert_eq!(me_response.status(), 200);
    let me_body = body_json(me_response).await;
    let user_id = me_body["user_id"].as_str().unwrap().to_string();
    let display_name = me_body["display_name"].as_str().unwrap().to_string();
    let (board_id, status_id) = board_and_status(&app, &token).await;

    let client = body_json(
        send(
            &app,
            Method::POST,
            "/api/v1/clients",
            Some(&token),
            Some(json!({ "name": "Summary Client" })),
        )
        .await,
    )
    .await;
    let client_id = client["id"].as_str().expect("client id").to_string();

    let def = body_json(
        send(
            &app,
            Method::POST,
            &format!("/api/v1/boards/{board_id}/fields"),
            Some(&token),
            Some(json!({ "name": "Tier", "kind": "text" })),
        )
        .await,
    )
    .await;
    let field_id = def["id"].as_str().expect("field def id").to_string();

    let created = body_json(
        send(
            &app,
            Method::POST,
            "/api/v1/tickets",
            Some(&token),
            Some(json!({
                "board_id": board_id,
                "status_id": status_id,
                "title": "Summary row",
                "body": "a long inbound mail thread the ledger never renders",
                "priority": "p2",
                "client_id": client_id,
                "assignee_id": user_id,
                "custom_fields": [{ "field_id": field_id, "value": "Gold" }],
            })),
        )
        .await,
    )
    .await;
    assert_eq!(created["title"], "Summary row");

    // Summary: no body, embedded names, and no custom_field values unless
    // asked for.
    let (status, total, body) = ledger(
        &app,
        &token,
        &format!("limit=50&assignee_id={user_id}&fields=summary"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(total, Some(1));
    let page_rows = rows(&body);
    assert_eq!(page_rows.len(), 1);
    let row = &page_rows[0];
    assert!(row.get("body").is_none(), "summary must not ship body");
    assert!(
        row.get("custom_fields").is_none(),
        "custom-field values are opt-in on summary"
    );
    assert_eq!(row["client_name"], "Summary Client");
    assert_eq!(row["assignee_name"], display_name);

    // `include=fields` restores the custom-field values on the projection.
    let (status, _total, body) = ledger(
        &app,
        &token,
        &format!("limit=50&assignee_id={user_id}&fields=summary&include=fields"),
    )
    .await;
    assert_eq!(status, 200);
    let row = &rows(&body)[0];
    assert!(row.get("body").is_none());
    let fields = row["custom_fields"]
        .as_array()
        .expect("custom fields array");
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0]["name"], "Tier");

    // Default list remains the full detail entity: body and values present.
    let (status, _total, body) =
        ledger(&app, &token, &format!("limit=50&assignee_id={user_id}")).await;
    assert_eq!(status, 200);
    let row = &rows(&body)[0];
    assert_eq!(
        row["body"],
        "a long inbound mail thread the ledger never renders"
    );
    assert_eq!(row["custom_fields"].as_array().map(Vec::len), Some(1));

    // Unknown projection or include members are typed errors, not silent
    // fallbacks to the full payload.
    for query in [
        "limit=50&fields=compact",
        "limit=50&fields=summary&include=secrets",
    ] {
        let (status, _total, body) = ledger(&app, &token, query).await;
        assert_eq!(status, 422, "query {query} must be refused");
        assert_eq!(body["error"]["reason"], "validation_failed");
    }
}

#[tokio::test]
async fn summary_names_stay_behind_the_directory_gates() {
    let (_state, app) = test_state().await;
    let token = an_org(&app).await;
    let owner_id = me(&app, &token).await;
    let (board_id, status_id) = board_and_status(&app, &token).await;
    let client = body_json(
        send(
            &app,
            Method::POST,
            "/api/v1/clients",
            Some(&token),
            Some(json!({ "name": "Gated Client" })),
        )
        .await,
    )
    .await;
    let client_id = client["id"].as_str().expect("client id").to_string();
    let created = body_json(
        send(
            &app,
            Method::POST,
            "/api/v1/tickets",
            Some(&token),
            Some(json!({
                "board_id": board_id,
                "status_id": status_id,
                "title": "Gated names",
                "priority": "p3",
                "client_id": client_id,
                "assignee_id": owner_id,
            })),
        )
        .await,
    )
    .await;
    assert_eq!(created["title"], "Gated names");

    // A technician holds Clients:View (so the client label is part of the
    // ticket read) but is not manager+ (so the staff directory, and therefore
    // the assignee display name, stays hidden).
    let tech = invite_with_role(&app, &token, "technician").await;
    let (status, _total, body) = ledger(&app, &tech, "limit=50&fields=summary").await;
    assert_eq!(status, 200);
    let row = &rows(&body)[0];
    assert_eq!(row["client_name"], "Gated Client");
    assert!(
        row["assignee_name"].is_null(),
        "non-manager must not receive the staff directory label: {row}"
    );
    assert_eq!(row["assignee_id"], owner_id);
}
