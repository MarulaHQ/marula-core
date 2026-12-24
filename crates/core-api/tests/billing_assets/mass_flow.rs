//! Unit-aware mass through the real API: stock item weight shape and org unit,
//! purchase order override and receipt snapshot, exact landed-cost splits, and
//! e-waste conversion with the deprecated whole-gram input alias.
//!
//! These tests boot no extra services; they follow the billing_assets harness
//! (MARULA_TEST_DATABASE_URL or DATABASE_URL, migrations on boot).

use crate::common::{auth, body_json, boot_with, register_org_token, send_headers as send};
use axum::Router;
use serde_json::{json, Value};
use uuid::Uuid;

fn key() -> String {
    Uuid::now_v7().to_string()
}

async fn get(app: &Router, token: &str, path: &str) -> (u16, Value) {
    let response = send(app, axum::http::Method::GET, path, &[auth(token)], None).await;
    let status = response.status().as_u16();
    (status, body_json(response).await)
}

async fn mutate(
    app: &Router,
    token: &str,
    method: axum::http::Method,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let response = send(app, method, path, &[auth(token)], Some(body)).await;
    let status = response.status().as_u16();
    (status, body_json(response).await)
}

fn id_of(value: &Value, pointer: &str) -> String {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing id at {pointer}: {value}"))
        .to_string()
}

async fn set_weight_unit(app: &Router, token: &str, unit: &str) {
    let (status, body) = mutate(
        app,
        token,
        axum::http::Method::PUT,
        "/api/v1/settings/org",
        json!({ "key": "inventory.weight_unit", "value": unit }),
    )
    .await;
    assert_eq!(status, 200, "set org weight unit: {body}");
}

