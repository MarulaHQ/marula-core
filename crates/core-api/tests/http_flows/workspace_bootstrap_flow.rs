//! Workspace bootstrap (`GET /api/workspace/bootstrap`) through the real
//! core-api router against Postgres.
//!
//! Purpose: the shell's first load is one conditional read model. The
//! contract worth pinning:
//!
//!   * the 200 carries the principal, org, settings, board nav, bounded
//!     staff/client directories, counters and working timer, and NO custom
//!     fields;
//!   * the response states a weak `ETag` plus `Cache-Control` and `Vary`, and
//!     a matching `If-None-Match` answers a bodyless 304 that repeats them;
//!   * a mutation (profile patch or an outbox-emitting ticket create) moves
//!     the org revision so an old validator gets a full 200 with the new
//!     version, never a stale 304;
//!   * the client directory is bounded, paginated past the page with
//!     `next_offset`, and honors the restricted-client rule; the staff
//!     directory is capped and names-only.
//!
//! Non-purpose: web client caching (`workspace-bootstrap.ts` unit tests) and
//! the SQL helpers in `core-db/src/workspace.rs` in isolation.

use crate::common::{
    body_bytes, body_json, header, register_org_token, send, test_state as boot_state,
};
use axum::Router;
use core_api::state::AppState;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

async fn get_bootstrap(
    app: &Router,
    uri: &str,
    bearer: &str,
    if_none_match: Option<&str>,
) -> axum::response::Response {
    let mut builder = axum::http::Request::builder()
        .method(axum::http::Method::GET)
        .uri(uri)
        .header("authorization", format!("Bearer {bearer}"));
    if let Some(tag) = if_none_match {
        builder = builder.header("if-none-match", tag);
    }
    let request = builder.body(axum::body::Body::empty()).unwrap();
    app.clone().oneshot(request).await.unwrap()
}

async fn me(app: &Router, token: &str) -> Value {
    body_json(send(app, axum::http::Method::GET, "/api/me", Some(token), None).await).await
}

fn assert_bootstrap_headers(response: &axum::response::Response) -> String {
    let etag = header(response, "etag").expect("bootstrap carries an ETag");
    assert!(etag.starts_with("W/\""), "validator is weak: {etag}");
    assert_eq!(
        header(response, "cache-control").as_deref(),
        Some("private, no-cache")
    );
    let vary = header(response, "vary").unwrap_or_default().to_lowercase();
    assert!(
        vary.contains("authorization"),
        "the snapshot is caller-scoped: {vary}"
    );
    assert!(
        vary.contains("accept-encoding"),
        "the compressible 200 varies on encoding: {vary}"
    );
    etag
}

/// Seeds a technician who is not an admin, so client visibility comes from
/// the restricted-client rule.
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
async fn bootstrap_returns_the_shell_snapshot_with_a_conditional_etag() {
    let (_state, app) = boot_state().await;
    let slug = format!("bootstrap-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Bootstrap Co", &slug).await;
    let principal = me(&app, &token).await;
    let user_id = principal["user_id"].clone();
    let org_id = principal["org_id"].clone();

    let first = get_bootstrap(&app, "/api/workspace/bootstrap", &token, None).await;
    assert_eq!(first.status(), 200);
    let etag = assert_bootstrap_headers(&first);
    let body = body_json(first).await;

    assert!(body["version"].as_i64().unwrap_or(-1) >= 0);
    assert_eq!(body["principal"]["user_id"], user_id);
    assert_eq!(body["principal"]["org_id"], org_id);
    assert_eq!(body["principal"]["email"], principal["email"]);
    assert_eq!(body["principal"]["subject"], "user");
    assert!(body["principal"]["roles"]
        .as_array()
        .expect("roles")
        .iter()
        .any(|r| r == "owner"));
    assert_eq!(body["org"]["id"], org_id);
    assert_eq!(body["org"]["name"], "Bootstrap Co");
    assert_eq!(body["brand"]["name"], "Bootstrap Co");
    assert!(body["org_settings"].is_array());
    assert!(body["user_settings"].is_array());
    assert!(
        !body["boards"].as_array().expect("boards").is_empty(),
        "board nav rides the snapshot"
    );
    assert!(body["board_groups"].is_array());
    assert_eq!(body["staff"]["truncated"], false);
    let staff = body["staff"]["items"].as_array().expect("staff items");
    assert!(staff
        .iter()
        .any(|u| u["id"] == user_id && u["display_name"] == "Owner"));
    assert_eq!(body["clients"]["limit"], 200);
    assert_eq!(body["clients"]["offset"], 0);
    assert!(body["clients"]["next_offset"].is_null());
    assert_eq!(body["counters"]["open_tickets"], 0);
    assert_eq!(body["counters"]["unread_notifications"], 0);
    assert!(body["working_timer"].is_array());
    assert!(
        body.get("custom_fields").is_none(),
        "custom fields belong to the page read, not the shell"
    );

    let second = get_bootstrap(
        &app,
        "/api/workspace/bootstrap",
        &token,
        Some(etag.as_str()),
    )
    .await;
    assert_eq!(second.status(), 304);
    let echoed = assert_bootstrap_headers(&second);
    assert_eq!(echoed, etag, "the 304 echoes the matching validator");
    assert!(
        body_bytes(second).await.is_empty(),
        "304 Not Modified carries no body"
    );
}

