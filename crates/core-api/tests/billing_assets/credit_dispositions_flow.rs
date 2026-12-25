//! Physical credit-note dispositions (issue #508): a credit on a stock
//! consumption acts exactly once on the unit — restock, pool commission, hold,
//! parts or e-waste — and the credit line, movement or custody record and the
//! invoice correction cite each other.

use crate::common::{auth, body_json, boot_with, register_org_token, send_headers as send};
use axum::Router;
use core_domain::policy::{Action, Module, Permission};
use serde_json::{json, Value};
use uuid::Uuid;

fn key() -> String {
    Uuid::now_v7().to_string()
}

async fn custom_user_token(
    app: &Router,
    state: &core_api::state::AppState,
    org_id: Uuid,
    slug: &str,
    role_name: &str,
    permissions: Vec<Permission>,
) -> String {
    let user_id = Uuid::now_v7();
    let email = format!("{}@{slug}.test", role_name.to_lowercase().replace(' ', "-"));
    let password = "correct-horse-battery";
    let hash = core_api::auth::password::hash(password).expect("hash");
    core_db::users::create_user(
        &state.pool,
        user_id,
        org_id,
        &email,
        role_name,
        &hash,
        "UTC",
    )
    .await
    .expect("user");
    let mut conn = state.pool.acquire().await.expect("role connection");
    let role = core_db::roles::insert_forked_role(
        &mut conn,
        Uuid::now_v7(),
        org_id,
        role_name,
        None,
        &serde_json::to_value(&permissions).expect("role permissions json"),
    )
    .await
    .expect("role");
    drop(conn);
    core_db::users::assign_role(&state.pool, user_id, role.id)
        .await
        .expect("assign role");
    let login = send(
        app,
        axum::http::Method::POST,
        "/api/auth/login",
        &[],
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(login.status().as_u16(), 200, "login");
    body_json(login).await["access_token"]
        .as_str()
        .expect("access token")
        .to_string()
}

async fn post(app: &Router, token: &str, path: &str, body: Value) -> (u16, Value) {
    let response = send(
        app,
        axum::http::Method::POST,
        path,
        &[auth(token)],
        Some(body),
    )
    .await;
    let status = response.status().as_u16();
    (status, body_json(response).await)
}

async fn get(app: &Router, token: &str, path: &str) -> (u16, Value) {
    let response = send(app, axum::http::Method::GET, path, &[auth(token)], None).await;
    let status = response.status().as_u16();
    (status, body_json(response).await)
}

async fn signed_in_org(app: &Router, token: &str) -> Uuid {
    let (status, me) = get(app, token, "/api/v1/me").await;
    assert_eq!(status, 200, "me: {me}");
    me["org_id"]
        .as_str()
        .expect("org id in me")
        .parse()
        .expect("org uuid")
}

async fn shelf_level(pool: &sqlx::PgPool, org_id: Uuid, item_id: Uuid, location_id: Uuid) -> i64 {
    sqlx::query_scalar!(
        r#"SELECT qty_milli FROM stock_levels
            WHERE org_id = $1 AND stock_item_id = $2 AND stock_location_id = $3"#,
        org_id,
        item_id,
        location_id,
    )
    .fetch_one(pool)
    .await
    .expect("stock level")
}

async fn create_id(app: &Router, token: &str, path: &str, body: Value) -> String {
    let (status, value) = post(app, token, path, body).await;
    assert_eq!(status, 200, "create {path}: {value}");
    value["id"]
        .as_str()
        .unwrap_or_else(|| panic!("missing id in {value}"))
        .to_string()
}

#[allow(clippy::too_many_arguments)]
async fn consume_line(
    app: &Router,
    token: &str,
    item_id: &str,
    location_id: &str,
    project_id: &str,
    serial_id: Option<&str>,
    qty_milli: i64,
    pool: &sqlx::PgPool,
    org_id: Uuid,
) -> (Uuid, Uuid) {
    let mut body = json!({
        "item_id": item_id,
        "location_id": location_id,
        "qty_milli": qty_milli,
        "project_id": project_id,
        "idempotency_key": key(),
    });
    if let Some(serial_id) = serial_id {
        body["serial_id"] = json!(serial_id);
    }
    let (status, consumed) = post(app, token, "/api/v1/stock/consume", body).await;
    assert_eq!(status, 200, "consume: {consumed}");
    let movement_id: Uuid = consumed["movement"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let line_id: Uuid = sqlx::query_scalar!(
        r#"SELECT id FROM ticket_cost_lines
            WHERE org_id = $1 AND source_kind = 'stock_movement' AND source_id = $2"#,
        org_id,
        movement_id,
    )
    .fetch_one(pool)
    .await
    .expect("consumed line");
    (movement_id, line_id)
}

#[tokio::test]
async fn physical_sale_stock_credit_restocks_at_location_and_cites_invoice() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([51; 32])).await;
    let slug = format!("credit-sale-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Credit Sale Co", &slug).await;

    let client_id = create_id(
        &app,
        &token,
        "/api/v1/clients",
        json!({ "name": "Credit Client", "idempotency_key": key() }),
    )
    .await;
    let contract_id = create_id(
        &app,
        &token,
        "/api/v1/contracts",
        json!({
            "client_id": client_id,
            "number": format!("CC-{}", Uuid::now_v7().simple()),
            "name": "Credit agreement",
            "contract_type": "time_and_materials",
            "status": "active",
            "currency": "USD",
            "effective_from": "2020-01-01",
            "hourly_rate_minor": 15_000,
            "idempotency_key": key(),
        }),
    )
    .await;
    let project_id = create_id(
        &app,
        &token,
        "/api/v1/projects",
        json!({
            "name": "Credit restock project",
            "client_id": client_id,
            "budget_minor": 500_000,
            "currency": "USD",
            "billing_contract_id": contract_id,
            "idempotency_key": key(),
        }),
    )
    .await;
    let project_uuid: Uuid = project_id.parse().unwrap();
    let org_id = signed_in_org(&app, &token).await;

    let item_id = create_id(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Patch cable",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 25,
            "weight": { "value": "0.1", "unit": "kg" },
            "idempotency_key": key(),
        }),
    )
    .await;
    let location_a = create_id(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf A", "kind": "warehouse", "idempotency_key": key() }),
    )
    .await;
    let location_b = create_id(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf B", "kind": "warehouse", "idempotency_key": key() }),
    )
    .await;
    let (status, received) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_a,
            "qty_milli": 100_000,
            "unit_cost_minor": 25,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive: {received}");

    let (movement_id, line_id) = consume_line(
        &app,
        &token,
        &item_id,
        &location_a,
        &project_id,
        None,
        10_000,
        &state.pool,
        org_id,
    )
    .await;

    // Bill the line so the credit corrects an actual invoice line.
    let (status, invoiced) = post(
        &app,
        &token,
        "/api/v1/invoice-candidates/bill",
        json!({
            "contract_id": contract_id,
            "cost_line_ids": [line_id],
            "expense_ids": [],
            "due_on": "2030-01-01",
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "bill line: {invoiced}");
    let invoice_id = invoiced["invoice"]["id"].as_str().unwrap().to_string();
    let invoice_line_id = invoiced["lines"][0]["id"].as_str().unwrap().to_string();

    // The API accepts an optional reason on reversal; this use is invoiced and
    // will be corrected by the credit note below.
    let credit_key = key();
    let mut credit_body = json!({
        "client_id": client_id,
        "invoice_id": invoice_id,
        "total_minor": 250,
        "currency": "USD",
        "reason": "part returned",
        "lines": [{
            "source_kind": "ticket_cost_line",
            "source_id": line_id,
            "description": "Credit patch cable",
            "amount_minor": 250,
            "physical": true,
            "disposition": "sale_stock",
            "location_id": location_b,
        }],
        "idempotency_key": credit_key,
    });
    let (status, credit) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        credit_body.clone(),
    )
    .await;
    assert_eq!(status, 200, "physical sale-stock credit: {credit}");
    let credit_id: Uuid = credit["id"].as_str().unwrap().parse().unwrap();
    let credit_line_id: Uuid = sqlx::query_scalar!(
        r#"SELECT id FROM credit_note_lines WHERE org_id = $1 AND credit_note_id = $2"#,
        org_id,
        credit_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("credit line");
    let location_b_uuid: Uuid = location_b.parse().unwrap();

    // The credit line and the original invoice line cite each other.
    let (status, detail) = get(&app, &token, &format!("/api/v1/credit-notes/{credit_id}")).await;
    assert_eq!(status, 200, "credit detail: {detail}");
    assert_eq!(detail["lines"][0]["disposition"], json!("sale_stock"));
    assert_eq!(detail["lines"][0]["physical"], json!(true));
    assert_eq!(
        detail["lines"][0]["invoice_line_id"],
        json!(invoice_line_id)
    );
    let disp = sqlx::query!(
        r#"SELECT credit_note_id, credit_note_line_id, source_kind, source_id, disposition,
                  location_id, unit_state, stock_item_id, stock_movement_id,
                  class_movement_id, ewaste_intake_id, ewaste_line_id
             FROM credit_line_dispositions
            WHERE org_id = $1 AND source_id = $2"#,
        org_id,
        line_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("one disposition row");
    assert_eq!(disp.credit_note_id, credit_id);
    assert_eq!(disp.credit_note_line_id, credit_line_id);
    assert_eq!(disp.source_kind, "ticket_cost_line");
    assert_eq!(disp.source_id, line_id);
    assert_eq!(disp.disposition, "sale_stock");
    assert_eq!(disp.unit_state.as_deref(), Some("restocked"));
    assert_eq!(disp.location_id, Some(location_b_uuid));
    assert_eq!(disp.class_movement_id, None);
    assert_eq!(disp.ewaste_intake_id, None);
    assert_eq!(disp.ewaste_line_id, None);
    let restock = sqlx::query!(
        r#"SELECT id, kind, to_location_id, qty_milli, cost_minor, project_id,
                  credit_line_id, ticket_id
             FROM stock_movements
            WHERE org_id = $1 AND credit_line_id = $2"#,
        org_id,
        credit_line_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("one credit restock movement");
    assert_eq!(restock.kind, "credit_restock");
    assert_eq!(restock.to_location_id, Some(location_b_uuid));
    assert_eq!(restock.qty_milli, 10_000);
    assert_eq!(restock.cost_minor, Some(25));
    assert_eq!(restock.project_id, Some(project_uuid));
    assert_eq!(restock.credit_line_id, Some(credit_line_id));
    assert_eq!(disp.stock_movement_id, Some(restock.id));

    let item_uuid: Uuid = item_id.parse().unwrap();
    let location_a_uuid: Uuid = location_a.parse().unwrap();
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_a_uuid).await,
        90_000
    );
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_b_uuid).await,
        10_000
    );

    // Replaying the issue is inert: one disposition, one restock, same shelf.
    let (status, replay) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        credit_body.clone(),
    )
    .await;
    assert_eq!(status, 200, "credit replay: {replay}");
    let disposition_count: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM credit_line_dispositions WHERE org_id = $1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(disposition_count, 1, "a replay disposes once");
    let restock_count: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM stock_movements
            WHERE org_id = $1 AND credit_line_id = $2"#,
        org_id,
        credit_line_id,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(restock_count, 1);
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_b_uuid).await,
        10_000
    );

    // A physical credit that committed a disposition cannot be voided.
    let (status, void_refused) = post(
        &app,
        &token,
        &format!("/api/v1/credit-notes/{credit_id}/void"),
        json!({ "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 409, "physical credit void refused: {void_refused}");
    let note_status: String = sqlx::query_scalar!(
        r#"SELECT status FROM credit_notes WHERE org_id = $1 AND id = $2"#,
        org_id,
        credit_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("note status");
    assert_eq!(note_status, "issued");
    let raw_void = sqlx::query!(
        r#"UPDATE credit_notes SET status = 'void' WHERE org_id = $1 AND id = $2"#,
        org_id,
        credit_id,
    )
    .execute(&state.pool)
    .await;
    assert!(
        raw_void.is_err(),
        "the database guard also blocks an older writer voiding a physical credit"
    );

    // A second credit note for the same use is the typed conflict.
    credit_body["idempotency_key"] = json!(key());
    let (status, duplicate) =
        post(&app, &token, "/api/v1/credit-notes/physical", credit_body).await;
    assert_eq!(status, 409, "second disposition refused: {duplicate}");
    assert_eq!(duplicate["error"]["reason"], json!("unit_already_credited"));
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_a_uuid).await,
        90_000
    );
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_b_uuid).await,
        10_000
    );

    // The credited use is no longer reversible, and the ledger and rollup say
    // so.
    let (status, refused) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{movement_id}/reverse"),
        json!({ "reason": "should not run", "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 409, "credited use refuses reversal: {refused}");
    assert_eq!(refused["error"]["reason"], json!("unit_already_credited"));
    let (_, ledger) = get(
        &app,
        &token,
        &format!("/api/v1/stock-items/{item_id}/movements"),
    )
    .await;
    let original = ledger
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(movement_id.to_string()))
        .unwrap();
    assert_eq!(original["can_reverse"], json!(false));
    assert_eq!(original["cost_line_credited"], json!(true));
    assert_eq!(original["cost_line_invoiced"], json!(true));
    let (_, rollup) = get(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/cost-rollup"),
    )
    .await;
    let rollup_line = rollup["ticket_cost_lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["line_id"] == json!(line_id))
        .unwrap();
    assert_eq!(rollup_line["can_reverse"], json!(false));
    assert_eq!(rollup_line["cost_line_invoiced"], json!(true));
    assert_eq!(rollup_line["cost_line_credited"], json!(true));

    // Refusals are typed and roll the whole credit note back.
    let (_, line_two) = consume_line(
        &app,
        &token,
        &item_id,
        &location_a,
        &project_id,
        None,
        2_000,
        &state.pool,
        org_id,
    )
    .await;
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_a_uuid).await,
        88_000
    );
    let credits_before: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM credit_notes WHERE org_id = $1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    // An empty line list has no physical line to act on: the physical route
    // refuses it before writing anything.
    let (status, rejected_empty) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        json!({
            "client_id": client_id,
            "total_minor": 50,
            "currency": "USD",
            "lines": [],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(
        status, 422,
        "an empty physical credit is refused: {rejected_empty}"
    );
    let credits_after_empty: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM credit_notes WHERE org_id = $1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        credits_after_empty, credits_before,
        "an empty physical credit persists nothing"
    );
    let (status, missing_location) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        json!({
            "client_id": client_id,
            "total_minor": 50,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": line_two,
                "description": "Missing restock shelf",
                "amount_minor": 50,
                "physical": true,
                "disposition": "sale_stock",
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(
        status, 422,
        "sale_stock needs a location: {missing_location}"
    );
    let (status, unknown_location) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        json!({
            "client_id": client_id,
            "total_minor": 50,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": line_two,
                "description": "Unknown restock shelf",
                "amount_minor": 50,
                "physical": true,
                "disposition": "sale_stock",
                "location_id": Uuid::now_v7(),
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 409, "unknown location refused: {unknown_location}");
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_a_uuid).await,
        88_000
    );
    let credits_after: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM credit_notes WHERE org_id = $1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        credits_after, credits_before,
        "a refused disposition rolls back"
    );

    // A consumable cannot be commissioned into the serialized rental pool.
    let (status, pool_refused) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        json!({
            "client_id": client_id,
            "total_minor": 50,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": line_two,
                "description": "Pool a cable",
                "amount_minor": 50,
                "physical": true,
                "disposition": "pool",
                "stores_data": false,
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 409, "consumable pool refused: {pool_refused}");
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_a_uuid).await,
        88_000
    );

    // A service credit carries no disposition and moves no stock.
    let (status, service) = post(
        &app,
        &token,
        "/api/v1/credit-notes",
        json!({
            "client_id": client_id,
            "total_minor": 50,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": line_two,
                "description": "Service correction",
                "amount_minor": 50,
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "service credit: {service}");
    let service_id: Uuid = service["id"].as_str().unwrap().parse().unwrap();
    let (_, service_detail) =
        get(&app, &token, &format!("/api/v1/credit-notes/{service_id}")).await;
    assert_eq!(service_detail["lines"][0]["physical"], json!(false));
    assert!(service_detail["lines"][0]["disposition"].is_null());
    let disposition_for_two: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM credit_line_dispositions WHERE org_id = $1 AND source_id = $2"#,
        org_id,
        line_two,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(disposition_for_two, 0, "a service credit disposes nothing");
    assert_eq!(
        shelf_level(&state.pool, org_id, item_uuid, location_a_uuid).await,
        88_000
    );

    // Disposition details on a service credit are refused rather than silently
    // discarded.
    let (status, service_detail) = post(
        &app,
        &token,
        "/api/v1/credit-notes",
        json!({
            "client_id": client_id,
            "total_minor": 50,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": line_two,
                "description": "Service credit with disposition detail",
                "amount_minor": 50,
                "location_id": location_a,
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(
        status, 422,
        "service credit rejects disposition details: {service_detail}"
    );

    // A fractional consumable e-waste credit scales the canonical weight by
    // the quantity drawn (1.5 units of a 100 g item is 150 g), not by rounding
    // the quantity up to whole units first.
    let (_, fractional_line) = consume_line(
        &app,
        &token,
        &item_id,
        &location_a,
        &project_id,
        None,
        1_500,
        &state.pool,
        org_id,
    )
    .await;
    let (status, fractional) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        json!({
            "client_id": client_id,
            "total_minor": 25,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": fractional_line,
                "description": "E-waste the fractional draw",
                "amount_minor": 25,
                "physical": true,
                "disposition": "ewaste",
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "fractional e-waste credit: {fractional}");
    let fractional_disp = sqlx::query!(
        r#"SELECT ewaste_intake_id, ewaste_line_id FROM credit_line_dispositions
            WHERE org_id = $1 AND source_id = $2"#,
        org_id,
        fractional_line,
    )
    .fetch_one(&state.pool)
    .await
    .expect("fractional disposition");
    let fractional_intake = sqlx::query!(
        r#"SELECT data_destruction_required FROM ewaste_intakes
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        fractional_disp.ewaste_intake_id.unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("fractional intake");
    assert!(!fractional_intake.data_destruction_required);
    let fractional_ew_line = sqlx::query!(
        r#"SELECT quantity, weight_ng::text AS "weight_ng!", data_bearing
             FROM ewaste_intake_lines WHERE org_id = $1 AND id = $2"#,
        org_id,
        fractional_disp.ewaste_line_id.unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("fractional e-waste line");
    assert_eq!(fractional_ew_line.quantity, 2);
    assert_eq!(fractional_ew_line.weight_ng, "150000000000");
    assert!(!fractional_ew_line.data_bearing);
}

#[tokio::test]
async fn serial_credit_dispositions_commission_hold_parts_and_ewaste() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([52; 32])).await;
    let slug = format!("credit-serial-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Credit Serial Co", &slug).await;

    let client_id = create_id(
        &app,
        &token,
        "/api/v1/clients",
        json!({ "name": "Serial Credit Client", "idempotency_key": key() }),
    )
    .await;
    let project_id = create_id(
        &app,
        &token,
        "/api/v1/projects",
        json!({
            "name": "Serial return project",
            "client_id": client_id,
            "budget_minor": 900_000,
            "currency": "USD",
            "idempotency_key": key(),
        }),
    )
    .await;
    let org_id = signed_in_org(&app, &token).await;
    let item_id = create_id(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Laptop",
            "kind": "serialized",
            "unit": "each",
            "currency": "USD",
            "weight": { "value": "2", "unit": "kg" },
            "idempotency_key": key(),
        }),
    )
    .await;
    let location_id = create_id(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Bench", "kind": "warehouse", "idempotency_key": key() }),
    )
    .await;
    let location_uuid: Uuid = location_id.parse().unwrap();
    let item_uuid: Uuid = item_id.parse().unwrap();

    let serials = ["SN-POOL", "SN-REFURB", "SN-PARTS", "SN-EWASTE"];
    let mut serial_ids = Vec::new();
    for serial in serials {
        let (status, received) = post(
            &app,
            &token,
            "/api/v1/stock/receive",
            json!({
                "item_id": item_id,
                "location_id": location_id,
                "qty_milli": 1000,
                "unit_cost_minor": 100_000,
                "serial_numbers": [serial],
                "idempotency_key": key(),
            }),
        )
        .await;
        assert_eq!(status, 200, "receive {serial}: {received}");
        serial_ids.push(
            received["movement"]["serial_id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }

    let cases = [
        ("pool", serial_ids[0].clone(), serials[0]),
        ("refurbishment", serial_ids[1].clone(), serials[1]),
        ("parts", serial_ids[2].clone(), serials[2]),
        ("ewaste", serial_ids[3].clone(), serials[3]),
    ];
    let mut lines = Vec::new();
    for (disposition, serial_id, serial) in &cases {
        let (movement_id, line_id) = consume_line(
            &app,
            &token,
            &item_id,
            &location_id,
            &project_id,
            Some(serial_id.as_str()),
            1_000,
            &state.pool,
            org_id,
        )
        .await;
        lines.push((
            *disposition,
            serial_id.clone(),
            *serial,
            movement_id,
            line_id,
        ));
    }

    // Replay is inert for the commission: one disposition, one class movement.
    let pool_line_id = lines[0].4;
    let (status, no_answer) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        json!({
            "client_id": client_id,
            "total_minor": 100_000,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": pool_line_id,
                "description": "Pool without the data answer",
                "amount_minor": 100_000,
                "physical": true,
                "disposition": "pool",
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(
        status, 422,
        "pool commissioning must answer stores_data: {no_answer}"
    );
    let (status, no_wipe) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        json!({
            "client_id": client_id,
            "total_minor": 100_000,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": pool_line_id,
                "description": "Pool data-bearing without wipe evidence",
                "amount_minor": 100_000,
                "physical": true,
                "disposition": "pool",
                "stores_data": true,
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(
        status, 422,
        "a data-bearing pool return needs wipe evidence: {no_wipe}"
    );

    // The compatibility route stores physical-line metadata only. Its
    // idempotency namespace cannot replay as the physical action: the same
    // key and payload on the physical route is refused before any stock moves.
    let cross_route_body = json!({
        "client_id": client_id,
        "total_minor": 100_000,
        "currency": "USD",
        "lines": [{
            "source_kind": "ticket_cost_line",
            "source_id": pool_line_id,
            "description": "Legacy physical metadata",
            "amount_minor": 100_000,
            "physical": true,
            "disposition": "pool",
            "condition_grade": "good",
            "stores_data": false,
        }],
        "idempotency_key": key(),
    });
    let (status, legacy_note) = post(
        &app,
        &token,
        "/api/v1/credit-notes",
        cross_route_body.clone(),
    )
    .await;
    assert_eq!(status, 200, "legacy metadata credit: {legacy_note}");
    let (status, cross_refused) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        cross_route_body,
    )
    .await;
    assert_eq!(
        status, 409,
        "physical route refuses a legacy idempotency key: {cross_refused}"
    );
    assert_eq!(
        cross_refused["error"]["reason"],
        json!("idempotency_key_reused")
    );
    let cross_dispositions: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM credit_line_dispositions
            WHERE org_id = $1 AND source_id = $2"#,
        org_id,
        pool_line_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("cross-route disposition count")
    .unwrap_or(0);
    assert_eq!(
        cross_dispositions, 0,
        "the refused cross-route replay leaves the unit unused"
    );

    let mut pool_replay: Option<Value> = None;
    for (disposition, serial_id, serial, movement_id, line_id) in &lines {
        let mut credit_line = json!({
            "source_kind": "ticket_cost_line",
            "source_id": line_id,
            "description": format!("Credit {serial}"),
            "amount_minor": 100_000,
            "physical": true,
            "disposition": *disposition,
        });
        if *disposition == "pool" {
            credit_line["stores_data"] = json!(true);
            credit_line["condition_grade"] = json!("fair");
            credit_line["data_wipe_ref"] = json!("wipe-record-77");
        }
        if *disposition == "ewaste" {
            credit_line["data_bearing"] = json!(true);
            credit_line["data_destruction_required"] = json!(true);
        }
        let credit_key = key();
        let body = json!({
            "client_id": client_id,
            "total_minor": 100_000,
            "currency": "USD",
            "lines": [credit_line],
            "idempotency_key": credit_key,
        });
        let (status, credit) =
            post(&app, &token, "/api/v1/credit-notes/physical", body.clone()).await;
        assert_eq!(status, 200, "{disposition} credit for {serial}: {credit}");
        let billable: bool = sqlx::query_scalar!(
            r#"SELECT billable FROM ticket_cost_lines WHERE org_id = $1 AND id = $2"#,
            org_id,
            *line_id,
        )
        .fetch_one(&state.pool)
        .await
        .expect("source line billable");
        assert!(
            !billable,
            "{disposition} retires the corrected pre-invoice charge from the invoicing feed"
        );
        let credit_id: Uuid = credit["id"].as_str().unwrap().parse().unwrap();
        let credit_line_id: Uuid = sqlx::query_scalar!(
            r#"SELECT id FROM credit_note_lines WHERE org_id = $1 AND credit_note_id = $2"#,
            org_id,
            credit_id,
        )
        .fetch_one(&state.pool)
        .await
        .expect("credit line");
        let disp = sqlx::query!(
            r#"SELECT disposition, unit_state, serial_id, class_movement_id,
                      stock_movement_id, ewaste_intake_id, ewaste_line_id,
                      condition_grade, data_wipe_ref
                 FROM credit_line_dispositions
                WHERE org_id = $1 AND source_id = $2"#,
            org_id,
            line_id,
        )
        .fetch_one(&state.pool)
        .await
        .unwrap_or_else(|e| panic!("{disposition} disposition row: {e}"));
        assert_eq!(disp.disposition, *disposition);
        assert_eq!(disp.serial_id, Some(serial_id.parse::<Uuid>().unwrap()));
        assert_eq!(
            disp.stock_movement_id, None,
            "{disposition} adds no sale stock"
        );
        let class_id = disp
            .class_movement_id
            .unwrap_or_else(|| panic!("{disposition} needs a class movement"));
        let class_move = sqlx::query!(
            r#"SELECT from_class, to_class, source_kind, source_id, condition_grade,
                      data_wipe_ref, reason
                 FROM inventory_class_movements
                WHERE org_id = $1 AND id = $2"#,
            org_id,
            class_id,
        )
        .fetch_one(&state.pool)
        .await
        .expect("class movement");
        assert_eq!(class_move.from_class, "sale_stock");
        assert_eq!(class_move.source_kind, "credit_line");
        assert_eq!(class_move.source_id, Some(credit_line_id));
        let serial_row = sqlx::query!(
            r#"SELECT custody_class, status, location_id
                 FROM stock_serials WHERE org_id = $1 AND id = $2"#,
            org_id,
            serial_id.parse::<Uuid>().unwrap(),
        )
        .fetch_one(&state.pool)
        .await
        .expect("serial row");
        match *disposition {
            "pool" => {
                assert_eq!(disp.unit_state.as_deref(), Some("in_pool"));
                assert_eq!(class_move.to_class, "rental_out");
                assert_eq!(class_move.condition_grade.as_deref(), Some("fair"));
                assert_eq!(class_move.data_wipe_ref.as_deref(), Some("wipe-record-77"));
                assert_eq!(disp.condition_grade.as_deref(), Some("fair"));
                assert_eq!(disp.data_wipe_ref.as_deref(), Some("wipe-record-77"));
                assert_eq!(serial_row.custody_class, "rental_out");
                assert_eq!(serial_row.status, "in_stock");
                assert_eq!(serial_row.location_id, Some(location_uuid));
                pool_replay = Some(body);
            }
            "refurbishment" => {
                assert_eq!(disp.unit_state.as_deref(), Some("in_repair"));
                assert_eq!(class_move.to_class, "internal_fleet");
                assert_eq!(serial_row.custody_class, "internal_fleet");
                assert_eq!(
                    serial_row.status, "in_stock",
                    "the refurbished unit is on its origin shelf, held by repair state"
                );
                assert_eq!(serial_row.location_id, Some(location_uuid));
                assert_eq!(disp.ewaste_intake_id, None);
            }
            "parts" => {
                assert_eq!(disp.unit_state.as_deref(), Some("used_for_parts"));
                assert_eq!(class_move.to_class, "internal_fleet");
                assert_eq!(serial_row.custody_class, "internal_fleet");
                assert_eq!(serial_row.status, "out");
                assert_eq!(disp.ewaste_intake_id, None);
            }
            "ewaste" => {
                assert_eq!(disp.unit_state.as_deref(), Some("ewaste_custody"));
                assert_eq!(class_move.to_class, "ewaste_custody");
                assert_eq!(serial_row.custody_class, "ewaste_custody");
                let intake_id = disp.ewaste_intake_id.expect("credit creates an intake");
                let line_id_in = disp.ewaste_line_id.expect("credit creates an intake line");
                let intake = sqlx::query!(
                    r#"SELECT credit_note_line_id, reference, status
                         FROM ewaste_intakes WHERE org_id = $1 AND id = $2"#,
                    org_id,
                    intake_id,
                )
                .fetch_one(&state.pool)
                .await
                .expect("e-waste intake");
                assert_eq!(intake.credit_note_line_id, Some(credit_line_id));
                assert_eq!(intake.status, "open");
                let ew_line = sqlx::query!(
                    r#"SELECT line_kind, serial_id, weight_ng::text AS "weight_ng!", quantity,
                              data_bearing, destruction_status
                         FROM ewaste_intake_lines WHERE org_id = $1 AND id = $2"#,
                    org_id,
                    line_id_in,
                )
                .fetch_one(&state.pool)
                .await
                .expect("e-waste line");
                assert_eq!(ew_line.line_kind, "serial");
                assert_eq!(ew_line.serial_id, Some(serial_id.parse::<Uuid>().unwrap()));
                assert_eq!(ew_line.quantity, 1);
                assert!(ew_line.data_bearing);
                assert_eq!(ew_line.destruction_status, "pending");
                assert_eq!(
                    ew_line.weight_ng, "2000000000000",
                    "the item's canonical 2 kg weight is used when no override is passed"
                );
                let intake_destruction: bool = sqlx::query_scalar!(
                    r#"SELECT data_destruction_required FROM ewaste_intakes
                        WHERE org_id = $1 AND id = $2"#,
                    org_id,
                    intake_id,
                )
                .fetch_one(&state.pool)
                .await
                .unwrap();
                assert!(intake_destruction);
                let ticket_id: Option<Uuid> = sqlx::query_scalar!(
                    r#"SELECT ticket_id FROM stock_movements WHERE org_id = $1 AND id = $2"#,
                    org_id,
                    movement_id,
                )
                .fetch_one(&state.pool)
                .await
                .unwrap();
                assert_eq!(ticket_id, None, "a project draw names no ticket");
            }
            other => panic!("unexpected disposition {other}"),
        }
    }

    // No disposition added the unit back to sale stock.
    let shelf: i64 = sqlx::query_scalar!(
        r#"SELECT coalesce(sum(qty_milli), 0)::bigint FROM stock_levels
            WHERE org_id = $1 AND stock_item_id = $2"#,
        org_id,
        item_uuid,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        shelf, 0,
        "pool, hold, parts and e-waste leave sale stock empty"
    );
    let restocks: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM stock_movements
            WHERE org_id = $1 AND kind = 'credit_restock'"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(restocks, 0);

    // The database also keeps the credited charge non-billable even when an
    // older writer tries to set the flag directly, and the candidate feed
    // excludes every credited draw.
    let credited_line_id = lines[0].4;
    let raw_reenable = sqlx::query!(
        r#"UPDATE ticket_cost_lines SET billable = true WHERE org_id = $1 AND id = $2"#,
        org_id,
        credited_line_id,
    )
    .execute(&state.pool)
    .await;
    assert!(
        raw_reenable.is_err(),
        "a physically credited charge cannot be made billable again"
    );
    let (candidates_status, candidates) =
        get(&app, &token, "/api/v1/project-invoice-candidates").await;
    assert_eq!(candidates_status, 200, "candidates: {candidates}");
    assert!(
        candidates.as_array().unwrap().iter().all(|row| {
            !lines
                .iter()
                .any(|(_, _, _, _, line_id)| row["line_id"] == json!(line_id.to_string()))
        }),
        "credited project draws leave the candidate feed: {candidates}"
    );

    // Replaying the commission is inert.
    if let Some(body) = pool_replay {
        let (status, replay) = post(&app, &token, "/api/v1/credit-notes/physical", body).await;
        assert_eq!(status, 200, "pool credit replay: {replay}");
        let disposed: i64 = sqlx::query_scalar!(
            r#"SELECT count(*) FROM credit_line_dispositions WHERE org_id = $1"#,
            org_id,
        )
        .fetch_one(&state.pool)
        .await
        .unwrap()
        .unwrap();
        assert_eq!(disposed, 4);
        let class_moves: i64 = sqlx::query_scalar!(
            r#"SELECT count(*) FROM inventory_class_movements
                WHERE org_id = $1 AND source_kind = 'credit_line'"#,
            org_id,
        )
        .fetch_one(&state.pool)
        .await
        .unwrap()
        .unwrap();
        assert_eq!(class_moves, 4, "a replay records no second class move");
    }

    // A second credit on an already disposed unit is the typed conflict.
    let pool_line_id = lines[0].4;
    let (status, duplicate) = post(
        &app,
        &token,
        "/api/v1/credit-notes/physical",
        json!({
            "client_id": client_id,
            "total_minor": 100_000,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": pool_line_id,
                "description": "Dispose the pool laptop again",
                "amount_minor": 100_000,
                "physical": true,
                "disposition": "sale_stock",
                "location_id": location_id,
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(
        status, 409,
        "credited unit cannot be disposed twice: {duplicate}"
    );
    assert_eq!(duplicate["error"]["reason"], json!("unit_already_credited"));
    let disposed: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM credit_line_dispositions WHERE org_id = $1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(disposed, 4);

    // A credit-backed e-waste intake only holds its credited unit: another
    // owned serial cannot be appended through the ordinary add-line route.
    let (status, intruder) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "unit_cost_minor": 100_000,
            "serial_numbers": ["SN-INTRUDER"],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive intruder: {intruder}");
    let intruder_serial_id = intruder["movement"]["serial_id"]
        .as_str()
        .expect("intruder serial")
        .to_string();
    let ewaste_intake_id: Uuid = sqlx::query_scalar!(
        r#"SELECT ewaste_intake_id FROM credit_line_dispositions
            WHERE org_id = $1 AND disposition = 'ewaste' AND ewaste_intake_id IS NOT NULL"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("e-waste credit intake")
    .unwrap();
    let (status, refused_line) = post(
        &app,
        &token,
        &format!("/api/v1/ewaste/intakes/{ewaste_intake_id}/lines"),
        json!({
            "line_kind": "serial",
            "serial_id": intruder_serial_id,
            "category": "Laptop",
            "weight": { "value": "2", "unit": "kg" },
            "quantity": 1,
            "data_bearing": false,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(
        status, 409,
        "credit intake refuses a second unit: {refused_line}"
    );
    let intake_lines: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) FROM ewaste_intake_lines
            WHERE org_id = $1 AND intake_id = $2"#,
        org_id,
        ewaste_intake_id,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(intake_lines, 1, "intake holds only its credited unit");
    let (_intruder_movement, _intruder_line) = consume_line(
        &app,
        &token,
        &item_id,
        &location_id,
        &project_id,
        Some(&intruder_serial_id),
        1_000,
        &state.pool,
        org_id,
    )
    .await;

    // A serialized sale-stock credit returns the same unit identity to the
    // shelf at the chosen location, and adds the quantity back once.
    let (status, received) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "unit_cost_minor": 100_000,
            "serial_numbers": ["SN-SALE"],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive SN-SALE: {received}");
    let sale_serial_id = received["movement"]["serial_id"]
        .as_str()
        .expect("serial id")
        .to_string();
    let (_sale_movement, sale_line) = consume_line(
        &app,
        &token,
        &item_id,
        &location_id,
        &project_id,
        Some(&sale_serial_id),
        1_000,
        &state.pool,
        org_id,
    )
    .await;
    let sale_credit_key = key();
    let sale_body = json!({
        "client_id": client_id,
        "total_minor": 100_000,
        "currency": "USD",
        "lines": [{
            "source_kind": "ticket_cost_line",
            "source_id": sale_line,
            "description": "Credit SN-SALE back to sale stock",
            "amount_minor": 100_000,
            "physical": true,
            "disposition": "sale_stock",
            "location_id": location_id,
        }],
        "idempotency_key": sale_credit_key,
    });
    let (status, sale_credit) =
        post(&app, &token, "/api/v1/credit-notes/physical", sale_body).await;
    assert_eq!(status, 200, "serialized sale-stock credit: {sale_credit}");
    let sale_credit_id: Uuid = sale_credit["id"].as_str().unwrap().parse().unwrap();
    let sale_credit_line_id: Uuid = sqlx::query_scalar!(
        r#"SELECT id FROM credit_note_lines WHERE org_id = $1 AND credit_note_id = $2"#,
        org_id,
        sale_credit_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("serialized sale credit line");
    let sale_disp = sqlx::query!(
        r#"SELECT disposition, unit_state, stock_movement_id, class_movement_id
             FROM credit_line_dispositions
            WHERE org_id = $1 AND source_id = $2"#,
        org_id,
        sale_line,
    )
    .fetch_one(&state.pool)
    .await
    .expect("serialized sale disposition");
    assert_eq!(sale_disp.disposition, "sale_stock");
    assert_eq!(sale_disp.unit_state.as_deref(), Some("restocked"));
    assert_eq!(sale_disp.class_movement_id, None);
    let restock_id = sale_disp.stock_movement_id.expect("restock movement");
    let restock = sqlx::query!(
        r#"SELECT kind, to_location_id, serial_id, credit_line_id
             FROM stock_movements WHERE org_id = $1 AND id = $2"#,
        org_id,
        restock_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("credit restock row");
    assert_eq!(restock.kind, "credit_restock");
    assert_eq!(restock.to_location_id, Some(location_uuid));
    assert_eq!(
        restock.serial_id,
        Some(sale_serial_id.parse::<Uuid>().unwrap())
    );
    assert_eq!(restock.credit_line_id, Some(sale_credit_line_id));
    let restocked_serial = sqlx::query!(
        r#"SELECT custody_class, status, location_id, movement_in_id
             FROM stock_serials WHERE org_id = $1 AND id = $2"#,
        org_id,
        sale_serial_id.parse::<Uuid>().unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("restocked serial");
    assert_eq!(restocked_serial.custody_class, "sale_stock");
    assert_eq!(restocked_serial.status, "in_stock");
    assert_eq!(restocked_serial.location_id, Some(location_uuid));
    assert_eq!(restocked_serial.movement_in_id, Some(restock_id));
    let shelf_after_sale: i64 = sqlx::query_scalar!(
        r#"SELECT coalesce(sum(qty_milli), 0)::bigint FROM stock_levels
            WHERE org_id = $1 AND stock_item_id = $2"#,
        org_id,
        item_uuid,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        shelf_after_sale, 1000,
        "the serialized unit is on hand once"
    );
}

#[tokio::test]
async fn physical_credit_requires_stock_move_and_pool_edit() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([53; 32])).await;
    let slug = format!("credit-perm-{}", Uuid::now_v7().simple());
    let owner = register_org_token(&app, "Credit Perm Co", &slug).await;
    let client_id = create_id(
        &app,
        &owner,
        "/api/v1/clients",
        json!({ "name": "Perm Client", "idempotency_key": key() }),
    )
    .await;
    let project_id = create_id(
        &app,
        &owner,
        "/api/v1/projects",
        json!({
            "name": "Perm project",
            "client_id": client_id,
            "currency": "USD",
            "idempotency_key": key(),
        }),
    )
    .await;
    let org_id = signed_in_org(&app, &owner).await;
    let item_id = create_id(
        &app,
        &owner,
        "/api/v1/stock-items",
        json!({
            "name": "Permission widget",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "idempotency_key": key(),
        }),
    )
    .await;
    let location_id = create_id(
        &app,
        &owner,
        "/api/v1/stock-locations",
        json!({ "name": "Perm shelf", "kind": "warehouse", "idempotency_key": key() }),
    )
    .await;
    let (status, _) = post(
        &app,
        &owner,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 10_000,
            "unit_cost_minor": 100,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive");
    let (_, line_a) = consume_line(
        &app,
        &owner,
        &item_id,
        &location_id,
        &project_id,
        None,
        1_000,
        &state.pool,
        org_id,
    )
    .await;
    let (_, line_b) = consume_line(
        &app,
        &owner,
        &item_id,
        &location_id,
        &project_id,
        None,
        1_000,
        &state.pool,
        org_id,
    )
    .await;

    let credit_for = |line_id: Uuid, disposition: &str| {
        let mut line = json!({
            "source_kind": "ticket_cost_line",
            "source_id": line_id,
            "description": "Permission check",
            "amount_minor": 100,
            "physical": true,
            "disposition": disposition,
        });
        if disposition == "sale_stock" {
            line["location_id"] = json!(location_id);
        }
        json!({
            "client_id": client_id,
            "total_minor": 100,
            "currency": "USD",
            "lines": [line],
            "idempotency_key": key(),
        })
    };

    let issue_only = custom_user_token(
        &app,
        &state,
        org_id,
        &slug,
        "Issue Only",
        vec![
            Permission::Matrix {
                module: Module::Commercial,
                action: Action::Create,
            },
            Permission::ViewFinancials,
        ],
    )
    .await;
    let (status, refused) = post(
        &app,
        &issue_only,
        "/api/v1/credit-notes/physical",
        credit_for(line_a, "sale_stock"),
    )
    .await;
    assert_eq!(
        status, 403,
        "restocking needs stock:move like receive: {refused}"
    );

    let stock_only = custom_user_token(
        &app,
        &state,
        org_id,
        &slug,
        "Stock Issue",
        vec![
            Permission::Matrix {
                module: Module::Commercial,
                action: Action::Create,
            },
            Permission::ViewFinancials,
            Permission::MoveStock,
            Permission::Matrix {
                module: Module::Projects,
                action: Action::View,
            },
        ],
    )
    .await;
    let (status, refused_pool) = post(
        &app,
        &stock_only,
        "/api/v1/credit-notes/physical",
        credit_for(line_a, "pool"),
    )
    .await;
    assert_eq!(
        status, 403,
        "pool commissioning also needs commercial:edit: {refused_pool}"
    );
    let (status, applied) = post(
        &app,
        &stock_only,
        "/api/v1/credit-notes/physical",
        credit_for(line_b, "sale_stock"),
    )
    .await;
    assert_eq!(
        status, 200,
        "stock:move with commercial:create can restock sale stock: {applied}"
    );
}