#[tokio::test]
async fn stock_weight_contract_org_unit_switching_and_clearing() {
    let (_state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([41; 32])).await;
    let slug = format!("mass-stock-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Mass Stock Co", &slug).await;

    let (status, registry) = get(&app, &token, "/api/v1/settings/registry").await;
    assert_eq!(status, 200, "registry: {registry}");
    let declaration = registry["settings"]
        .as_array()
        .expect("registry settings")
        .iter()
        .find(|row| row["key"] == json!("inventory.weight_unit"))
        .expect("inventory.weight_unit is declared");
    assert_eq!(declaration["section"], json!("general"));
    assert_eq!(declaration["visibility"], json!("ui"));
    assert_eq!(declaration["default"], json!("g"));
    assert_eq!(declaration["options"], json!(["g", "kg", "lb"]));

    // Default display unit is grams while the canonical value is nanograms.
    let (status, item) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/stock-items",
        json!({
            "name": "Copper spool",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "weight": { "value": "1.5", "unit": "kg" },
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "create item: {item}");
    let item_id = id_of(&item, "/id");
    assert_eq!(item["weight"]["unit"], json!("g"));
    assert_eq!(item["weight"]["value"], json!("1500"));
    assert_eq!(item["weight"]["weight_ng"], json!("1500000000000"));

    set_weight_unit(&app, &token, "kg").await;
    let (status, detail) = get(&app, &token, &format!("/api/v1/stock-items/{item_id}")).await;
    assert_eq!(status, 200, "detail: {detail}");
    assert_eq!(detail["weight"]["unit"], json!("kg"));
    assert_eq!(detail["weight"]["value"], json!("1.5"));
    assert_eq!(detail["weight"]["weight_ng"], json!("1500000000000"));

    // An edit that does not mention weight keeps the canonical value.
    let (status, renamed) = mutate(
        &app,
        &token,
        axum::http::Method::PATCH,
        &format!("/api/v1/stock-items/{item_id}"),
        json!({ "name": "Copper spool 500g", "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "rename: {renamed}");
    assert_eq!(renamed["name"], json!("Copper spool 500g"));
    assert_eq!(renamed["weight"]["weight_ng"], json!("1500000000000"));

    // Explicit null clears the weight.
    let (status, cleared) = mutate(
        &app,
        &token,
        axum::http::Method::PATCH,
        &format!("/api/v1/stock-items/{item_id}"),
        json!({ "weight": null, "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "clear weight: {cleared}");
    assert_eq!(cleared["weight"], Value::Null);

    // The canonical form writes the canonical value exactly; the response still
    // renders in the organisation unit (kg).
    let (status, set_ng) = mutate(
        &app,
        &token,
        axum::http::Method::PATCH,
        &format!("/api/v1/stock-items/{item_id}"),
        json!({ "weight": { "weight_ng": "453592370000" }, "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "set canonical weight: {set_ng}");
    assert_eq!(set_ng["weight"]["weight_ng"], json!("453592370000"));
    assert_eq!(set_ng["weight"]["unit"], json!("kg"));
    assert_eq!(set_ng["weight"]["value"], json!("0.45359237"));

    // Write-shape validation: one form at a time, positive, valid unit.
    for (label, weight) in [
        ("missing unit", json!({ "value": "1.5" })),
        (
            "both forms",
            json!({ "value": "1.5", "unit": "kg", "weight_ng": "1" }),
        ),
        ("zero", json!({ "value": "0", "unit": "kg" })),
        (
            "sub-nanogram",
            json!({ "value": "0.0000000001", "unit": "g" }),
        ),
        ("bad unit", json!({ "value": "1", "unit": "oz" })),
    ] {
        let (status, body) = mutate(
            &app,
            &token,
            axum::http::Method::POST,
            "/api/v1/stock-items",
            json!({
                "name": label,
                "kind": "consumable",
                "unit": "each",
                "currency": "USD",
                "weight": weight,
                "idempotency_key": key(),
            }),
        )
        .await;
        assert_eq!(status, 422, "{label} must be refused: {body}");
    }
}

async fn create_item(
    app: &Router,
    token: &str,
    name: &str,
    unit: &str,
    weight: Option<Value>,
) -> String {
    let mut body = json!({
        "name": name,
        "kind": "consumable",
        "unit": unit,
        "currency": "USD",
        "idempotency_key": key(),
    });
    if let Some(weight) = weight {
        body["weight"] = weight;
    }
    let (status, item) = mutate(
        app,
        token,
        axum::http::Method::POST,
        "/api/v1/stock-items",
        body,
    )
    .await;
    assert_eq!(status, 200, "create item {name}: {item}");
    id_of(&item, "/id")
}

async fn place_and_receive(
    app: &Router,
    token: &str,
    location_id: &str,
    mut order_body: Value,
) -> (String, String, Value) {
    if order_body.get("idempotency_key").is_none() {
        order_body["idempotency_key"] = json!(key());
    }
    let (status, created) = mutate(
        app,
        token,
        axum::http::Method::POST,
        "/api/v1/purchase-orders",
        order_body,
    )
    .await;
    assert_eq!(status, 200, "create order: {created}");
    let order_id = id_of(&created, "/order/id");
    let lines: Vec<(String, i64)> = created["lines"]
        .as_array()
        .expect("order lines")
        .iter()
        .map(|line| {
            (
                id_of(line, "/id"),
                line["qty_ordered_milli"].as_i64().expect("qty"),
            )
        })
        .collect();
    let (status, placed) = mutate(
        app,
        token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-orders/{order_id}/order"),
        json!({ "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "place order: {placed}");
    let receive_lines: Vec<Value> = lines
        .iter()
        .map(|(line_id, qty)| json!({ "line_id": line_id, "qty_milli": qty }))
        .collect();
    let (status, received) = mutate(
        app,
        token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-orders/{order_id}/receive"),
        json!({
            "location_id": location_id,
            "lines": receive_lines,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive order: {received}");
    (order_id, id_of(&received, "/receipt/id"), received)
}

#[tokio::test]
async fn purchase_order_override_receipt_snapshot_and_landed_cost_allocations() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([42; 32])).await;
    let slug = format!("mass-purch-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Mass Purchasing Co", &slug).await;
    let (status, me) = get(&app, &token, "/api/v1/me").await;
    assert_eq!(status, 200, "me: {me}");
    let org_id = Uuid::parse_str(&id_of(&me, "/org_id")).expect("org uuid");

    set_weight_unit(&app, &token, "g").await;

    let (status, vendor) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/vendors",
        json!({ "name": "Parts Depot", "default_currency": "USD", "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "vendor: {vendor}");
    let vendor_id = id_of(&vendor, "/id");

    // The stock items carry their own weights, but the purchase lines override
    // them with one cross-unit pair of equal canonical mass.
    let item_a = create_item(
        &app,
        &token,
        "Item A",
        "each",
        Some(json!({ "value": "1", "unit": "kg" })),
    )
    .await;
    let item_b = create_item(
        &app,
        &token,
        "Item B",
        "each",
        Some(json!({ "value": "0.5", "unit": "kg" })),
    )
    .await;
    let item_c = create_item(&app, &token, "Unweighed widget", "each", None).await;
    let item_d = create_item(&app, &token, "Boxed widget", "box", None).await;

    let (status, location) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/stock-locations",
        json!({ "name": "Weight Warehouse", "kind": "warehouse", "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "location: {location}");
    let location_id = id_of(&location, "/id");

    // Order override kg; line A enters 1 lb and line B enters 0.45359237 kg:
    // the same canonical 453592370000 ng, rendered in kg on read.
    let order_body = json!({
        "vendor_id": vendor_id,
        "weight_unit": "kg",
        "lines": [
            {
                "stock_item_id": item_a,
                "description": "Line A",
                "qty_ordered_milli": 1000,
                "unit_cost_minor": 1000,
                "weight": { "value": "1", "unit": "lb" },
            },
            {
                "stock_item_id": item_b,
                "description": "Line B",
                "qty_ordered_milli": 1000,
                "unit_cost_minor": 1000,
                "weight": { "value": "0.45359237", "unit": "kg" },
            },
        ],
        "idempotency_key": key(),
    });
    let (status, created) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/purchase-orders",
        order_body,
    )
    .await;
    assert_eq!(status, 200, "create order: {created}");
    assert_eq!(created["weight_unit_override"], json!("kg"));
    assert_eq!(created["effective_weight_unit"], json!("kg"));
    assert_eq!(created["lines"][0]["weight"]["unit"], json!("kg"));
    assert_eq!(created["lines"][0]["weight"]["value"], json!("0.45359237"));
    assert_eq!(created["lines"][0]["weight_g"], json!(453));
    assert_eq!(
        created["lines"][0]["weight"]["weight_ng"],
        json!("453592370000")
    );
    assert_eq!(
        created["lines"][1]["weight"]["weight_ng"],
        json!("453592370000")
    );

    let order_id = id_of(&created, "/order/id");
    let line_ids: Vec<String> = created["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .map(|line| id_of(line, "/id"))
        .collect();
    let (status, placed) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-orders/{order_id}/order"),
        json!({ "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "place order: {placed}");
    let (status, received) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-orders/{order_id}/receive"),
        json!({
            "location_id": location_id,
            "lines": [
                { "line_id": line_ids[0], "qty_milli": 1000 },
                { "line_id": line_ids[1], "qty_milli": 1000 },
            ],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive: {received}");
    let receipt_id = id_of(&received, "/receipt/id");
    let receipt_lines = received["receipt"]["lines"]
        .as_array()
        .expect("receipt lines");
    assert_eq!(receipt_lines.len(), 2);
    for line in receipt_lines {
        assert_eq!(line["weight"]["weight_ng"], json!("453592370000"));
        assert_eq!(line["weight"]["unit"], json!("kg"));
        assert_eq!(line["weight_unit"], json!("kg"));
        assert_eq!(line["stock_unit"], json!("each"));
    }

    // Changing the live item weight after receipt must not move the snapshot or
    // the allocation basis: the receipt row is the only weight source.
    let (status, updated_item) = mutate(
        &app,
        &token,
        axum::http::Method::PATCH,
        &format!("/api/v1/stock-items/{item_a}"),
        json!({ "weight": { "value": "10", "unit": "kg" }, "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "update item weight: {updated_item}");

    sqlx::query!(
        "UPDATE orgs SET landed_cost_mode = 'landed_costs' WHERE id = $1",
        org_id,
    )
    .execute(&state.pool)
    .await
    .expect("landed-cost mode");
    let today = chrono::Utc::now().date_naive().to_string();

    let (status, layer) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-receipts/{receipt_id}/acquisition-costs"),
        json!({
            "kind": "freight",
            "reference": "AC-WEIGHT",
            "document_date": today,
            "currency": "USD",
            "amount_minor": 1000,
            "allocation_method": "weight",
            "capitalise": true,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "weight layer: {layer}");
    let allocations = layer["allocations"].as_array().expect("allocations");
    assert_eq!(allocations.len(), 2);
    for allocation in allocations {
        assert_eq!(allocation["allocated_minor"], json!(500));
        assert_eq!(allocation["basis_value_exact"], json!("453592370000000"));
        assert_eq!(allocation["basis_value"], json!(453592));
        assert_eq!(allocation["basis_unit"], json!("weight_ng_milli"));
    }
    let weight_cost_id = id_of(&layer, "/cost/id");

    let (status, valuation) = get(
        &app,
        &token,
        &format!("/api/v1/purchase-receipts/{receipt_id}/valuation"),
    )
    .await;
    assert_eq!(status, 200, "valuation: {valuation}");
    for line in valuation["lines"].as_array().expect("valuation lines") {
        assert_eq!(line["weight"]["weight_ng"], json!("453592370000"));
        assert_eq!(line["weight_unit"], json!("kg"));
        assert_eq!(line["stock_unit"], json!("each"));
    }

    // Value allocation is unchanged by this work and names its basis unit.
    let (status, value_layer) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-receipts/{receipt_id}/acquisition-costs"),
        json!({
            "kind": "duty",
            "reference": "AC-VALUE",
            "document_date": today,
            "currency": "USD",
            "amount_minor": 1000,
            "allocation_method": "extended_value",
            "capitalise": true,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "value layer: {value_layer}");
    for allocation in value_layer["allocations"].as_array().expect("allocations") {
        assert_eq!(allocation["allocated_minor"], json!(500));
        assert_eq!(allocation["basis_value_exact"], json!("1000"));
        assert_eq!(allocation["basis_value"], json!(1000));
        assert_eq!(allocation["basis_unit"], json!("order_currency_minor"));
    }

    // Reverse the weight layer: the copy keeps the canonical basis and unit.
    let (status, reversed) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/acquisition-costs/{weight_cost_id}/reverse"),
        json!({
            "reference": "AC-WEIGHT-REV",
            "document_date": today,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "reverse weight layer: {reversed}");
    assert_eq!(reversed["cost"]["allocation_rule"], json!("reversal_copy"));
    for allocation in reversed["allocations"]
        .as_array()
        .expect("reversed allocations")
    {
        assert_eq!(allocation["allocated_minor"], json!(-500));
        assert_eq!(allocation["basis_value_exact"], json!("453592370000000"));
        assert_eq!(allocation["basis_value"], json!(453592));
        assert_eq!(allocation["basis_unit"], json!("weight_ng_milli"));
    }

    // Missing weight names the line and the order's effective unit.
    let (status, unweighed_order) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/purchase-orders",
        json!({
            "vendor_id": vendor_id,
            "weight_unit": "kg",
            "lines": [{
                "stock_item_id": item_c,
                "description": "Unweighed widget",
                "qty_ordered_milli": 1000,
                "unit_cost_minor": 1000,
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "unweighed order: {unweighed_order}");
    let unweighed_order_id = id_of(&unweighed_order, "/order/id");
    let unweighed_line_id = id_of(&unweighed_order, "/lines/0/id");
    let (status, _) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-orders/{unweighed_order_id}/order"),
        json!({ "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "place unweighed order");
    let (status, unweighed_received) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-orders/{unweighed_order_id}/receive"),
        json!({
            "location_id": location_id,
            "lines": [{ "line_id": unweighed_line_id, "qty_milli": 1000 }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive unweighed: {unweighed_received}");
    let unweighed_receipt_id = id_of(&unweighed_received, "/receipt/id");
    let (status, refused) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-receipts/{unweighed_receipt_id}/acquisition-costs"),
        json!({
            "kind": "freight",
            "reference": "AC-NOWEIGHT",
            "document_date": today,
            "currency": "USD",
            "amount_minor": 500,
            "allocation_method": "weight",
            "capitalise": true,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 422, "missing weight refused: {refused}");
    let message = refused["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("Unweighed widget"),
        "names the line: {message}"
    );
    assert!(
        message.contains("kg"),
        "names the effective unit: {message}"
    );

    // Mixed stock units refuse quantity allocation and explain the mix.
    let mixed_order = json!({
        "vendor_id": vendor_id,
        "lines": [
            {
                "stock_item_id": item_a,
                "description": "Each line",
                "qty_ordered_milli": 1000,
                "unit_cost_minor": 1000,
                "weight": { "value": "1", "unit": "kg" },
            },
            {
                "stock_item_id": item_d,
                "description": "Box line",
                "qty_ordered_milli": 1000,
                "unit_cost_minor": 1000,
            },
        ],
        "idempotency_key": key(),
    });
    let (order_id, _receipt_id, mixed_received) =
        place_and_receive(&app, &token, &location_id, mixed_order).await;
    let mixed_receipt_id = id_of(&mixed_received, "/receipt/id");
    let (status, refused_quantity) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/purchase-receipts/{mixed_receipt_id}/acquisition-costs"),
        json!({
            "kind": "freight",
            "reference": "AC-MIXED",
            "document_date": today,
            "currency": "USD",
            "amount_minor": 500,
            "allocation_method": "quantity",
            "capitalise": true,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 422, "mixed units refused: {refused_quantity}");
    let message = refused_quantity["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(
        message.contains("each"),
        "names the expected unit: {message}"
    );
    assert!(message.contains("box"), "names the mixed unit: {message}");
    assert!(message.contains("Box line"), "names the line: {message}");
    let _ = order_id;

    // The legacy whole-gram alias still works on a line, and both shapes in
    // one request are refused.
    let (status, legacy_order) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/purchase-orders",
        json!({
            "vendor_id": vendor_id,
            "lines": [{
                "description": "Legacy grams line",
                "qty_ordered_milli": 1000,
                "unit_cost_minor": 500,
                "weight_g": 1000,
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "legacy line order: {legacy_order}");
    assert_eq!(
        legacy_order["lines"][0]["weight"]["weight_ng"],
        json!("1000000000000")
    );
    assert_eq!(legacy_order["lines"][0]["weight"]["unit"], json!("g"));
    assert_eq!(legacy_order["weight_unit_override"], Value::Null);
    assert_eq!(legacy_order["effective_weight_unit"], json!("g"));

    let (status, refused_both) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/purchase-orders",
        json!({
            "vendor_id": vendor_id,
            "lines": [{
                "description": "Both shapes",
                "qty_ordered_milli": 1000,
                "unit_cost_minor": 500,
                "weight": { "value": "1", "unit": "kg" },
                "weight_g": 1000,
            }],
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 422, "both weight shapes refused: {refused_both}");

    // Order override tri-state: set, then clear back to the organisation unit.
    let legacy_order_id = id_of(&legacy_order, "/order/id");
    let (status, overridden) = mutate(
        &app,
        &token,
        axum::http::Method::PATCH,
        &format!("/api/v1/purchase-orders/{legacy_order_id}"),
        json!({ "weight_unit": "lb", "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "override unit: {overridden}");
    assert_eq!(overridden["weight_unit_override"], json!("lb"));
    assert_eq!(overridden["effective_weight_unit"], json!("lb"));
    let (status, cleared) = mutate(
        &app,
        &token,
        axum::http::Method::PATCH,
        &format!("/api/v1/purchase-orders/{legacy_order_id}"),
        json!({ "weight_unit": null, "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "clear unit override: {cleared}");
    assert_eq!(cleared["weight_unit_override"], Value::Null);
    assert_eq!(cleared["effective_weight_unit"], json!("g"));
}

#[tokio::test]
async fn ewaste_weight_conversion_org_unit_and_legacy_alias() {
    let (_state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([43; 32])).await;
    let slug = format!("mass-ewaste-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Mass Ewaste Co", &slug).await;
    set_weight_unit(&app, &token, "kg").await;

    let (status, client) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/clients",
        json!({ "name": "Birch Legal", "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "client: {client}");
    let client_id = id_of(&client, "/id");

    let (status, intake) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/ewaste/intakes",
        json!({
            "client_id": client_id,
            "reference": "EW-MASS",
            "received_by_name": "Dana",
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "intake: {intake}");
    let intake_id = id_of(&intake, "/intake/id");

    let (status, lined) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/lines"),
        json!({
            "line_kind": "lot",
            "category": "Laptops",
            "weight": { "value": "2.5", "unit": "kg" },
            "quantity": 2,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "add line: {lined}");
    assert_eq!(lined["lines"][0]["weight"]["value"], json!("2.5"));
    assert_eq!(lined["lines"][0]["weight"]["unit"], json!("kg"));
    assert_eq!(lined["lines"][0]["weight_g"], json!(2500));
    assert_eq!(lined["balance"]["total_in_g"], json!(2500));
    assert_eq!(
        lined["lines"][0]["weight"]["weight_ng"],
        json!("2500000000000")
    );
    let first_line_id = id_of(&lined, "/lines/0/id");
    assert_eq!(
        lined["balance"]["total_in"]["weight_ng"],
        json!("2500000000000")
    );

    // Legacy whole-gram alias still converts exactly; sending both shapes is
    // refused.
    let (status, legacy) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/lines"),
        json!({
            "line_kind": "lot",
            "category": "Monitors",
            "weight_g": 2500,
            "quantity": 1,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "legacy line: {legacy}");
    assert_eq!(
        legacy["lines"][1]["weight"]["weight_ng"],
        json!("2500000000000")
    );
    assert_eq!(legacy["lines"][1]["weight"]["unit"], json!("kg"));
    assert_eq!(legacy["lines"][1]["weight"]["value"], json!("2.5"));
    let second_line_id = id_of(&legacy, "/lines/1/id");

    let (status, refused) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/lines"),
        json!({
            "line_kind": "lot",
            "category": "Tablets",
            "weight": { "value": "1", "unit": "kg" },
            "weight_g": 1000,
            "quantity": 1,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(
        status, 422,
        "both weight shapes on e-waste refused: {refused}"
    );

    // Dispose the first line with the new shape, the second through the legacy
    // alias; both balance exactly.
    let today = chrono::Utc::now().date_naive().to_string();
    let (status, disposed) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/dispositions"),
        json!({
            "line_id": first_line_id,
            "pathway": "recycled",
            "partner_name": "Recycle Co",
            "disposed_at": today,
            "weight": { "value": "2.5", "unit": "kg" },
            "certificate_reference": "CERT-MASS-1",
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "dispose first: {disposed}");
    assert_eq!(
        disposed["dispositions"][0]["weight"]["weight_ng"],
        json!("2500000000000")
    );
    assert_eq!(disposed["dispositions"][0]["weight"]["unit"], json!("kg"));
    assert_eq!(disposed["dispositions"][0]["weight_g"], json!(2500));
    assert_eq!(disposed["lines"][0]["disposed_weight_g"], json!(2500));

    let (status, disposed_legacy) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/dispositions"),
        json!({
            "line_id": second_line_id,
            "pathway": "destroyed",
            "partner_name": "Destroy Co",
            "disposed_at": today,
            "weight_g": 2500,
            "certificate_reference": "CERT-MASS-2",
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "dispose second: {disposed_legacy}");
    assert_eq!(
        disposed_legacy["balance"]["remaining"]["weight_ng"],
        json!("0")
    );

    let (status, closed) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/close"),
        json!({ "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "close intake: {closed}");
    assert_eq!(closed["intake"]["status"], json!("closed"));

    let (status, list) = get(&app, &token, "/api/v1/ewaste/intakes").await;
    assert_eq!(status, 200, "intake list: {list}");
    assert_eq!(list[0]["total_in"]["weight_ng"], json!("5000000000000"));
    assert_eq!(list[0]["total_in"]["unit"], json!("kg"));
    assert_eq!(list[0]["total_in"]["value"], json!("5"));
    assert_eq!(list[0]["total_in_g"], json!(5000));
    assert_eq!(list[0]["remaining_g"], json!(0));
}

#[tokio::test]
async fn ewaste_accepts_the_legacy_huge_gram_range_and_clears_it() {
    let (_state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([47; 32])).await;
    let slug = format!("mass-ewaste-wide-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Mass Huge Ewaste Co", &slug).await;

    let (status, client) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/clients",
        json!({ "name": "Heavy Client", "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "client: {client}");
    let client_id = id_of(&client, "/id");

    let (status, intake) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/ewaste/intakes",
        json!({
            "client_id": client_id,
            "reference": "EW-HUGE",
            "received_by_name": "Dana",
            "idempotency_key": key(),
            "lines": [{
                "line_kind": "lot",
                "category": "Batteries",
                "weight_g": 10_000_000_000i64,
                "quantity": 1,
            }],
        }),
    )
    .await;
    assert_eq!(status, 200, "huge intake: {intake}");
    let intake_id = id_of(&intake, "/intake/id");
    let first_line_id = id_of(&intake, "/lines/0/id");
    assert_eq!(intake["lines"][0]["weight_g"], json!(10_000_000_000i64));
    assert_eq!(
        intake["lines"][0]["weight"]["weight_ng"],
        json!("10000000000000000000")
    );

    let (status, second) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/lines"),
        json!({
            "line_kind": "lot",
            "category": "Batteries",
            "weight": { "weight_ng": "10000000000000000000" },
            "quantity": 1,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "second huge line: {second}");
    let second_line_id = id_of(&second, "/lines/1/id");
    assert_eq!(second["lines"][1]["weight_g"], json!(10_000_000_000i64));

    let today = chrono::Utc::now().date_naive().to_string();
    let (status, disposed) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/dispositions"),
        json!({
            "line_id": first_line_id,
            "pathway": "returned_to_client",
            "disposed_at": today,
            "weight_g": 10_000_000_000i64,
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "legacy huge disposition: {disposed}");
    assert_eq!(
        disposed["dispositions"][0]["weight"]["weight_ng"],
        json!("10000000000000000000")
    );
    assert_eq!(
        disposed["dispositions"][0]["weight_g"],
        json!(10_000_000_000i64)
    );

    let (status, disposed_new) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/dispositions"),
        json!({
            "line_id": second_line_id,
            "pathway": "returned_to_client",
            "disposed_at": today,
            "weight": { "weight_ng": "10000000000000000000" },
            "idempotency_key": key(),
        }),
    )
    .await;
    assert_eq!(status, 200, "canonical huge disposition: {disposed_new}");
    assert_eq!(
        disposed_new["balance"]["remaining"]["weight_ng"],
        json!("0")
    );

    let (status, closed) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        &format!("/api/v1/ewaste/intakes/{intake_id}/close"),
        json!({ "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "close huge intake: {closed}");
}

#[tokio::test]
async fn legacy_ewaste_replay_payload_upgrades_to_the_mass_shape() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([48; 32])).await;
    let slug = format!("mass-ewaste-replay-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Mass Replay Co", &slug).await;

    let (status, client) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/clients",
        json!({ "name": "Replay Client", "idempotency_key": key() }),
    )
    .await;
    assert_eq!(status, 200, "client: {client}");
    let client_id = id_of(&client, "/id");

    let replay_key = key();
    let request = json!({
        "client_id": client_id,
        "reference": "EW-REPLAY",
        "received_by_name": "Dana",
        "idempotency_key": replay_key,
        "lines": [{
            "line_kind": "lot",
            "category": "Phones",
            "weight_g": 5,
            "quantity": 1,
        }],
    });
    let (status, created) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/ewaste/intakes",
        request.clone(),
    )
    .await;
    assert_eq!(status, 200, "created: {created}");

    // Simulate a response stored by the previous binary: gram-only detail
    // shape without the additive mass views.
    let stored_text: String =
        sqlx::query_scalar("SELECT response::text FROM idempotency_keys WHERE key = $1")
            .bind(&replay_key)
            .fetch_one(&state.pool)
            .await
            .expect("stored replay");
    let mut stored: Value = serde_json::from_str(&stored_text).expect("stored json");
    for line in stored["lines"].as_array_mut().expect("lines") {
        let line = line.as_object_mut().expect("line object");
        line.remove("weight");
        line.remove("disposed_weight");
        line.remove("remaining_weight");
    }
    for disposition in stored["dispositions"].as_array_mut().expect("dispositions") {
        disposition
            .as_object_mut()
            .expect("disposition")
            .remove("weight");
    }
    let balance = stored["balance"].as_object_mut().expect("balance");
    balance.remove("total_in");
    balance.remove("total_out");
    balance.remove("remaining");
    for pathway in balance["by_pathway"].as_array_mut().expect("by_pathway") {
        pathway.as_object_mut().expect("pathway").remove("weight");
    }
    sqlx::query("UPDATE idempotency_keys SET response = $1::jsonb WHERE key = $2")
        .bind(&stored)
        .bind(&replay_key)
        .execute(&state.pool)
        .await
        .expect("rewrite stored replay");

    let (status, replayed) = mutate(
        &app,
        &token,
        axum::http::Method::POST,
        "/api/v1/ewaste/intakes",
        request,
    )
    .await;
    assert_eq!(status, 200, "legacy replay: {replayed}");
    assert_eq!(replayed["lines"][0]["weight_g"], json!(5));
    assert_eq!(
        replayed["lines"][0]["weight"]["weight_ng"],
        json!("5000000000")
    );
    assert_eq!(replayed["lines"][0]["weight"]["unit"], json!("g"));
    assert_eq!(
        replayed["lines"][0]["remaining_weight"]["weight_ng"],
        json!("5000000000")
    );
    assert_eq!(
        replayed["balance"]["total_in"]["weight_ng"],
        json!("5000000000")
    );
    assert_eq!(replayed["balance"]["total_in_g"], json!(5));
    assert_eq!(replayed["mutation"]["idempotency_key"], json!(replay_key));
}
