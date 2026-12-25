//! Consuming stock puts money on the job, through the REAL router.
//!
//! Pins the row's acceptance:
//! 1. 100 units at 0.02 against a ticket write one 2.00 cost line, drop the
//!    shelf by 100, and offer the charge to the invoice run; the movement and
//!    the line cite each other.
//! 2. The project rollup shows the same line and amount.
//! 3. A zero-rated consumption moves the shelf and writes no line, so the job's
//!    costs are unchanged.
//! 4. A reversal restores the shelf and nets the line; a second reversal is a
//!    typed 409.
//! 5. A serialized consumption names the unit on its line.

use crate::common::{auth, body_json, boot_with, register_org_token, send_headers as send};
use axum::Router;
use serde_json::{json, Value};
use uuid::Uuid;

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

async fn get(app: &Router, token: &str, path: &str) -> Value {
    let response = send(app, axum::http::Method::GET, path, &[auth(token)], None).await;
    body_json(response).await
}

/// The shelf level for one item at one location, scoped to the fixture org.
async fn shelf(pool: &sqlx::PgPool, org_id: Uuid, item_id: Uuid) -> i64 {
    sqlx::query_scalar!(
        r#"SELECT qty_milli FROM stock_levels
            WHERE org_id = $1 AND stock_item_id = $2"#,
        org_id,
        item_id,
    )
    .fetch_one(pool)
    .await
    .expect("the item has a level")
}

