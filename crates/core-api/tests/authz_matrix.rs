//! The API authorization matrix.
//!
//! A hand-written table of actor × method × path × expected status, executed
//! against two real tenants in the test database. The matrix is the oracle: a
//! deny must leave no side effect, an allow must reach the handler (a validation
//! error proves the permission gate passed), and a foreign tenant's record must
//! read as absent rather than forbidden.
//!
//! Rows live in `tests/fixtures/authz_matrix.json`. `authz_coverage.rs` checks
//! that every module variant is exercised and every path exists in the pinned
//! OpenAPI document.
//!
//! The generic 403 path is NOT audited: `require_permission` returns the refusal
//! without writing an audit row. Only route-specific seams record refusals
//! (workflow nodes, connector inbound, plugin manifests). The matrix therefore
//! asserts no side effect, not an audit entry.
//!
//! A witness may name the actor that reads it and a body field to compare,
//! so a write against a FOREIGN tenant's record proves that record unchanged.
//! The portal rows use a second client inside the same org: both clients see
//! the board, and only their own ticket rows are readable.
#[path = "http_flows/common/mod.rs"]
mod common;

use axum::http::Method;
use common::{body_bytes, body_json, register_org, send, test_state};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use uuid::Uuid;

const PASSWORD: &str = "demo-password-123";

#[derive(Deserialize)]
struct MatrixFile {
    rows: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    actor: String,
    method: String,
    path: String,
    expect: u16,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    expect_no_side_effect: bool,
    #[serde(default)]
    witness: Option<Witness>,
}

#[derive(Clone, Deserialize)]
struct Witness {
    method: String,
    path: String,
    /// Actor key whose token reads the witness. Defaults to `owner`, the
    /// tenant the row runs as. A foreign-write row reads its witness as the
    /// OTHER tenant's owner, because that is the record an unguarded write
    /// would corrupt.
    #[serde(default)]
    actor: Option<String>,
    /// Compare this top-level body field instead of the collection length.
    /// A refused PATCH changes a field without changing how many rows exist,
    /// so the count witness cannot see it.
    #[serde(default)]
    field: Option<String>,
}

#[derive(Clone, Copy)]
struct Tenant {
    client: Uuid,
    board: Uuid,
    project: Uuid,
    ticket: Uuid,
    /// Records reserved for the foreign-write probe: a row that the probe
    /// might mutate on an unguarded build must not also carry another row's
    /// expectation.
    write_client: Uuid,
    write_project: Uuid,
    write_ticket: Uuid,
}

fn method_of(name: &str) -> Method {
    match name {
        "GET" => Method::GET,
        "POST" => Method::POST,
        "PATCH" => Method::PATCH,
        "PUT" => Method::PUT,
        "DELETE" => Method::DELETE,
        other => panic!("unsupported method in matrix: {other}"),
    }
}

async fn org_id(app: &axum::Router, token: &str) -> Uuid {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200, "me must succeed");
    let body = body_json(response).await;
    Uuid::parse_str(body["org_id"].as_str().expect("org id in me")).expect("org id uuid")
}