#[tokio::test]
async fn bootstrap_requires_a_bearer() {
    let (_state, app) = boot_state().await;
    let response = send(
        &app,
        axum::http::Method::GET,
        "/api/workspace/bootstrap",
        None,
        None,
    )
    .await;
    assert_eq!(response.status(), 401);
    let body = body_json(response).await;
    assert!(body["error"]["reason"].is_string());
    assert!(body.get("principal").is_none(), "no snapshot leaks on 401");
}

#[tokio::test]
async fn bootstrap_revision_moves_on_profile_patch_and_ticket_create() {
    let (_state, app) = boot_state().await;
    let slug = format!("bootstrap-bump-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Bump Co", &slug).await;

    let first = get_bootstrap(&app, "/api/workspace/bootstrap", &token, None).await;
    assert_eq!(first.status(), 200);
    let etag_one = header(&first, "etag").expect("etag");
    let first_body = body_json(first).await;
    let version_one = first_body["version"].as_i64().expect("version");

    // PATCH /users/me writes name/timezone but emits no outbox event; the
    // route bumps the revision explicitly.
    let patched = send(
        &app,
        axum::http::Method::PATCH,
        "/api/users/me",
        Some(&token),
        Some(json!({ "display_name": "Renamed Owner" })),
    )
    .await;
    assert_eq!(patched.status(), 200);

    let stale = get_bootstrap(
        &app,
        "/api/workspace/bootstrap",
        &token,
        Some(etag_one.as_str()),
    )
    .await;
    assert_eq!(stale.status(), 200, "a stale validator must not revalidate");
    let etag_two = header(&stale, "etag").expect("new etag");
    assert_ne!(etag_two, etag_one, "the revision moved");
    let second_body = body_json(stale).await;
    let version_two = second_body["version"].as_i64().expect("version");
    assert!(version_two > version_one);
    assert_eq!(second_body["principal"]["display_name"], "Renamed Owner");

    // An outbox-emitting mutation (ticket create) moves the revision through
    // the trigger as well.
    let board_id = second_body["boards"][0]["id"]
        .as_str()
        .expect("default board id")
        .to_string();
    let created = send(
        &app,
        axum::http::Method::POST,
        "/api/tickets",
        Some(&token),
        Some(json!({
            "board_id": board_id,
            "title": "Count me in the badge",
            "priority": "p2",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(created.status(), 200);

    let third = get_bootstrap(
        &app,
        "/api/workspace/bootstrap",
        &token,
        Some(etag_two.as_str()),
    )
    .await;
    assert_eq!(third.status(), 200, "ticket create moves the snapshot");
    let etag_three = header(&third, "etag").expect("new etag");
    assert_ne!(etag_three, etag_two);
    let cursor_header = header(&third, "x-events-cursor");
    let third_body = body_json(third).await;
    assert!(third_body["version"].as_i64().unwrap() > version_two);
    assert_eq!(third_body["counters"]["open_tickets"], 1);
    let cursor = cursor_header.expect("bootstrap carries the outbox resume cursor");
    Uuid::parse_str(&cursor).expect("the events cursor is the outbox row id");

    let revalidated = get_bootstrap(
        &app,
        "/api/workspace/bootstrap",
        &token,
        Some(etag_three.as_str()),
    )
    .await;
    assert_eq!(revalidated.status(), 304);
}

#[tokio::test]
async fn bootstrap_pages_and_bounds_the_client_directory() {
    let (state, app) = boot_state().await;
    let slug = format!("bootstrap-clients-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Clients Co", &slug).await;
    let org_id: Uuid =
        serde_json::from_value(me(&app, &token).await["org_id"].clone()).expect("org id");
    for name in ["Alpha", "Beta", "Gamma"] {
        let client_id = Uuid::now_v7();
        sqlx::query!(
            "INSERT INTO clients (id, org_id, name) VALUES ($1, $2, $3)",
            client_id,
            org_id,
            name
        )
        .execute(&state.pool)
        .await
        .expect("client");
    }

    let page_one = body_json(
        get_bootstrap(
            &app,
            "/api/workspace/bootstrap?clients_limit=2",
            &token,
            None,
        )
        .await,
    )
    .await;
    let clients_one = &page_one["clients"];
    assert_eq!(clients_one["limit"], 2);
    assert_eq!(clients_one["offset"], 0);
    let names: Vec<&str> = clients_one["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["Alpha", "Beta"]);
    assert_eq!(clients_one["next_offset"], 2);

    let page_two = body_json(
        get_bootstrap(
            &app,
            "/api/workspace/bootstrap?clients_limit=2&clients_offset=2",
            &token,
            None,
        )
        .await,
    )
    .await;
    let clients_two = &page_two["clients"];
    assert_eq!(clients_two["offset"], 2);
    let names: Vec<&str> = clients_two["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["Gamma"]);
    assert!(clients_two["next_offset"].is_null(), "no page past the end");

    // Over-ceiling asks are clamped, not honored, and zero becomes one.
    let clamped = body_json(
        get_bootstrap(
            &app,
            "/api/workspace/bootstrap?clients_limit=500",
            &token,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(clamped["clients"]["limit"], 200);
    assert_eq!(clamped["clients"]["items"].as_array().unwrap().len(), 3);
    assert!(clamped["clients"]["next_offset"].is_null());

    let zero = body_json(
        get_bootstrap(
            &app,
            "/api/workspace/bootstrap?clients_limit=0",
            &token,
            None,
        )
        .await,
    )
    .await;
    assert_eq!(zero["clients"]["limit"], 1);
    assert_eq!(zero["clients"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(zero["clients"]["next_offset"], 1);
}

#[tokio::test]
async fn bootstrap_client_directory_hides_restricted_clients_from_non_admins() {
    let (state, app) = boot_state().await;
    let slug = format!("bootstrap-visibility-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Visibility Co", &slug).await;
    let owner = me(&app, &token).await;
    let owner_id: Uuid = serde_json::from_value(owner["user_id"].clone()).expect("owner id");
    let org_id: Uuid = serde_json::from_value(owner["org_id"].clone()).expect("org id");
    let tech = technician_token(&state, &app, org_id, &slug).await;

    let open_client = Uuid::now_v7();
    let restricted_client = Uuid::now_v7();
    sqlx::query!(
        "INSERT INTO clients (id, org_id, name, restricted_to) VALUES ($1, $2, $3, '[]'::jsonb)",
        open_client,
        org_id,
        "Open Co"
    )
    .execute(&state.pool)
    .await
    .expect("open client");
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

    let tech_body =
        body_json(get_bootstrap(&app, "/api/workspace/bootstrap", &tech, None).await).await;
    assert_eq!(
        tech_body["staff"]["items"]
            .as_array()
            .expect("staff items")
            .len(),
        0,
        "a non-manager must not receive the manager-gated staff directory"
    );
    assert_eq!(tech_body["staff"]["truncated"], false);
    let tech_clients = tech_body["clients"]["items"].as_array().expect("clients");
    assert!(
        tech_clients.iter().any(|c| c["id"] == json!(open_client)),
        "open client is visible to a technician"
    );
    assert!(
        !tech_clients
            .iter()
            .any(|c| c["id"] == json!(restricted_client)),
        "restricted client must not appear in a non-admin's directory"
    );

    let owner_body =
        body_json(get_bootstrap(&app, "/api/workspace/bootstrap", &token, None).await).await;
    let owner_clients = owner_body["clients"]["items"].as_array().expect("clients");
    assert!(owner_clients
        .iter()
        .any(|c| c["id"] == json!(restricted_client)));
}

#[tokio::test]
async fn bootstrap_revision_moves_on_invite_acceptance() {
    let (_state, app) = boot_state().await;
    let slug = format!("bootstrap-invite-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Invite Bump Co", &slug).await;

    let email = format!("newstaff-{}@invite.test", Uuid::now_v7().simple());
    let invited = send(
        &app,
        axum::http::Method::POST,
        "/api/org/users",
        Some(&token),
        Some(json!({
            "email": email,
            "display_name": "New Staff",
            "role": "technician",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(invited.status(), 200, "invite must succeed");
    let invited_body = body_json(invited).await;
    let setup_token = invited_body["invite"]["setup_token"]
        .as_str()
        .expect("setup token")
        .to_string();

    // Capture the validator AFTER the invite: creating the invitation emits
    // USER_INVITED and already moves the revision, so only a validator taken
    // right before acceptance proves the acceptance path bumps it.
    let before_accept = get_bootstrap(&app, "/api/workspace/bootstrap", &token, None).await;
    assert_eq!(before_accept.status(), 200);
    let etag_one = header(&before_accept, "etag").expect("etag");
    let before_body = body_json(before_accept).await;
    assert!(
        !before_body["staff"]["items"]
            .as_array()
            .expect("staff items")
            .iter()
            .any(|u| u["display_name"] == "New Staff"),
        "the invited user is inactive before acceptance"
    );

    let accepted = send(
        &app,
        axum::http::Method::POST,
        "/api/org/users/accept-invite",
        None,
        Some(json!({ "token": setup_token, "password": "another-correct-horse" })),
    )
    .await;
    assert_eq!(accepted.status(), 200, "acceptance must succeed");

    // Invite acceptance commits no outbox event; the explicit revision bump
    // must still make a cached snapshot revalidate.
    let refreshed = get_bootstrap(
        &app,
        "/api/workspace/bootstrap",
        &token,
        Some(etag_one.as_str()),
    )
    .await;
    assert_eq!(
        refreshed.status(),
        200,
        "activating a member must invalidate the cached staff list"
    );
    let etag_two = header(&refreshed, "etag").expect("etag");
    assert_ne!(etag_two, etag_one);
    let body = body_json(refreshed).await;
    let staff = body["staff"]["items"].as_array().expect("staff items");
    assert!(
        staff.iter().any(|u| u["display_name"] == "New Staff"),
        "the newly active member appears in the refreshed staff directory"
    );
}

#[tokio::test]
async fn bootstrap_revision_moves_on_a_notification_write_without_an_outbox_event() {
    let (state, app) = boot_state().await;
    let slug = format!("bootstrap-notify-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Notify Bump Co", &slug).await;
    let principal = me(&app, &token).await;
    let user_id: Uuid = serde_json::from_value(principal["user_id"].clone()).expect("user id");
    let org_id: Uuid = serde_json::from_value(principal["org_id"].clone()).expect("org id");

    let first = get_bootstrap(&app, "/api/workspace/bootstrap", &token, None).await;
    assert_eq!(first.status(), 200);
    let etag_one = header(&first, "etag").expect("etag");
    let first_body = body_json(first).await;
    let version_one = first_body["version"].as_i64().expect("version");

    // deliver_report and retention write notifications without an outbox
    // insert; the notification trigger must still advance the revision.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org_and_user(&mut tx, org_id, user_id)
        .await
        .expect("scope tx");
    let notification_id = Uuid::now_v7();
    core_db::notifications::insert(
        &mut *tx,
        notification_id,
        org_id,
        user_id,
        "ticket_update",
        None,
        "Direct notice",
        Some("Body"),
    )
    .await
    .expect("notification insert");
    tx.commit().await.expect("commit");

    let stale = get_bootstrap(
        &app,
        "/api/workspace/bootstrap",
        &token,
        Some(etag_one.as_str()),
    )
    .await;
    assert_eq!(
        stale.status(),
        200,
        "a notification write must invalidate the cached unread count"
    );
    assert_ne!(header(&stale, "etag").expect("new etag"), etag_one);
    let body = body_json(stale).await;
    assert!(body["version"].as_i64().unwrap() > version_one);
    assert_eq!(body["counters"]["unread_notifications"], 1);
}

#[tokio::test]
async fn bootstrap_staff_directory_is_bounded_names_only() {
    let (state, app) = boot_state().await;
    let slug = format!("bootstrap-staff-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Staff Co", &slug).await;
    let org_id: Uuid =
        serde_json::from_value(me(&app, &token).await["org_id"].clone()).expect("org id");

    sqlx::query!(
        r#"INSERT INTO users (id, org_id, email, display_name, password_hash, timezone)
           SELECT gen_random_uuid(), $1, 'bulk-' || g || '@staff.test',
                  'Staff ' || lpad(g::text, 3, '0'), 'x', 'UTC'
           FROM generate_series(1, 200) g"#,
        org_id
    )
    .execute(&state.pool)
    .await
    .expect("bulk staff");

    let body = body_json(get_bootstrap(&app, "/api/workspace/bootstrap", &token, None).await).await;
    let staff = &body["staff"];
    assert_eq!(staff["truncated"], true, "201 active staff trips the cap");
    let items = staff["items"].as_array().expect("items");
    assert_eq!(
        items.len(),
        200,
        "the directory stops at the documented cap"
    );
    for item in items {
        let object = item.as_object().expect("staff object");
        assert_eq!(object.len(), 2, "name-only projection: {object:?}");
        assert!(object.contains_key("id"));
        assert!(object.contains_key("display_name"));
        assert!(!object.contains_key("email"));
    }
}