#[tokio::test]
async fn consuming_bills_the_job_and_reverses_both_sides() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([41; 32])).await;
    let slug = format!("consume-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Consume Co", &slug).await;

    // A project with a budget, a task, and the ticket promoted from that task:
    // the ticket is linked to the project, so the rollup can see its costs.
    let (status, project) = post(
        &app,
        &token,
        "/api/v1/projects",
        json!({
            "name": "Consume a part",
            "budget_minor": 500_000,
            "currency": "USD",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "project");
    let project_id = project["id"].as_str().unwrap().to_string();
    let (status, task) = post(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/tasks"),
        json!({
            "title": "Install the patch panel",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "task");
    let task_id = task["id"].as_str().unwrap().to_string();
    let (status, promoted) = post(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/tasks/{task_id}/promote"),
        json!({ "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "promote: {promoted}");
    let ticket_id = promoted["ticket_id"].as_str().unwrap().to_string();

    // The fixture's org, resolved once from the project it just created, so
    // every direct assertion below is scoped like a product read.
    let org_id: Uuid = sqlx::query_scalar!(
        r#"SELECT org_id FROM projects WHERE id = $1"#,
        Uuid::parse_str(&project_id).unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("the project has an org");

    let (status, item) = post(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Patch cable",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 2,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "item");
    let item_id = item["id"].as_str().unwrap().to_string();
    let item_uuid: Uuid = item_id.parse().unwrap();
    let (status, location) = post(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf", "kind": "warehouse", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "location");
    let location_id = location["id"].as_str().unwrap().to_string();
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 200_000,
            "unit_cost_minor": 2,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive");
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 200_000);

    // The rollup starts empty for this project.
    let rollup = get(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/cost-rollup"),
    )
    .await;
    assert_eq!(rollup["ticket_cost_base_minor"], json!(0));

    // A ticket id from nowhere is not a ticket to bill.
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": Uuid::now_v7(),
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 404, "an unknown ticket is refused");

    let (status, billed) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 100_000,
            "ticket_id": ticket_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "consume: {billed}");
    assert_eq!(billed["movement"]["cost_minor"], json!(2));
    let movement_uuid: Uuid = billed["movement"]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 100_000);

    let lines = get(
        &app,
        &token,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines"),
    )
    .await;
    let rows = lines.as_array().expect("cost lines");
    assert_eq!(rows.len(), 1, "one consumption, one line");
    let line = &rows[0];
    assert_eq!(line["billable"], json!(true));
    assert_eq!(line["quantity"], json!(100.0));
    assert_eq!(line["unit_cost_minor"], json!(2));
    assert_eq!(line["kind"], json!("parts"));
    assert_eq!(line["org_id"], json!(org_id));
    let line_uuid: Uuid = line["id"].as_str().unwrap().parse().unwrap();

    // The mutual citation is a row-level fact: the line names the movement as
    // its source, and the append-only movement names the line it wrote.
    let cited = sqlx::query!(
        r#"SELECT source_kind, source_id FROM ticket_cost_lines
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        line_uuid,
    )
    .fetch_one(&state.pool)
    .await
    .expect("the line names its source");
    assert_eq!(cited.source_kind.as_deref(), Some("stock_movement"));
    assert_eq!(cited.source_id, Some(movement_uuid));
    let linked = sqlx::query_scalar!(
        r#"SELECT ticket_cost_line_id FROM stock_movements
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        movement_uuid,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(linked, Some(line_uuid));

    // The ledger read names whether this use can still be reversed.
    let ledger = get(
        &app,
        &token,
        &format!("/api/v1/stock-items/{item_id}/movements"),
    )
    .await;
    let original_row = ledger
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(movement_uuid.to_string()))
        .expect("the consumption is on the item ledger");
    assert_eq!(original_row["can_reverse"], json!(true));
    assert_eq!(original_row["cost_line_invoiced"], json!(false));
    assert_eq!(original_row["cost_line_credited"], json!(false));
    assert!(original_row["reversed_by_movement_id"].is_null());
    assert!(original_row["reverses_movement_id"].is_null());
    let ticket_ledger = get(
        &app,
        &token,
        &format!("/api/v1/tickets/{ticket_id}/stock-movements"),
    )
    .await;
    let ticket_row = ticket_ledger
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(movement_uuid.to_string()))
        .expect("the consumption is on the ticket ledger");
    assert_eq!(ticket_row["can_reverse"], json!(true));

    // The charge is offered to the invoice run, and the project sees it too.
    let candidates = get(&app, &token, "/api/v1/invoice-candidates").await;
    let offered = |body: &Value| {
        body.as_array()
            .unwrap()
            .iter()
            .filter(|row| row["ticket_id"] == json!(ticket_id))
            .count()
    };
    assert_eq!(offered(&candidates), 1, "the charge is billable");
    let rollup = get(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/cost-rollup"),
    )
    .await;
    assert_eq!(rollup["ticket_cost_base_minor"], json!(200));
    let rollup_lines = rollup["ticket_cost_lines"].as_array().unwrap();
    assert_eq!(rollup_lines.len(), 1);
    assert_eq!(rollup_lines[0]["line_id"], json!(line_uuid));
    assert_eq!(rollup_lines[0]["amount_minor"], json!(200));

    // Zero-rated: the shelf still moves and the job's costs do not change.
    let (status, free) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "billable": false,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "zero-rated consume");
    assert_eq!(free["movement"]["cost_minor"], json!(2), "the cost is kept");
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 99_000);
    let free_movement: Uuid = free["movement"]["id"].as_str().unwrap().parse().unwrap();
    let free_line = sqlx::query_scalar!(
        r#"SELECT ticket_cost_line_id FROM stock_movements
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        free_movement,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(free_line, None, "a zero-rated use writes no line");
    let after_free = get(
        &app,
        &token,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines"),
    )
    .await;
    assert_eq!(
        after_free.as_array().unwrap().len(),
        1,
        "the job's costs are unchanged"
    );

    let rollup = get(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/cost-rollup"),
    )
    .await;
    assert_eq!(
        rollup["ticket_cost_base_minor"],
        json!(200),
        "a zero-rated use leaves the project total alone"
    );

    // A reason longer than the limit is refused before anything moves.
    let (status, too_long) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{movement_uuid}/reverse"),
        json!({
            "reason": "x".repeat(401),
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 422, "over-long reversal reason: {too_long}");
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 99_000);

    // Reversal: shelf back, line negated, and only once.
    let (status, reversed) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{movement_uuid}/reverse-recorded"),
        json!({
            "reason": "wrong quantity recorded",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "reverse: {reversed}");
    assert_eq!(reversed["movement"]["kind"], json!("consume_reverse"));
    assert_eq!(reversed["movement"]["qty_milli"], json!(100_000));
    assert_eq!(reversed["movement"]["cost_minor"], json!(2));
    let reversal_note = reversed["movement"]["note"].as_str().unwrap_or_default();
    assert!(
        reversal_note.contains("wrong quantity recorded"),
        "note: {reversal_note}"
    );
    let reversal_id = reversed["movement"]["id"].as_str().unwrap().to_string();
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 199_000);

    // The reason is recorded in the audit trail, and the original row now
    // reports its reversal and refuses the action.
    let audit_reason: Option<String> = sqlx::query_scalar!(
        r#"SELECT detail->>'reason' FROM audit_events
            WHERE org_id = $1 AND action = 'stock.consume_reverse'
            ORDER BY occurred_at DESC, id DESC LIMIT 1"#,
        org_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("reversal audit row");
    assert_eq!(audit_reason.as_deref(), Some("wrong quantity recorded"));
    let outbox_payload: Value = sqlx::query_scalar!(
        r#"SELECT payload AS "payload!" FROM outbox_events
            WHERE org_id = $1 AND event_type = 'stock.movement_recorded'
              AND entity_id = $2"#,
        org_id,
        &reversal_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("reversal outbox event");
    assert_eq!(
        outbox_payload["movement"]["note"],
        json!(format!("reversal of movement {movement_uuid}")),
        "the org-wide event carries a generated reference, not the operator's reason"
    );
    assert!(
        !outbox_payload
            .to_string()
            .contains("wrong quantity recorded"),
        "free-text reason stays off the org-wide stream"
    );
    let stored_note: Option<String> = sqlx::query_scalar!(
        r#"SELECT note FROM stock_movements WHERE org_id = $1 AND id = $2"#,
        org_id,
        reversal_id.parse::<Uuid>().unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("stored reversal note");
    assert_eq!(
        stored_note.as_deref(),
        Some(format!("reversal of movement {movement_uuid}").as_str()),
        "the backward-compatible movement note carries only the reference"
    );
    let stored_reason: Option<String> = sqlx::query_scalar!(
        r#"SELECT reason FROM stock_reversal_reasons WHERE org_id = $1 AND movement_id = $2"#,
        org_id,
        reversal_id.parse::<Uuid>().unwrap(),
    )
    .fetch_optional(&state.pool)
    .await
    .expect("stored reversal reason");
    assert_eq!(
        stored_reason.as_deref(),
        Some("wrong quantity recorded"),
        "the reason lives in the parent-authorized reversal reason table"
    );
    let ledger = get(
        &app,
        &token,
        &format!("/api/v1/stock-items/{item_id}/movements"),
    )
    .await;
    let rows = ledger.as_array().unwrap();
    let original_row = rows
        .iter()
        .find(|row| row["id"] == json!(movement_uuid.to_string()))
        .unwrap();
    assert_eq!(original_row["can_reverse"], json!(false));
    assert_eq!(original_row["reversed_by_movement_id"], json!(reversal_id));
    let reversal_row = rows
        .iter()
        .find(|row| row["id"] == json!(reversal_id))
        .expect("the reversal is on the ledger");
    assert_eq!(
        reversal_row["reverses_movement_id"],
        json!(movement_uuid.to_string())
    );
    assert_eq!(reversal_row["can_reverse"], json!(false));
    assert!(
        reversal_row["note"]
            .as_str()
            .is_some_and(|note| note.contains("wrong quantity recorded")),
        "a parent-authorized ledger read still shows the recorded reason"
    );

    let lines = get(
        &app,
        &token,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines"),
    )
    .await;
    let rows = lines.as_array().unwrap();
    assert_eq!(rows.len(), 2, "one billable use and its reversal");
    assert_eq!(
        rows.iter()
            .filter(|row| row["quantity"] == json!(-100.0))
            .count(),
        1,
        "the reversal is the one negative line"
    );
    let net: f64 = rows
        .iter()
        .map(|row| row["quantity"].as_f64().unwrap() * row["unit_cost_minor"].as_f64().unwrap())
        .sum();
    assert_eq!(net, 0.0, "the reversal takes the charge back off the job");
    assert!(
        rows.iter().all(|row| row["billable"] == json!(false)),
        "nothing is left to invoice"
    );
    let candidates = get(&app, &token, "/api/v1/invoice-candidates").await;
    assert_eq!(
        offered(&candidates),
        0,
        "a reversed consumption cannot be invoiced"
    );
    let rollup = get(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/cost-rollup"),
    )
    .await;
    assert_eq!(
        rollup["ticket_cost_base_minor"],
        json!(0),
        "the project total returns to where it was"
    );

    // A negative line is an offset, not a charge.
    let negative_id = rows
        .iter()
        .find(|row| row["quantity"] == json!(-100.0))
        .and_then(|row| row["id"].as_str())
        .expect("the reversal line");
    let patch = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines/{negative_id}"),
        &[auth(&token)],
        Some(json!({ "billable": true, "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(
        patch.status().as_u16(),
        409,
        "a reversal offset cannot be billed"
    );

    let patch_sign = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines/{negative_id}"),
        &[auth(&token)],
        Some(json!({ "quantity": 100.0, "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(
        patch_sign.status().as_u16(),
        409,
        "a reversal offset must stay negative"
    );

    let patch_original = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines/{line_uuid}"),
        &[auth(&token)],
        Some(json!({ "billable": true, "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(
        patch_original.status().as_u16(),
        409,
        "a reversed charge cannot be made billable again"
    );

    let (status, again) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{movement_uuid}/reverse"),
        json!({ "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 409, "a consumption reverses once");
    assert_eq!(
        again["error"]["reason"],
        json!("consumption_already_reversed"),
        "the repeat is the typed conflict"
    );
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 199_000);

    // A same-key retry replays the original response instead of failing.
    let key = Uuid::now_v7().to_string();
    let (status, first) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "idempotency_key": key,
        }),
    )
    .await;
    assert_eq!(status, 200, "fresh consumption");
    let (status, replay) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "idempotency_key": key,
        }),
    )
    .await;
    assert_eq!(status, 200, "replay");
    assert_eq!(replay["movement"]["id"], first["movement"]["id"]);
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 198_000);

    // The consumed charge is not deletable; the reversal is its undo.
    let delete = send(
        &app,
        axum::http::Method::DELETE,
        &format!(
            "/api/v1/tickets/{ticket_id}/cost-lines/{}",
            rows[0]["id"].as_str().unwrap()
        ),
        &[auth(&token)],
        None,
    )
    .await;
    assert_eq!(
        delete.status().as_u16(),
        409,
        "a stock-sourced line is not deleted"
    );

    // A zero-rated use reverses through the same action and writes no line.
    let lines_before = get(
        &app,
        &token,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines"),
    )
    .await
    .as_array()
    .unwrap()
    .len();
    let (status, free_reversed) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{free_movement}/reverse"),
        json!({
            "reason": "not actually used",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "zero-rated reversal: {free_reversed}");
    assert_eq!(free_reversed["movement"]["kind"], json!("consume_reverse"));
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 199_000);
    let lines_after = get(
        &app,
        &token,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines"),
    )
    .await
    .as_array()
    .unwrap()
    .len();
    assert_eq!(
        lines_after, lines_before,
        "a zero-rated reversal has no cost line to offset"
    );
}

#[tokio::test]
async fn serialized_consumption_names_the_unit_on_the_line() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([42; 32])).await;
    let slug = format!("consume-sn-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Serial Co", &slug).await;

    let (status, item) = post(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Switch",
            "kind": "serialized",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 90_000,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "item");
    let item_id = item["id"].as_str().unwrap().to_string();
    let (status, location) = post(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf", "kind": "warehouse", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "location");
    let location_id = location["id"].as_str().unwrap().to_string();
    let (status, received) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "unit_cost_minor": 90_000,
            "serial_numbers": ["SW-0042"],
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive: {received}");
    let serial_id = received["movement"]["serial_id"]
        .as_str()
        .expect("the receive names its serial")
        .to_string();

    let boards = get(&app, &token, "/api/v1/boards").await;
    let board_id = boards[0]["id"].as_str().unwrap().to_string();
    let (status, ticket) = post(
        &app,
        &token,
        "/api/v1/tickets",
        json!({
            "board_id": board_id,
            "title": "Install the switch",
            "priority": "p3",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "ticket");
    let ticket_id = ticket["id"].as_str().unwrap().to_string();

    let (status, consumed) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "serial_id": serial_id,
            "ticket_id": ticket_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "consume: {consumed}");
    let lines = get(
        &app,
        &token,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines"),
    )
    .await;
    let rows = lines.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let description = rows[0]["description"].as_str().unwrap();
    assert!(
        description.contains("SN SW-0042"),
        "the line names the unit: {description}"
    );
    assert_eq!(rows[0]["quantity"], json!(1.0));
    assert_eq!(rows[0]["unit_cost_minor"], json!(90_000));
    let org_id: Uuid = rows[0]["org_id"].as_str().unwrap().parse().unwrap();
    let movement_id = consumed["movement"]["id"].as_str().unwrap().to_string();
    let serial_uuid: Uuid = serial_id.parse().unwrap();

    // The reversal puts the unit back in stock at the shelf.
    let (status, _) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{movement_id}/reverse"),
        json!({ "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "serialized reversal");
    let serial = sqlx::query!(
        r#"SELECT status, location_id FROM stock_serials WHERE org_id = $1 AND id = $2"#,
        org_id,
        serial_uuid,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(serial.status, "in_stock");
    assert_eq!(
        serial.location_id,
        Some(Uuid::parse_str(&location_id).unwrap())
    );

    // A unit that came back another way is not restored twice: consume it,
    // receive it again, then reverse — the custody check refuses.
    let (status, second) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "serial_id": serial_id,
            "ticket_id": ticket_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "consume again");
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "unit_cost_minor": 90_000,
            "serial_numbers": ["SW-0042"],
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "received elsewhere");
    let second_movement = second["movement"]["id"].as_str().unwrap().to_string();
    let ledger = get(
        &app,
        &token,
        &format!("/api/v1/stock-items/{item_id}/movements"),
    )
    .await;
    let moved_row = ledger
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(second_movement))
        .expect("the second consumption is on the ledger");
    assert_eq!(
        moved_row["can_reverse"],
        json!(false),
        "a unit received again is not reversible from the old consumption"
    );
    let (status, conflict) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{second_movement}/reverse"),
        json!({ "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 409, "the unit moved since: {conflict}");
}

#[tokio::test]
async fn a_billable_use_needs_a_stocked_cost() {
    let (_state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([43; 32])).await;
    let slug = format!("consume-cost-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Cost Co", &slug).await;

    let (status, item) = post(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Unknown part",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "item");
    let item_id = item["id"].as_str().unwrap().to_string();
    let (status, location) = post(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf", "kind": "warehouse", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "location");
    let location_id = location["id"].as_str().unwrap().to_string();
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 10_000,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive without a cost");

    let boards = get(&app, &token, "/api/v1/boards").await;
    let board_id = boards[0]["id"].as_str().unwrap().to_string();
    let (status, ticket) = post(
        &app,
        &token,
        "/api/v1/tickets",
        json!({
            "board_id": board_id,
            "title": "Use an unpriced part",
            "priority": "p3",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "ticket");
    let ticket_id = ticket["id"].as_str().unwrap().to_string();

    let (status, refusal) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 409, "a billable use needs a cost: {refusal}");

    // Zero-rated has no line to price, so the shelf move is allowed.
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "billable": false,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "zero-rated needs no cost");
}

#[tokio::test]
async fn a_dispatcher_sees_no_money_in_a_consumption() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([44; 32])).await;
    let slug = format!("consume-mask-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Mask Co", &slug).await;

    let (status, item) = post(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Patch cable",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 2,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "item");
    let item_id = item["id"].as_str().unwrap().to_string();
    let (status, location) = post(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf", "kind": "warehouse", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "location");
    let location_id = location["id"].as_str().unwrap().to_string();
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 10_000,
            "unit_cost_minor": 2,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive");
    let boards = get(&app, &token, "/api/v1/boards").await;
    let board_id = boards[0]["id"].as_str().unwrap().to_string();
    let (status, ticket) = post(
        &app,
        &token,
        "/api/v1/tickets",
        json!({
            "board_id": board_id,
            "title": "Use a cable",
            "priority": "p3",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "ticket");
    let ticket_id = ticket["id"].as_str().unwrap().to_string();

    // A dispatcher has commercial edit but no financial read.
    let email = format!("dispatcher-{}@example.test", Uuid::now_v7().simple());
    let invite = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/users",
        &[auth(&token)],
        Some(json!({
            "email": email,
            "display_name": "Desk",
            "role": "dispatcher",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(invite.status().as_u16(), 200, "invite");
    let setup_token = body_json(invite).await["invite"]["setup_token"]
        .as_str()
        .unwrap()
        .to_string();
    let accept = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/org/users/accept-invite",
        &[],
        Some(json!({ "token": setup_token, "password": "another-correct-horse" })),
    )
    .await;
    assert_eq!(accept.status().as_u16(), 200, "accept");
    let desk = body_json(accept).await["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = post(
        &app,
        &desk,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "dispatcher consumes: {body}");
    assert!(body["movement"]["cost_minor"].is_null(), "cost is masked");
    assert!(
        body["mutation"]["after"]["cost_minor"].is_null(),
        "the mutation snapshot is masked"
    );
    assert!(
        body["mutation"]["after"]["base_cost_minor"].is_null(),
        "the base amount is masked"
    );

    let response = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/tickets/{ticket_id}/cost-lines"),
        &[auth(&desk)],
        None,
    )
    .await;
    assert_eq!(
        response.status().as_u16(),
        403,
        "reading money needs the permission"
    );
    let _ = &state;
}

/// The lock order every leg uses: serial (when there is one), then the item,
/// then the level rows. A concurrent receipt or withdrawal must not be able to
/// close a cycle and deadlock the ledger.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_movements_keep_one_lock_order() {
    let (_state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([45; 32])).await;
    let slug = format!("consume-lock-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Lock Co", &slug).await;

    let (status, item) = post(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Lock cable",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 2,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "item");
    let item_id = item["id"].as_str().unwrap().to_string();
    let (status, location) = post(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf", "kind": "warehouse", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "location");
    let location_id = location["id"].as_str().unwrap().to_string();
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 50_000,
            "unit_cost_minor": 2,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive");
    let boards = get(&app, &token, "/api/v1/boards").await;
    let board_id = boards[0]["id"].as_str().unwrap().to_string();
    let (status, ticket) = post(
        &app,
        &token,
        "/api/v1/tickets",
        json!({
            "board_id": board_id,
            "title": "Concurrent use",
            "priority": "p3",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "ticket");
    let ticket_id = ticket["id"].as_str().unwrap().to_string();

    let consume_a = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    );
    let receive_b = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "unit_cost_minor": 3,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    );
    let consume_c = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    );
    let joined = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(consume_a, receive_b, consume_c)
    })
    .await
    .expect("no deadlock: every leg finished");
    for (status, body) in [joined.0, joined.1, joined.2] {
        assert_eq!(status, 200, "every leg lands: {body}");
    }

    // A serialized unit takes the serial lock before the item lock, the same
    // order a ship-out takes; the pair must resolve, not deadlock.
    let (status, serial_item) = post(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Lock switch",
            "kind": "serialized",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 90_000,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "serial item");
    let serial_item_id = serial_item["id"].as_str().unwrap().to_string();
    let (status, received) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": serial_item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "unit_cost_minor": 90_000,
            "serial_numbers": ["LOCK-1"],
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "serial receive");
    let serial_id = received["movement"]["serial_id"]
        .as_str()
        .unwrap()
        .to_string();

    let consume_serial = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": serial_item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "serial_id": serial_id,
            "ticket_id": ticket_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    );
    let ship_serial = post(
        &app,
        &token,
        "/api/v1/stock/ship-out",
        json!({
            "item_id": serial_item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "serial_id": serial_id,
            "ticket_id": ticket_id,
            "carrier": "UPS",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    );
    let pair = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        tokio::join!(consume_serial, ship_serial)
    })
    .await
    .expect("no deadlock between a use and a ship-out of one unit");
    let statuses = [pair.0 .0, pair.1 .0];
    assert!(
        (statuses[0] == 200 && statuses[1] == 409) || (statuses[0] == 409 && statuses[1] == 200),
        "exactly one withdrawal of the unit wins: {statuses:?} {:?} {:?}",
        pair.0 .1,
        pair.1 .1
    );
}

/// A direct project stock draw writes the same parts cost line as a ticket
/// draw, but on the project parent: it rolls up on the project, appears in
/// the candidate feed, bills only under the project's linked contract, is
/// found by contract-mismatch refusal and credit-note lookup, reverses once,
/// and the movement trigger survives deleting the parent row.
#[tokio::test]
async fn direct_project_draw_rolls_up_bills_and_reverses_once() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([45; 32])).await;
    let slug = format!("proj-draw-{}", Uuid::now_v7().simple());
    let token = register_org_token(&app, "Project Draw Co", &slug).await;

    let (status, client) = post(
        &app,
        &token,
        "/api/v1/clients",
        json!({
            "name": "Acme Project Client",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "client: {client}");
    let client_id = client["id"].as_str().unwrap().to_string();
    let (status, client2) = post(
        &app,
        &token,
        "/api/v1/clients",
        json!({
            "name": "Other Client",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "second client: {client2}");
    let client2_id = client2["id"].as_str().unwrap().to_string();

    let make_contract = |number: String| {
        let app = &app;
        let token = &token;
        let client_id = client_id.clone();
        async move {
            post(
                app,
                token,
                "/api/v1/contracts",
                json!({
                    "client_id": client_id,
                    "number": number,
                    "name": "Project agreement",
                    "contract_type": "time_and_materials",
                    "status": "active",
                    "currency": "USD",
                    "effective_from": "2020-01-01",
                    "hourly_rate_minor": 15_000,
                    "idempotency_key": Uuid::now_v7().to_string(),
                }),
            )
            .await
        }
    };
    let (status, contract) = make_contract(format!("C-{}", Uuid::now_v7().simple())).await;
    assert_eq!(status, 200, "contract: {contract}");
    let contract_id = contract["id"].as_str().unwrap().to_string();
    let (status, contract2) = make_contract(format!("C-{}", Uuid::now_v7().simple())).await;
    assert_eq!(status, 200, "second contract: {contract2}");
    let contract2_id = contract2["id"].as_str().unwrap().to_string();

    let (status, project) = post(
        &app,
        &token,
        "/api/v1/projects",
        json!({
            "name": "Direct draw project",
            "client_id": client_id,
            "budget_minor": 500_000,
            "currency": "USD",
            "billing_contract_id": contract_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "project: {project}");
    let project_id = project["id"].as_str().unwrap().to_string();
    let project_uuid: Uuid = project_id.parse().unwrap();
    let org_id: Uuid =
        sqlx::query_scalar!(r#"SELECT org_id FROM projects WHERE id = $1"#, project_uuid,)
            .fetch_one(&state.pool)
            .await
            .expect("project org");

    // A project with no linked contract stays rollup-only.
    let (status, loose_project) = post(
        &app,
        &token,
        "/api/v1/projects",
        json!({
            "name": "Rollup-only project",
            "client_id": client_id,
            "currency": "USD",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "loose project: {loose_project}");
    let loose_project_id = loose_project["id"].as_str().unwrap().to_string();

    let (status, item) = post(
        &app,
        &token,
        "/api/v1/stock-items",
        json!({
            "name": "Patch cable",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 2,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "item");
    let item_id = item["id"].as_str().unwrap().to_string();
    let item_uuid: Uuid = item_id.parse().unwrap();
    let (status, location) = post(
        &app,
        &token,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf", "kind": "warehouse", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "location");
    let location_id = location["id"].as_str().unwrap().to_string();
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 400_000,
            "unit_cost_minor": 2,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive");

    // Both parents is a validation error before anything writes.
    let boards = get(&app, &token, "/api/v1/boards").await;
    let board_id = boards[0]["id"].as_str().unwrap().to_string();
    let (status, ticket) = post(
        &app,
        &token,
        "/api/v1/tickets",
        json!({
            "board_id": board_id,
            "title": "Two parents",
            "client_id": client_id,
            "priority": "p3",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "ticket");
    let ticket_id = ticket["id"].as_str().unwrap().to_string();
    let (status, both) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "ticket_id": ticket_id,
            "project_id": project_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 422, "both parents refused: {both}");
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 400_000);

    // Unknown project is invisible.
    let (status, _) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1000,
            "project_id": Uuid::now_v7(),
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 404, "unknown project refused");

    // The direct draw.
    let (status, billed) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 100_000,
            "project_id": project_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "direct project consume: {billed}");
    assert_eq!(billed["movement"]["project_id"], json!(project_id));
    assert_eq!(billed["movement"]["ticket_id"], Value::Null);
    assert_eq!(billed["movement"]["cost_minor"], json!(2));
    let movement_uuid: Uuid = billed["movement"]["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(shelf(&state.pool, org_id, item_uuid).await, 300_000);

    let line = sqlx::query!(
        r#"SELECT id, ticket_id, project_id, source_kind, source_id, description
             FROM ticket_cost_lines
            WHERE org_id = $1 AND project_id = $2 AND source_kind = 'stock_movement'"#,
        org_id,
        project_uuid,
    )
    .fetch_one(&state.pool)
    .await
    .expect("the direct line exists");
    assert_eq!(line.ticket_id, None);
    assert_eq!(line.project_id, Some(project_uuid));
    assert_eq!(line.source_id, Some(movement_uuid));
    let line_id = line.id;
    assert!(line.description.contains("Consumed Patch cable"));
    let movement_row = sqlx::query!(
        r#"SELECT ticket_id, project_id, ticket_cost_line_id
             FROM stock_movements WHERE org_id = $1 AND id = $2"#,
        org_id,
        movement_uuid,
    )
    .fetch_one(&state.pool)
    .await
    .expect("movement row");
    assert_eq!(movement_row.ticket_id, None);
    assert_eq!(movement_row.project_id, Some(project_uuid));
    assert_eq!(movement_row.ticket_cost_line_id, Some(line_id));

    // The project rollup shows the direct line.
    let rollup = get(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/cost-rollup"),
    )
    .await;
    assert_eq!(rollup["ticket_cost_base_minor"], json!(200));
    let rollup_lines = rollup["ticket_cost_lines"].as_array().unwrap();
    assert_eq!(rollup_lines.len(), 1);
    assert_eq!(rollup_lines[0]["line_id"], json!(line_id));
    assert_eq!(rollup_lines[0]["project_id"], json!(project_id));
    assert_eq!(rollup_lines[0]["ticket_id"], Value::Null);
    assert_eq!(rollup_lines[0]["amount_minor"], json!(200));
    assert_eq!(
        rollup_lines[0]["stock_movement_id"],
        json!(movement_uuid.to_string())
    );
    assert_eq!(rollup_lines[0]["can_reverse"], json!(true));
    assert_eq!(rollup_lines[0]["cost_line_invoiced"], json!(false));
    assert_eq!(rollup_lines[0]["cost_line_credited"], json!(false));

    // The v1 candidate feed stays ticket-only; direct project lines appear in
    // the separate project candidate feed with the project identity.
    let ticket_candidates = get(&app, &token, "/api/v1/invoice-candidates").await;
    assert!(
        ticket_candidates
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["line_id"] != json!(line_id)),
        "v1 ticket candidates do not carry a direct project draw"
    );
    let candidates = get(&app, &token, "/api/v1/project-invoice-candidates").await;
    let row = candidates
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["line_id"] == json!(line_id))
        .expect("direct project line is a project candidate");
    assert!(row.get("ticket_id").is_none());
    assert_eq!(row["project_id"], json!(project_id));
    assert_eq!(row["project_name"], json!("Direct draw project"));
    assert_eq!(row["client_id"], json!(client_id));

    // A different contract refuses the direct line.
    let bill = |contract: String, line_id: Uuid, key: String| {
        let app = &app;
        let token = &token;
        async move {
            post(
                app,
                token,
                "/api/v1/invoice-candidates/bill",
                json!({
                    "contract_id": contract,
                    "cost_line_ids": [line_id],
                    "expense_ids": [],
                    "due_on": "2030-01-01",
                    "idempotency_key": key,
                }),
            )
            .await
        }
    };
    let (status, refused) = bill(contract2_id.clone(), line_id, Uuid::now_v7().to_string()).await;
    assert_eq!(status, 409, "contract mismatch refused: {refused}");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("linked contract"),
        "the refusal names the contract rule: {refused}"
    );

    // Repeating a candidate id in one request is refused before any line is
    // collected or marked billed.
    let (status, duplicated) = post(
        &app,
        &token,
        "/api/v1/invoice-candidates/bill",
        json!({
            "contract_id": contract_id,
            "cost_line_ids": [line_id, line_id],
            "expense_ids": [],
            "due_on": "2030-01-01",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 409, "duplicate candidate id refused: {duplicated}");
    assert!(
        duplicated["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("more than once"),
        "the refusal names the duplicate: {duplicated}"
    );

    // The project's own contract bills it.
    let (status, invoiced) = bill(contract_id.clone(), line_id, Uuid::now_v7().to_string()).await;
    assert_eq!(status, 200, "bill under project contract: {invoiced}");
    assert_eq!(invoiced["invoice"]["total_minor"], json!(200));
    let invoiced_rollup = get(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/cost-rollup"),
    )
    .await;
    let invoiced_line = invoiced_rollup["ticket_cost_lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["line_id"] == json!(line_id))
        .expect("billed line stays in the rollup");
    assert_eq!(invoiced_line["can_reverse"], json!(false));
    assert_eq!(invoiced_line["cost_line_invoiced"], json!(true));
    assert_eq!(
        invoiced["lines"][0]["source_kind"],
        json!("ticket_cost_line")
    );
    assert_eq!(invoiced["lines"][0]["source_id"], json!(line_id));
    for path in [
        "/api/v1/invoice-candidates",
        "/api/v1/project-invoice-candidates",
    ] {
        let candidates = get(&app, &token, path).await;
        assert!(
            candidates
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["line_id"] != json!(line_id)),
            "a billed direct line leaves {path}"
        );
    }

    // The credit-note source lookup belongs to the project's client, not
    // another client and not the ticket rule.
    let (status, credit) = post(
        &app,
        &token,
        "/api/v1/credit-notes",
        json!({
            "client_id": client_id,
            "total_minor": 200,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": line_id,
                "description": "Direct project draw correction",
                "amount_minor": 200,
            }],
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "credit note on project line: {credit}");
    let (status, wrong_client) = post(
        &app,
        &token,
        "/api/v1/credit-notes",
        json!({
            "client_id": client2_id,
            "total_minor": 200,
            "currency": "USD",
            "lines": [{
                "source_kind": "ticket_cost_line",
                "source_id": line_id,
                "description": "Wrong client",
                "amount_minor": 200,
            }],
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(
        status, 422,
        "another client's credit cannot cite the project line: {wrong_client}"
    );

    // An invoiced direct line refuses reversal with the credit-note message.
    let (status, refused) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{movement_uuid}/reverse"),
        json!({ "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 409, "billed direct line refuses reversal");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("credit note"),
        "the refusal keeps the credit-note remedy: {refused}"
    );

    // A fresh unbilled direct draw plus its reversal nets off on the project.
    let (status, second) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 10_000,
            "project_id": project_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "second direct draw: {second}");
    let second_movement: Uuid = second["movement"]["id"].as_str().unwrap().parse().unwrap();
    let (status, reversed) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{second_movement}/reverse"),
        json!({ "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "direct reversal: {reversed}");
    assert_eq!(reversed["movement"]["project_id"], json!(project_id));
    assert_eq!(reversed["movement"]["ticket_id"], Value::Null);
    let rows = sqlx::query!(
        r#"SELECT ticket_id, project_id, quantity::double precision AS "quantity!",
                  billable
             FROM ticket_cost_lines
            WHERE org_id = $1 AND project_id = $2 AND source_id IN ($3, $4)
            ORDER BY quantity"#,
        org_id,
        project_uuid,
        second_movement,
        reversed["movement"]["id"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .unwrap(),
    )
    .fetch_all(&state.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "the draw and its negated twin");
    assert!(rows.iter().all(|row| row.ticket_id.is_none()));
    assert_eq!(rows[0].quantity, -10.0);
    assert!(!rows[0].billable);
    let rollup = get(
        &app,
        &token,
        &format!("/api/v1/projects/{project_id}/cost-rollup"),
    )
    .await;
    assert_eq!(
        rollup["ticket_cost_base_minor"],
        json!(200),
        "the project total keeps the billed draw and nets the reversal"
    );
    let (status, again) = post(
        &app,
        &token,
        &format!("/api/v1/stock/consume/{second_movement}/reverse"),
        json!({ "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 409, "a direct draw reverses once");
    assert_eq!(
        again["error"]["reason"],
        json!("consumption_already_reversed")
    );

    // Zero-rated direct draw: shelf moves, no line.
    let (status, free) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1_000,
            "project_id": project_id,
            "billable": false,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "zero-rated direct draw: {free}");
    assert_eq!(free["movement"]["project_id"], json!(project_id));
    let free_line = sqlx::query_scalar!(
        r#"SELECT ticket_cost_line_id FROM stock_movements WHERE org_id = $1 AND id = $2"#,
        org_id,
        free["movement"]["id"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .unwrap();
    assert_eq!(free_line, None);

    // Rollup-only project: the line rolls up but no contract bills it.
    let (status, loose_draw) = post(
        &app,
        &token,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 1_000,
            "project_id": loose_project_id,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "loose project draw: {loose_draw}");
    let loose_movement: Uuid = loose_draw["movement"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let loose_line: Uuid = sqlx::query_scalar!(
        r#"SELECT ticket_cost_line_id FROM stock_movements WHERE org_id = $1 AND id = $2"#,
        org_id,
        loose_movement,
    )
    .fetch_one(&state.pool)
    .await
    .unwrap()
    .expect("loose line id");
    let rollup = get(
        &app,
        &token,
        &format!("/api/v1/projects/{loose_project_id}/cost-rollup"),
    )
    .await;
    assert_eq!(rollup["ticket_cost_base_minor"], json!(2));
    let (status, refused) = bill(contract_id.clone(), loose_line, Uuid::now_v7().to_string()).await;
    assert_eq!(
        status, 409,
        "a project with no contract never bills: {refused}"
    );

    // Deleting the project through the normal cascade nulls both the project
    // anchor and the cost-line link on the append-only movement without
    // tripping the trigger.
    sqlx::query!(
        "DELETE FROM projects WHERE org_id = $1 AND id = $2",
        org_id,
        Uuid::parse_str(&loose_project_id).unwrap(),
    )
    .execute(&state.pool)
    .await
    .expect("deleting a referenced project must not trip the movement guard");
    let after_delete = sqlx::query!(
        r#"SELECT project_id, ticket_cost_line_id FROM stock_movements
            WHERE org_id = $1 AND id = $2"#,
        org_id,
        loose_movement,
    )
    .fetch_one(&state.pool)
    .await
    .expect("the movement survives with its project link cleared");
    assert_eq!(after_delete.project_id, None);
    assert_eq!(after_delete.ticket_cost_line_id, None);
}

/// The invoice candidate feed applies the restricted-client rule to both a
/// ticket cost line and a direct project cost line.
#[tokio::test]
async fn restricted_client_hides_ticket_and_project_candidates() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([46; 32])).await;
    let slug = format!("proj-cand-{}", Uuid::now_v7().simple());
    let owner = register_org_token(&app, "Candidate Visibility Co", &slug).await;
    let me = get(&app, &owner, "/api/me").await;
    let owner_id: Uuid = serde_json::from_value(me["user_id"].clone()).expect("owner id");
    let org_id: Uuid = serde_json::from_value(me["org_id"].clone()).expect("org id");

    let make_client = |name: &'static str| {
        let app = &app;
        let owner = &owner;
        async move {
            let (status, client) = post(
                app,
                owner,
                "/api/v1/clients",
                json!({ "name": name, "idempotency_key": Uuid::now_v7().to_string() }),
            )
            .await;
            assert_eq!(status, 200, "client: {client}");
            client["id"].as_str().unwrap().to_string()
        }
    };
    let hidden_client = make_client("Hidden Client").await;
    let visible_client = make_client("Visible Client").await;
    // Restricted to the owner: the bookkeeper below cannot see it, the owner
    // (admin) can.
    sqlx::query!(
        "UPDATE clients SET restricted_to = $1::text::jsonb WHERE org_id = $2 AND id = $3",
        json!([owner_id]).to_string(),
        org_id,
        Uuid::parse_str(&hidden_client).unwrap(),
    )
    .execute(&state.pool)
    .await
    .expect("restrict client");

    let make_project = |name: &'static str, client_id: String| {
        let app = &app;
        let owner = &owner;
        async move {
            let (status, project) = post(
                app,
                owner,
                "/api/v1/projects",
                json!({
                    "name": name,
                    "client_id": client_id,
                    "currency": "USD",
                    "idempotency_key": Uuid::now_v7().to_string(),
                }),
            )
            .await;
            assert_eq!(status, 200, "project: {project}");
            project["id"].as_str().unwrap().to_string()
        }
    };
    let hidden_project = make_project("Hidden project", hidden_client.clone()).await;
    let visible_project = make_project("Visible project", visible_client.clone()).await;

    let boards = get(&app, &owner, "/api/v1/boards").await;
    let board_id = boards[0]["id"].as_str().unwrap().to_string();
    let (status, hidden_ticket) = post(
        &app,
        &owner,
        "/api/v1/tickets",
        json!({
            "board_id": board_id,
            "title": "Hidden client ticket",
            "client_id": hidden_client,
            "priority": "p3",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "hidden ticket: {hidden_ticket}");
    let hidden_ticket_id = hidden_ticket["id"].as_str().unwrap().to_string();

    let (status, item) = post(
        &app,
        &owner,
        "/api/v1/stock-items",
        json!({
            "name": "Visibility cable",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 3,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "item");
    let item_id = item["id"].as_str().unwrap().to_string();
    let (status, location) = post(
        &app,
        &owner,
        "/api/v1/stock-locations",
        json!({ "name": "Shelf", "kind": "warehouse", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    assert_eq!(status, 200, "location");
    let location_id = location["id"].as_str().unwrap().to_string();
    let (status, _) = post(
        &app,
        &owner,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 50_000,
            "unit_cost_minor": 3,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "receive");

    let mut hidden_ticket_movement = String::new();
    for (parent, id) in [
        ("ticket", hidden_ticket_id.as_str()),
        ("project", hidden_project.as_str()),
    ] {
        let mut body = json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 10_000,
            "idempotency_key": Uuid::now_v7().to_string(),
        });
        let field = format!("{parent}_id");
        body[field.as_str()] = json!(id);
        let (status, drew) = post(&app, &owner, "/api/v1/stock/consume", body).await;
        assert_eq!(status, 200, "{parent} draw: {drew}");
        if parent == "ticket" {
            hidden_ticket_movement = drew["movement"]["id"].as_str().unwrap().to_string();
        }
    }
    let (status, visible_draw) = post(
        &app,
        &owner,
        "/api/v1/stock/consume",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 10_000,
            "project_id": visible_project,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "visible draw: {visible_draw}");

    // The owner sees the hidden ticket and both direct project lines across
    // the ticket feed and the project feed.
    let all_tickets = get(&app, &owner, "/api/v1/invoice-candidates").await;
    assert_eq!(
        all_tickets.as_array().unwrap().len(),
        1,
        "owner sees the hidden client's ticket line"
    );
    let all_projects = get(&app, &owner, "/api/v1/project-invoice-candidates").await;
    assert_eq!(
        all_projects.as_array().unwrap().len(),
        2,
        "owner sees every direct project draw"
    );

    // A bookkeeper holds financial:read without owner/admin, so the hidden
    // client is the only thing keeping its two lines out of the feed.
    let bookkeeper_id = Uuid::now_v7();
    let email = format!("bookkeeper@{slug}.test");
    let password = "correct-horse-battery";
    let hash = core_api::auth::password::hash(password).expect("hash");
    core_db::users::create_user(
        &state.pool,
        bookkeeper_id,
        org_id,
        &email,
        "Bookkeeper",
        &hash,
        "UTC",
    )
    .await
    .expect("bookkeeper user");
    let roles = core_db::roles::list_roles(&state.pool, org_id)
        .await
        .expect("roles");
    let bookkeeper_role = roles
        .iter()
        .find(|role| role.builtin.as_deref() == Some("bookkeeper"))
        .expect("bookkeeper preset");
    core_db::users::assign_role(&state.pool, bookkeeper_id, bookkeeper_role.id)
        .await
        .expect("assign role");
    let login = send(
        &app,
        axum::http::Method::POST,
        "/api/auth/login",
        &[],
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(login.status().as_u16(), 200, "bookkeeper login");
    let bookkeeper = body_json(login).await["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let seen_tickets = get(&app, &bookkeeper, "/api/v1/invoice-candidates").await;
    assert!(
        seen_tickets.as_array().unwrap().is_empty(),
        "the hidden ticket line does not leak into the v1 feed: {seen_tickets}"
    );
    let seen_projects = get(&app, &bookkeeper, "/api/v1/project-invoice-candidates").await;
    let rows = seen_projects.as_array().expect("project candidate feed");
    assert_eq!(
        rows.len(),
        1,
        "only the visible client's project line remains: {seen_projects}"
    );
    assert_eq!(rows[0]["project_id"], json!(visible_project));
    assert!(rows[0].get("ticket_id").is_none());
    assert!(
        rows.iter()
            .all(|row| row["project_id"] != json!(hidden_project)),
        "the hidden project line does not leak"
    );
    let ledger = get(
        &app,
        &bookkeeper,
        &format!("/api/v1/stock-items/{item_id}/movements"),
    )
    .await;
    let movements = ledger.as_array().expect("movement ledger");
    assert!(
        movements
            .iter()
            .all(|row| row["project_id"] != json!(hidden_project)),
        "the per-item ledger hides a restricted project anchor"
    );
    assert!(
        movements
            .iter()
            .any(|row| row["project_id"] == json!(visible_project)),
        "the visible project anchor still renders"
    );

    // A reversal on the hidden client's ticket must not disclose its reason to
    // the bookkeeper: board access alone does not cross the client restriction.
    let (status, reversed) = post(
        &app,
        &owner,
        &format!("/api/v1/stock/consume/{hidden_ticket_movement}/reverse-recorded"),
        json!({
            "reason": "hidden restricted-ticket explanation",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(status, 200, "hidden ticket reversal: {reversed}");
    let reversal_id = reversed["movement"]["id"].as_str().unwrap();
    let after = get(
        &app,
        &bookkeeper,
        &format!("/api/v1/stock-items/{item_id}/movements"),
    )
    .await;
    let reversal_row = after
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(reversal_id))
        .expect("reversal stays on the item ledger");
    assert_eq!(
        reversal_row["note"],
        json!(format!("reversal of movement {hidden_ticket_movement}")),
        "the restricted client's ticket hides the reversal reason"
    );
    assert!(
        !after
            .to_string()
            .contains("hidden restricted-ticket explanation"),
        "the free-text reason is not returned to a caller who cannot see the ticket"
    );
}

/// A project anchor disappears from both the replayed movement and the
/// stored mutation snapshot when the caller can no longer see the client.
#[tokio::test]
async fn replayed_movement_and_reversal_mask_a_newly_restricted_project() {
    let (state, app) =
        boot_with(|config| config.secret_key = core_api::config::SecretKey::new([47; 32])).await;
    let slug = format!("replay-mask-{}", Uuid::now_v7().simple());
    let owner = register_org_token(&app, "Replay Mask Co", &slug).await;
    let me = get(&app, &owner, "/api/me").await;
    let owner_id: Uuid = serde_json::from_value(me["user_id"].clone()).expect("owner id");
    let org_id: Uuid = serde_json::from_value(me["org_id"].clone()).expect("org id");

    let (_, client) = post(
        &app,
        &owner,
        "/api/v1/clients",
        json!({ "name": "Replay Client", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    let client_id = client["id"].as_str().unwrap().to_string();
    let (_, project) = post(
        &app,
        &owner,
        "/api/v1/projects",
        json!({
            "name": "Replay project",
            "client_id": client_id,
            "currency": "USD",
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    let project_id = project["id"].as_str().unwrap().to_string();
    let (_, item) = post(
        &app,
        &owner,
        "/api/v1/stock-items",
        json!({
            "name": "Replay cable",
            "kind": "consumable",
            "unit": "each",
            "currency": "USD",
            "last_unit_cost_minor": 3,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    let item_id = item["id"].as_str().unwrap().to_string();
    let (_, location) = post(
        &app,
        &owner,
        "/api/v1/stock-locations",
        json!({ "name": "Replay Shelf", "kind": "warehouse", "idempotency_key": Uuid::now_v7().to_string() }),
    )
    .await;
    let location_id = location["id"].as_str().unwrap().to_string();
    let (_, received) = post(
        &app,
        &owner,
        "/api/v1/stock/receive",
        json!({
            "item_id": item_id,
            "location_id": location_id,
            "qty_milli": 20_000,
            "unit_cost_minor": 3,
            "idempotency_key": Uuid::now_v7().to_string(),
        }),
    )
    .await;
    assert_eq!(received["movement"]["kind"], json!("receive"));

    // A dispatcher can draw stock and has Project View, but is not an admin.
    let dispatcher_id = Uuid::now_v7();
    let email = format!("dispatcher@{slug}.test");
    let password = "correct-horse-battery";
    let hash = core_api::auth::password::hash(password).expect("hash");
    core_db::users::create_user(
        &state.pool,
        dispatcher_id,
        org_id,
        &email,
        "Dispatcher",
        &hash,
        "UTC",
    )
    .await
    .expect("dispatcher user");
    let mut role_permissions = core_domain::policy::BuiltinRole::Dispatcher.permissions();
    role_permissions.push(core_domain::policy::Permission::ViewFinancials);
    let mut conn = state.pool.acquire().await.expect("role connection");
    let replay_role = core_db::roles::insert_forked_role(
        &mut conn,
        Uuid::now_v7(),
        org_id,
        "Replay editor",
        None,
        &serde_json::to_value(&role_permissions).expect("role permissions json"),
    )
    .await
    .expect("custom replay role");
    drop(conn);
    core_db::users::assign_role(&state.pool, dispatcher_id, replay_role.id)
        .await
        .expect("assign replay role");
    let login = send(
        &app,
        axum::http::Method::POST,
        "/api/auth/login",
        &[],
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(login.status().as_u16(), 200, "dispatcher login");
    let dispatcher = body_json(login).await["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    let consume_key = Uuid::now_v7().to_string();
    let consume_body = json!({
        "item_id": item_id,
        "location_id": location_id,
        "qty_milli": 1_000,
        "project_id": project_id,
        "idempotency_key": consume_key,
    });
    let (status, draw_one) = post(
        &app,
        &dispatcher,
        "/api/v1/stock/consume",
        consume_body.clone(),
    )
    .await;
    assert_eq!(status, 200, "draw one: {draw_one}");
    assert_eq!(draw_one["movement"]["project_id"], json!(project_id));
    let movement_one = draw_one["movement"]["id"].as_str().unwrap().to_string();

    let reverse_key = Uuid::now_v7().to_string();
    let reverse_body = json!({
        "reason": "hidden project explanation",
        "idempotency_key": reverse_key,
    });
    let reverse_path = format!("/api/v1/stock/consume/{movement_one}/reverse-recorded");
    let (status, reversed) = post(&app, &dispatcher, &reverse_path, reverse_body.clone()).await;
    assert_eq!(status, 200, "reverse: {reversed}");
    assert_eq!(reversed["movement"]["project_id"], json!(project_id));

    // Replaying the original consume after its reversal refreshes the view:
    // the stored payload must not advertise the use as reversible again.
    let (status, replayed_consumed) =
        post(&app, &dispatcher, "/api/v1/stock/consume", consume_body).await;
    assert_eq!(status, 200, "replayed consume: {replayed_consumed}");
    assert_eq!(replayed_consumed["movement"]["can_reverse"], json!(false));
    assert_eq!(
        replayed_consumed["movement"]["reversed_by_movement_id"],
        reversed["movement"]["id"]
    );

    let draw_key = Uuid::now_v7().to_string();
    let draw_body = json!({
        "item_id": item_id,
        "location_id": location_id,
        "qty_milli": 1_000,
        "project_id": project_id,
        "idempotency_key": draw_key,
    });
    let (status, draw_two) = post(
        &app,
        &dispatcher,
        "/api/v1/stock/consume",
        draw_body.clone(),
    )
    .await;
    assert_eq!(status, 200, "draw two: {draw_two}");
    let movement_two = draw_two["movement"]["id"].as_str().unwrap().to_string();

    // Restricting the client to the owner hides the project from the dispatcher.
    sqlx::query!(
        "UPDATE clients SET restricted_to = $1::text::jsonb WHERE org_id = $2 AND id = $3",
        json!([owner_id]).to_string(),
        org_id,
        Uuid::parse_str(&client_id).unwrap(),
    )
    .execute(&state.pool)
    .await
    .expect("restrict client");

    let (status, replayed_draw) = post(&app, &dispatcher, "/api/v1/stock/consume", draw_body).await;
    assert_eq!(status, 200, "replayed draw: {replayed_draw}");
    assert_eq!(replayed_draw["movement"]["project_id"], Value::Null);
    assert_eq!(
        replayed_draw["movement"]["can_reverse"],
        json!(false),
        "a hidden project is not offered for reversal on replay"
    );
    assert_eq!(
        replayed_draw["mutation"]["after"]["project_id"],
        Value::Null
    );

    let (status, replayed_reverse) = post(&app, &dispatcher, &reverse_path, reverse_body).await;
    assert_eq!(status, 200, "replayed reverse: {replayed_reverse}");
    assert_eq!(replayed_reverse["movement"]["project_id"], Value::Null);
    assert_eq!(
        replayed_reverse["movement"]["note"],
        json!(format!("reversal of movement {movement_one}")),
        "the hidden parent redacts the replay's reversal reason"
    );
    assert_eq!(
        replayed_reverse["mutation"]["after"]["project_id"],
        Value::Null
    );

    // The committed rows keep their real anchors; only the replay is masked.
    let stored: Option<Uuid> = sqlx::query_scalar!(
        "SELECT project_id FROM stock_movements WHERE org_id = $1 AND id = $2",
        org_id,
        Uuid::parse_str(&movement_two).unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("stored movement anchor");
    assert_eq!(stored.map(|id| id.to_string()), Some(project_id));

    // The item ledger masks the hidden project and must not leak the free-text
    // reversal explanation either; the generated movement reference remains.
    let ledger = get(
        &app,
        &dispatcher,
        &format!("/api/v1/stock-items/{item_id}/movements"),
    )
    .await;
    let reversal_id = reversed["movement"]["id"].as_str().unwrap();
    let reversal_row = ledger
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == json!(reversal_id))
        .expect("hidden-project reversal stays on the ledger");
    assert_eq!(
        reversal_row["note"],
        json!(format!("reversal of movement {movement_one}")),
        "the hidden parent's reason is not returned"
    );
    assert!(
        !ledger.to_string().contains("hidden project explanation"),
        "the free-text reason is redacted from the item ledger"
    );
}