async fn invite(app: &axum::Router, owner: &str, email: &str, role: &str) -> String {
    let response = send(
        app,
        Method::POST,
        "/api/v1/org/users",
        Some(owner),
        Some(json!({
            "email": email,
            "display_name": email.split('@').next().unwrap_or("user"),
            "role": role,
            "timezone": "UTC",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "invite {role} must succeed");
    let body = body_json(response).await;
    let token = body["invite"]["setup_token"]
        .as_str()
        .expect("setup token")
        .to_string();
    let accept = send(
        app,
        Method::POST,
        "/api/v1/org/users/accept-invite",
        None,
        Some(json!({ "token": token, "password": PASSWORD, "timezone": "UTC" })),
    )
    .await;
    assert_eq!(
        accept.status(),
        200,
        "accept invite for {role} must succeed"
    );
    body_json(accept).await["access_token"]
        .as_str()
        .expect("access token")
        .to_string()
}

async fn create_client(app: &axum::Router, token: &str, name: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/clients",
        Some(token),
        Some(json!({ "name": name, "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(response.status(), 200, "client create must succeed");
    let body = body_json(response).await;
    Uuid::parse_str(body["id"].as_str().expect("client id")).expect("client uuid")
}

async fn create_project(app: &axum::Router, token: &str, name: &str, client: Uuid) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/projects",
        Some(token),
        Some(json!({
            "name": name,
            "client_id": client,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "project create must succeed");
    let body = body_json(response).await;
    Uuid::parse_str(body["id"].as_str().expect("project id")).expect("project uuid")
}

async fn first_board(app: &axum::Router, token: &str) -> Uuid {
    let response = send(app, Method::GET, "/api/v1/boards/nav", Some(token), None).await;
    assert_eq!(response.status(), 200, "board nav must succeed");
    let body = body_json(response).await;
    let board = body
        .as_array()
        .and_then(|boards| boards.first())
        .expect("registration seeds a default board");
    Uuid::parse_str(board["id"].as_str().expect("board id")).expect("board uuid")
}

async fn create_ticket(
    app: &axum::Router,
    token: &str,
    board: Uuid,
    client: Uuid,
    title: &str,
) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/tickets",
        Some(token),
        Some(json!({
            "board_id": board,
            "title": title,
            "priority": "p3",
            "client_id": client,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "ticket create must succeed");
    let body = body_json(response).await;
    Uuid::parse_str(body["id"].as_str().expect("ticket id")).expect("ticket uuid")
}

async fn seed_tenant(app: &axum::Router, token: &str, label: &str) -> Tenant {
    let client = create_client(app, token, &format!("Matrix {label} client")).await;
    let project = create_project(app, token, &format!("Matrix {label} project"), client).await;
    let board = first_board(app, token).await;
    let ticket = create_ticket(app, token, board, client, &format!("Matrix {label} ticket")).await;
    let write_client = create_client(app, token, &format!("Matrix {label} write client")).await;
    let write_project = create_project(
        app,
        token,
        &format!("Matrix {label} write project"),
        write_client,
    )
    .await;
    let write_ticket = create_ticket(
        app,
        token,
        board,
        write_client,
        &format!("Matrix {label} write ticket"),
    )
    .await;
    Tenant {
        client,
        board,
        project,
        ticket,
        write_client,
        write_project,
        write_ticket,
    }
}

/// Expose one board to one client, so a portal read has something to find.
/// Without this row the portal query refuses every ticket as unexposed, and a
/// cross-client probe would pass for the wrong reason.
async fn expose_board(app: &axum::Router, owner: &str, client: Uuid, board: Uuid) {
    let response = send(
        app,
        Method::PUT,
        &format!("/api/v1/clients/{client}/board-exposures"),
        Some(owner),
        Some(json!({
            "board_id": board,
            "exposed": true,
            "visible_status_ids": [],
        })),
    )
    .await;
    assert_eq!(
        response.status(),
        200,
        "board exposure for client {client} must succeed"
    );
}

async fn portal_token(app: &axum::Router, owner: &str, client: Uuid, email: &str) -> String {
    let created = send(
        app,
        Method::POST,
        &format!("/api/v1/clients/{client}/portal-users"),
        Some(owner),
        Some(json!({
            "email": email,
            "display_name": "Matrix Portal Contact",
            "password": PASSWORD,
            "role": "contact",
        })),
    )
    .await;
    assert_eq!(created.status(), 200, "portal user create must succeed");
    let login = send(
        app,
        Method::POST,
        "/api/v1/portal/login",
        None,
        Some(json!({ "email": email, "password": PASSWORD })),
    )
    .await;
    assert_eq!(login.status(), 200, "portal login must succeed");
    body_json(login).await["access_token"]
        .as_str()
        .expect("portal access token")
        .to_string()
}

/// Substitute `{own_client}`-style placeholders and a fresh `{uuid}`.
fn substitute(value: &Value, vars: &HashMap<&str, String>) -> Value {
    match value {
        Value::String(text) => {
            let mut out = text.clone();
            for (key, replacement) in vars {
                out = out.replace(&format!("{{{key}}}"), replacement);
            }
            out = out.replace("{uuid}", &Uuid::now_v7().to_string());
            Value::String(out)
        }
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| substitute(item, vars)).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), substitute(item, vars)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn collection_len(value: &Value) -> usize {
    if let Some(items) = value.as_array() {
        return items.len();
    }
    if let Some(map) = value.as_object() {
        for key in [
            "items", "rows", "data", "clients", "tickets", "projects", "invoices",
        ] {
            if let Some(items) = map.get(key).and_then(Value::as_array) {
                return items.len();
            }
        }
    }
    0
}

/// Read one dotted body field, or `Null` when any segment is missing.
fn field_value(body: &Value, field: &str) -> Value {
    field
        .split('.')
        .try_fold(body, |value, part| value.get(part))
        .cloned()
        .unwrap_or(Value::Null)
}

/// What a witness measures before and after the row: a body field when the
/// row names one, otherwise the collection length. Both are rendered to a
/// string so the two reads can be compared without a second type.
async fn witness_fingerprint(
    app: &axum::Router,
    witness: &Witness,
    actors: &HashMap<&str, Option<String>>,
) -> String {
    let actor = witness.actor.as_deref().unwrap_or("owner");
    let token = actors
        .get(actor)
        .unwrap_or_else(|| panic!("witness names unknown actor {actor}"))
        .as_deref();
    let response = send(app, method_of(&witness.method), &witness.path, token, None).await;
    assert_eq!(
        response.status(),
        200,
        "witness read must succeed: {}",
        witness.path
    );
    let body = body_json(response).await;
    match witness.field.as_deref() {
        Some(field) => field_value(&body, field).to_string(),
        None => collection_len(&body).to_string(),
    }
}

#[tokio::test]
async fn authorization_matrix() {
    let (_state, app) = test_state().await;

    let suffix = Uuid::now_v7().simple().to_string();
    let owner_a = register_org(&app, "Authz Matrix A", &format!("authz-a-{suffix}")).await
        ["access_token"]
        .as_str()
        .expect("owner A token")
        .to_string();
    let owner_b = register_org(&app, "Authz Matrix B", &format!("authz-b-{suffix}")).await
        ["access_token"]
        .as_str()
        .expect("owner B token")
        .to_string();
    let org_a = org_id(&app, &owner_a).await;
    let org_b = org_id(&app, &owner_b).await;
    assert_ne!(
        org_a, org_b,
        "the two registrations must be distinct tenants"
    );

    let tenant_a = seed_tenant(&app, &owner_a, "A").await;
    let tenant_b = seed_tenant(&app, &owner_b, "B").await;

    let mut actors: HashMap<&str, Option<String>> = HashMap::new();
    actors.insert("owner", Some(owner_a.clone()));
    // The second tenant's owner reads the foreign-write witnesses.
    actors.insert("owner_b", Some(owner_b.clone()));
    actors.insert("anonymous", None);
    for (actor, role) in [
        ("admin", "admin"),
        ("dispatcher", "dispatcher"),
        ("senior_tech", "senior_tech"),
        ("technician", "technician"),
        ("bookkeeper", "bookkeeper"),
        ("auditor", "auditor"),
        ("read_only", "read_only"),
    ] {
        let email = format!("matrix-{actor}-{suffix}@example.test");
        actors.insert(actor, Some(invite(&app, &owner_a, &email, role).await));
    }
    // A second client in the SAME org, with its own portal user and ticket.
    // The cross-client probe needs a ticket the other portal identity can
    // reach through a shared exposed board and still must not read.
    let other_client = create_client(&app, &owner_a, "Matrix A second portal client").await;
    let other_ticket = create_ticket(
        &app,
        &owner_a,
        tenant_a.board,
        other_client,
        "Matrix A second client ticket",
    )
    .await;
    // Both clients see the board; only their own ticket rows are readable.
    expose_board(&app, &owner_a, tenant_a.client, tenant_a.board).await;
    expose_board(&app, &owner_a, other_client, tenant_a.board).await;

    let portal_email = format!("matrix-portal-{suffix}@example.test");
    let portal = portal_token(&app, &owner_a, tenant_a.client, &portal_email).await;
    actors.insert("portal_contact", Some(portal));
    let portal_other_email = format!("matrix-portal-other-{suffix}@example.test");
    let portal_other = portal_token(&app, &owner_a, other_client, &portal_other_email).await;
    actors.insert("portal_other", Some(portal_other));

    let vars = HashMap::from([
        ("own_client", tenant_a.client.to_string()),
        ("own_project", tenant_a.project.to_string()),
        ("own_ticket", tenant_a.ticket.to_string()),
        ("own_board", tenant_a.board.to_string()),
        ("foreign_client", tenant_b.client.to_string()),
        ("foreign_project", tenant_b.project.to_string()),
        ("foreign_ticket", tenant_b.ticket.to_string()),
        ("foreign_write_client", tenant_b.write_client.to_string()),
        ("foreign_write_project", tenant_b.write_project.to_string()),
        ("foreign_write_ticket", tenant_b.write_ticket.to_string()),
        ("other_client", other_client.to_string()),
        ("other_ticket", other_ticket.to_string()),
        // The report surface is one route with a kind segment.
        ("kind", "client_margin".to_string()),
    ]);

    let matrix: MatrixFile =
        serde_json::from_str(include_str!("fixtures/authz_matrix.json")).expect("matrix parses");
    let mut failures = Vec::new();

    for row in matrix.rows {
        let path = substitute(&Value::String(row.path.clone()), &vars)
            .as_str()
            .expect("path")
            .to_string();
        let body = row.body.as_ref().map(|body| substitute(body, &vars));
        let bearer = actors
            .get(row.actor.as_str())
            .unwrap_or_else(|| panic!("matrix names unknown actor {}", row.actor));
        let method = method_of(&row.method);

        // Witnesses are DB side-effect probes, not authorization checks: a
        // witness defaults to the tenant owner even when the row's actor
        // cannot read the collection at all (a bookkeeper cannot list tickets,
        // and should not). A foreign-write witness names the other tenant, and
        // its path carries the same placeholders as the row.
        let witness = row.witness.as_ref().map(|witness| Witness {
            method: witness.method.clone(),
            path: substitute(&Value::String(witness.path.clone()), &vars)
                .as_str()
                .expect("witness path")
                .to_string(),
            actor: witness.actor.clone(),
            field: witness.field.clone(),
        });
        let before = match (&witness, row.expect_no_side_effect) {
            (Some(witness), true) => Some(witness_fingerprint(&app, witness, &actors).await),
            _ => None,
        };

        let response = send(&app, method.clone(), &path, bearer.as_deref(), body).await;
        let status = response.status().as_u16();
        let text = String::from_utf8_lossy(&body_bytes(response).await).to_string();

        if status != row.expect {
            failures.push(format!(
                "{} {} {} -> {} (expected {}): {}",
                row.actor,
                method,
                path,
                status,
                row.expect,
                text.chars().take(240).collect::<String>()
            ));
            continue;
        }

        if let (Some(witness), Some(before)) = (&witness, before) {
            let after = witness_fingerprint(&app, witness, &actors).await;
            if after != before {
                failures.push(format!(
                    "{} {} {} was refused but changed the witness ({} -> {} on {})",
                    row.actor, method, path, before, after, witness.path
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "authorization matrix failures ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
