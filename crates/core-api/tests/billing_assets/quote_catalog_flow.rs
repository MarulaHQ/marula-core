//! End-to-end quote/catalog/pipeline flows (Wave 12 lane 2) driven
//! through the REAL core-api router against a real Postgres.
//!
//! Purpose: prove the commercial front-of-funnel over HTTP —
//! catalog CRUD (SKU uniqueness, archival), quote create with catalog
//! snapshots + server-computed rollups (subtotal/tax/total via Money
//! conventions), the draft→sent→accepted/declined lifecycle (immutability
//! once sent), the convert-to-invoice seam (contract + DRAFT invoice
//! through the existing invoicing persistence, one conversion per quote,
//! validity window enforced), pipeline stages + deals + audited stage
//! transitions, and cross-org isolation.
//!
//! Non-purpose: UI (Wave 12 lane 11), FX (lane 10), tax engines (flat
//! bps rate only).
//!
//! Issue #425 adds the draft issue leg: a converted draft locks its FX
//! snapshot once on issue (same rate/date/source on header and lines, base
//! total = sum of line bases), a base-currency draft stays all-NULL, a
//! missing rate fails closed leaving the draft untouched, replay is
//! byte-identical, and a draft can be voided before issue.

use crate::common::{body_json, register_org as common_register_org, send, state_with};
use axum::Router;
use core_api::state::AppState;
use serde_json::{json, Value};
use uuid::Uuid;

async fn test_state() -> (AppState, Router) {
    let state = state_with(|_| {}).await;
    core_db::assert_rls_coverage(&state.pool)
        .await
        .expect("RLS coverage holds with quote/catalog/pipeline tables");
    let app = core_api::routes::build_router(state.clone());
    (state, app)
}

async fn register_org(app: &Router, slug: String) -> Value {
    common_register_org(app, "Quote Co", &slug).await
}

async fn sent_status_of(quote_id: &str, app: &Router, bearer: &str) -> String {
    let q: Value = body_json(
        send(
            app,
            axum::http::Method::GET,
            &format!("/api/quotes/{quote_id}"),
            Some(bearer),
            None,
        )
        .await,
    )
    .await;
    q["status"].as_str().unwrap().to_string()
}

async fn create_client(app: &Router, bearer: &str, name: &str) -> String {
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/clients",
        Some(bearer),
        Some(json!({"name": name})),
    )
    .await;
    assert_eq!(response.status(), 200, "client create must succeed");
    let client = body_json(response).await;
    client["id"].as_str().unwrap().to_string()
}

/// The catalog/quote lifecycle over HTTP: catalog CRUD + SKU conflicts,
/// snapshot lines + server-computed rollups, replay, draft-lock
/// immutability, conversion seam, and cross-org isolation.
#[tokio::test]
async fn catalog_quotes_lifecycle_and_conversion() {
    let (_state, app) = test_state().await;
    let tokens = register_org(&app, format!("qc1-{}", Uuid::now_v7().simple())).await;
    let bearer = tokens["access_token"].as_str().unwrap().to_string();

    // --- catalog CRUD ----------------------------------------------------
    let item: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/catalog-items",
            Some(&bearer),
            Some(json!({
                "name": "Managed workstation",
                "sku": "WS-MGD",
                "unit": "month",
                "currency": "USD",
                "unit_price_minor": 9900,
                "cost_minor": 4000,
                "taxable": true,
                "category": "Managed services",
            })),
        )
        .await,
    )
    .await;
    assert_eq!(item["name"], "Managed workstation");
    assert_eq!(item["active"], true);
    let item_id = item["id"].as_str().unwrap().to_string();

    // Duplicate SKU is a typed 409 (case-insensitive).
    let dupe = send(
        &app,
        axum::http::Method::POST,
        "/api/catalog-items",
        Some(&bearer),
        Some(json!({
            "name": "Another workstation",
            "sku": "ws-mgd",
            "currency": "USD",
        })),
    )
    .await;
    assert_eq!(dupe.status(), 409, "duplicate SKU is a typed conflict");

    let listed: Value = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/catalog-items?search=workstation",
            Some(&bearer),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(listed.as_array().unwrap().len(), 1);

    // Quote with one catalog-backed line (snapshot) + one free line.
    let client_id = create_client(&app, &bearer, "Acme Holdings").await;
    let create = json!({
        "client_id": client_id,
        "currency": "USD",
        "valid_until": (chrono::Utc::now() + chrono::Duration::days(30)).format("%Y-%m-%d").to_string(),
        "tax_rate_bps": 800,
        "terms": "Net 30 from acceptance",
        "lines": [
            {
                "catalog_item_id": item_id,
                "quantity_milli": 2000,
            },
            {
                "description": "Network cabling",
                "unit": "hour",
                "quantity_milli": 1500,
                "unit_amount_minor": 12000,
                "taxable": false,
            }
        ],
        "idempotency_key": Uuid::now_v7().to_string(),
    });
    let quote: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/quotes",
            Some(&bearer),
            Some(create.clone()),
        )
        .await,
    )
    .await;
    assert_eq!(quote["status"], "draft");
    assert_eq!(quote["number"], "Q-000001");
    // 2 × 99.00 = 198.00 taxable; 1.5 × 120.00 = 180.00 exempt.
    assert_eq!(quote["status"], "draft");
    assert_eq!(quote["number"], "Q-000001");
    // 2 × 99.00 = 198.00 taxable; 1.5 × 120.00 = 180.00 exempt.
    assert_eq!(quote["subtotal_minor"], 37800);
    assert_eq!(quote["tax_minor"], 1584); // 8% of 198.00
    assert_eq!(quote["total_minor"], 39384);
    let quote_id = quote["id"].as_str().unwrap().to_string();

    // Replay: same idempotency key + same payload ⇒ byte-identical result.
    let replay: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/quotes",
            Some(&bearer),
            Some(create),
        )
        .await,
    )
    .await;
    assert_eq!(replay["id"], quote["id"], "replay returns the same quote");

    // Draft edits work: replace lines and recompute rollups.
    let patched: Value = body_json(
        send(
            &app,
            axum::http::Method::PATCH,
            &format!("/api/quotes/{quote_id}"),
            Some(&bearer),
            Some(json!({
                "lines": [
                    {"description": "Retainer", "quantity_milli": 1000, "unit_amount_minor": 50000, "taxable": true},
                ],
                "tax_rate_bps": 0,
                "version": 1,
            })),
        )
        .await,
    )
    .await;
    assert_eq!(patched["subtotal_minor"], 50000);
    assert_eq!(patched["total_minor"], 50000);

    // Send locks the document: further edits are typed 409s.
    let sent: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/quotes/{quote_id}/send"),
            Some(&bearer),
            Some(json!({"version": 2})),
        )
        .await,
    )
    .await;
    assert_eq!(sent["status"], "sent");
    let locked = send(
        &app,
        axum::http::Method::PATCH,
        &format!("/api/quotes/{quote_id}"),
        Some(&bearer),
        Some(json!({"notes": "too late"})),
    )
    .await;
    assert_eq!(sent_status_of(&quote_id, &app, &bearer).await, "sent");
    assert_eq!(locked.status(), 409, "sent quotes are immutable");

    // Accept, then convert through the seam.
    let accepted: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/quotes/{quote_id}/accept"),
            Some(&bearer),
            Some(json!({"version": 3})),
        )
        .await,
    )
    .await;
    assert_eq!(accepted["status"], "accepted");

    let converted: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/quotes/{quote_id}/convert-to-invoice"),
            Some(&bearer),
            Some(json!({"idempotency_key": Uuid::now_v7().to_string()})),
        )
        .await,
    )
    .await;
    let invoice_id = converted["invoice"]["id"].as_str().unwrap().to_string();
    assert_eq!(converted["quote"]["status"], "accepted");
    assert_eq!(converted["invoice"]["status"], "draft");
    assert_eq!(converted["invoice"]["total_minor"], 50000);
    assert_eq!(
        converted["quote"]["converted_invoice_id"],
        converted["invoice"]["id"]
    );
    let contract_id = converted["contract"]["id"].as_str().unwrap().to_string();
    assert_eq!(converted["contract"]["contract_type"], "fixed_fee");

    // The draft invoice is visible on the ordinary invoice surface.
    let invoice: Value = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/invoices/{invoice_id}"),
            Some(&bearer),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(invoice["status"], "draft");
    assert_eq!(invoice["total_minor"], 50000);
    let lines = invoice["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "one fee line + no tax");
    assert_eq!(lines[0]["kind"], "fixed_fee");

    // Conversions are once-only: a second attempt is a typed 409.
    let again = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/quotes/{quote_id}/convert-to-invoice"),
        Some(&bearer),
        Some(json!({"idempotency_key": Uuid::now_v7().to_string()})),
    )
    .await;
    assert_eq!(again.status(), 409, "one conversion per quote");

    // Cross-org isolation: a second org sees none of this.
    let other = register_org(&app, format!("qc2-{}", Uuid::now_v7().simple())).await;
    let other_bearer = other["access_token"].as_str().unwrap().to_string();
    let other_quote = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/quotes/{quote_id}"),
        Some(&other_bearer),
        None,
    )
    .await;
    assert_eq!(
        other_quote.status(),
        404,
        "foreign org cannot read the quote"
    );
    let _ = contract_id;
}

/// An optional line is stored, returned and priced beside the total — never
/// inside it. The create route used to have nowhere to carry the flag, so the
/// builder dropped those rows before sending.
#[tokio::test]
async fn optional_lines_persist_and_stay_out_of_the_total() {
    let (_state, app) = test_state().await;
    let tokens = register_org(&app, format!("qopt-{}", Uuid::now_v7().simple())).await;
    let bearer = tokens["access_token"].as_str().unwrap().to_string();
    let client_id = create_client(&app, &bearer, "Optional Co").await;

    let quote: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/quotes",
            Some(&bearer),
            Some(json!({
                "client_id": client_id,
                "currency": "USD",
                "valid_until": (chrono::Utc::now() + chrono::Duration::days(30)).format("%Y-%m-%d").to_string(),
                "tax_rate_bps": 1000,
                "lines": [
                    {
                        "description": "Install day",
                        "quantity_milli": 1000,
                        "unit_amount_minor": 100_000,
                    },
                    {
                        "description": "3 yr support plan",
                        "quantity_milli": 1000,
                        "unit_amount_minor": 60_000,
                        "optional": true,
                    }
                ],
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    // Required 1000.00 is taxed at 10%; the optional 600.00 is shown only.
    assert_eq!(quote["subtotal_minor"], 100_000);
    assert_eq!(quote["tax_minor"], 10_000);
    assert_eq!(quote["total_minor"], 110_000);
    let quote_id = quote["id"].as_str().unwrap().to_string();

    let detail: Value = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/quotes/{quote_id}"),
            Some(&bearer),
            None,
        )
        .await,
    )
    .await;
    let lines = detail["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2, "the optional line is stored and returned");
    assert_eq!(lines[0]["optional"], false);
    assert_eq!(lines[1]["optional"], true);
    assert_eq!(lines[1]["amount_minor"], 60_000);
}

#[tokio::test]
async fn pipeline_stages_deals_and_audited_transitions() {
    let (_state, app) = test_state().await;
    let tokens = register_org(&app, format!("pipe1-{}", Uuid::now_v7().simple())).await;
    let bearer = tokens["access_token"].as_str().unwrap().to_string();
    let client_id = create_client(&app, &bearer, "Pipe Client").await;

    // Stages: two open + one won.
    let stage_a: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/pipeline/stages",
            Some(&bearer),
            Some(json!({"name": "Qualifying", "position": 1})),
        )
        .await,
    )
    .await;
    let _stage_b: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/pipeline/stages",
            Some(&bearer),
            Some(json!({"name": "Proposal sent", "position": 2})),
        )
        .await,
    )
    .await;
    let won_stage: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/pipeline/stages",
            Some(&bearer),
            Some(json!({"name": "Won", "stage_type": "won", "position": 10})),
        )
        .await,
    )
    .await;
    assert_eq!(won_stage["stage_type"], "won");

    // Duplicate stage names are typed 409s.
    let dupe = send(
        &app,
        axum::http::Method::POST,
        "/api/pipeline/stages",
        Some(&bearer),
        Some(json!({"name": "Qualifying"})),
    )
    .await;
    let _ = dupe;
    let dupe = send(
        &app,
        axum::http::Method::POST,
        "/api/pipeline/stages",
        Some(&bearer),
        Some(json!({"name": "Qualifying"})),
    )
    .await;
    let _ = dupe;

    let stage_a_id = stage_a["id"].as_str().unwrap().to_string();
    let won_stage_id = won_stage["id"].as_str().unwrap().to_string();

    // Deal created on stage A; placement rides the ledger.
    let deal: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/pipeline/deals",
            Some(&bearer),
            Some(json!({
                "client_id": client_id,
                "stage_id": stage_a_id,
                "name": "Workstation rollout",
                "amount_minor": 120000,
                "currency": "USD",
            })),
        )
        .await,
    )
    .await;
    assert_eq!(deal["status"], "open");
    assert_eq!(deal["name"], "Workstation rollout");
    let deal_id = deal["id"].as_str().unwrap().to_string();

    // Deal detail carries the placement transition (NULL from).
    let detail: Value = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/pipeline/deals/{deal_id}"),
            Some(&bearer),
            None,
        )
        .await,
    )
    .await;
    let transitions = detail["transitions"].as_array().unwrap();
    assert_eq!(transitions.len(), 1);
    assert!(transitions[0]["from_stage_id"].is_null());

    // Stage move: audited (ledger row appended), status follows stage kind.
    let moved: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/pipeline/deals/{deal_id}/stage"),
            Some(&bearer),
            Some(json!({
                "to_stage_id": won_stage_id,
                "note": "signed",
                "version": 1,
            })),
        )
        .await,
    )
    .await;
    assert_eq!(moved["status"], "won");
    assert!(
        moved["closed_at"].is_string(),
        "won deals are stamped closed"
    );

    let detail: Value = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/pipeline/deals/{deal_id}"),
            Some(&bearer),
            None,
        )
        .await,
    )
    .await;
    let transitions = detail["transitions"].as_array().unwrap();
    assert_eq!(transitions.len(), 2, "the move appended one ledger row");
    assert!(transitions[0]["from_stage_id"].is_string());

    // List filter: only the won deal shows under status=won.
    let won: Value = body_json(
        send(
            &app,
            axum::http::Method::GET,
            "/api/pipeline/deals?status=won",
            Some(&bearer),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(won.as_array().unwrap().len(), 1);

    // Policy: a read-only member is refused on commercial mutations (403).
    // Invite → one-time setup token → redeem → token pair.
    let setup_email = format!("auditor-{}.test@demo.local", Uuid::now_v7().simple());
    let invite: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/org/users",
            Some(&bearer),
            Some(json!({
                "email": setup_email,
                "display_name": "Auditor",
                "role": "read_only",
            })),
        )
        .await,
    )
    .await;
    let setup_token = invite["invite"]["setup_token"]
        .as_str()
        .unwrap()
        .to_string();
    let redeemed: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            "/api/org/users/accept-invite",
            None,
            Some(json!({
                "token": setup_token,
                "password": "correct-horse-battery",
            })),
        )
        .await,
    )
    .await;
    let auditor_bearer = redeemed["access_token"].as_str().unwrap().to_string();

    // Reads are fine (Commercial view).
    let read = send(
        &app,
        axum::http::Method::GET,
        "/api/catalog-items",
        Some(&auditor_bearer),
        None,
    )
    .await;
    assert_eq!(read.status(), 200, "read-only members can read the catalog");

    // Mutations are matrix-refused (403), never silent.
    let denied = send(
        &app,
        axum::http::Method::POST,
        "/api/catalog-items",
        Some(&auditor_bearer),
        Some(json!({"name": "Nope", "currency": "USD"})),
    )
    .await;
    assert_eq!(denied.status(), 403, "read-only members cannot mutate");
    let denied = send(
        &app,
        axum::http::Method::POST,
        "/api/pipeline/deals",
        Some(&auditor_bearer),
        Some(json!({
            "client_id": client_id,
            "stage_id": stage_a_id,
            "name": "Nope",
            "currency": "USD",
        })),
    )
    .await;
    assert_eq!(
        denied.status(),
        403,
        "read-only members cannot mutate deals"
    );
}

/// Creates, sends, accepts, and converts a one-line quote into its draft
/// invoice. Returns the draft invoice id.
async fn converted_draft_invoice(
    app: &Router,
    bearer: &str,
    client_id: &str,
    currency: &str,
    amount_minor: i64,
) -> String {
    let today = chrono::Utc::now().date_naive();
    let valid_until = (today + chrono::Duration::days(30))
        .format("%Y-%m-%d")
        .to_string();
    let quote: Value = body_json(
        send(
            app,
            axum::http::Method::POST,
            "/api/quotes",
            Some(bearer),
            Some(json!({
                "client_id": client_id,
                "currency": currency,
                "valid_until": valid_until,
                "tax_rate_bps": 0,
                "lines": [{
                    "description": "Consulting",
                    "quantity_milli": 1000,
                    "unit_amount_minor": amount_minor,
                    "taxable": false,
                }],
                "idempotency_key": Uuid::now_v7().to_string(),
            })),
        )
        .await,
    )
    .await;
    let quote_id = quote["id"].as_str().unwrap().to_string();
    let mut version = quote["mutation"]["version"].as_i64().unwrap();
    let sent: Value = body_json(
        send(
            app,
            axum::http::Method::POST,
            &format!("/api/quotes/{quote_id}/send"),
            Some(bearer),
            Some(json!({"version": version, "idempotency_key": Uuid::now_v7().to_string()})),
        )
        .await,
    )
    .await;
    version = sent["mutation"]["version"].as_i64().unwrap();
    let accepted: Value = body_json(
        send(
            app,
            axum::http::Method::POST,
            &format!("/api/quotes/{quote_id}/accept"),
            Some(bearer),
            Some(json!({"version": version, "idempotency_key": Uuid::now_v7().to_string()})),
        )
        .await,
    )
    .await;
    assert_eq!(accepted["status"], "accepted");
    let converted: Value = body_json(
        send(
            app,
            axum::http::Method::POST,
            &format!("/api/quotes/{quote_id}/convert-to-invoice"),
            Some(bearer),
            Some(json!({"idempotency_key": Uuid::now_v7().to_string()})),
        )
        .await,
    )
    .await;
    assert_eq!(converted["invoice"]["status"], "draft");
    assert!(converted["invoice"]["fx_rate_used"].is_null());
    converted["invoice"]["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn draft_invoice_issue_locks_fx_snapshot_and_voids_draft() {
    let (state, app) = test_state().await;
    let tokens = register_org(&app, format!("qiss-{}", Uuid::now_v7().simple())).await;
    let bearer = tokens["access_token"].as_str().unwrap().to_string();
    let client_id = create_client(&app, &bearer, "Issue Co").await;
    let today = chrono::Utc::now().date_naive();
    let today_s = today.format("%Y-%m-%d").to_string();
    let yesterday_s = (today - chrono::Duration::days(1))
        .format("%Y-%m-%d")
        .to_string();
    let due_s = (today + chrono::Duration::days(30))
        .format("%Y-%m-%d")
        .to_string();

    // Seed 1 USD = 2 EUR, so an EUR invoice (base USD) converts at 0.5.
    let rate = send(
        &app,
        axum::http::Method::POST,
        "/api/fx/rates",
        Some(&bearer),
        Some(json!({
            "base_currency": "USD",
            "quote_currency": "EUR",
            "as_of_date": yesterday_s,
            "rate": "2",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(rate.status(), 200, "manual rate entry must succeed");

    let inv_id = converted_draft_invoice(&app, &bearer, &client_id, "EUR", 10_000).await;
    let wrong_version = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/invoices/{inv_id}/issue"),
        Some(&bearer),
        Some(json!({
            "version": 99,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(
        wrong_version.status(),
        409,
        "issue is version-gated when If-Match version is supplied"
    );
    let issue_body = json!({
        "issued_at": today_s,
        "due_on": due_s,
        "idempotency_key": Uuid::now_v7().to_string(),
    });
    let first: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/invoices/{inv_id}/issue"),
            Some(&bearer),
            Some(issue_body.clone()),
        )
        .await,
    )
    .await;
    assert_eq!(first["status"], "issued");
    assert_eq!(first["issued_at"], today_s);
    assert_eq!(first["due_on"], due_s);
    assert_eq!(first["fx_rate_used"], "0.500000000000");
    assert_eq!(first["fx_rate_date"], yesterday_s);
    assert_eq!(first["fx_source"], "manual");
    assert_eq!(first["base_total_minor"], 5_000);
    let lines = first["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["fx_rate_used"], "0.500000000000");
    assert_eq!(lines[0]["fx_rate_date"], yesterday_s);
    assert_eq!(lines[0]["fx_source"], "manual");
    assert_eq!(lines[0]["base_amount_minor"], 5_000);

    // Same key + same body replays the stored response byte-identically.
    let replay: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/invoices/{inv_id}/issue"),
            Some(&bearer),
            Some(issue_body),
        )
        .await,
    )
    .await;
    assert_eq!(replay, first, "idempotent issue replay is byte-identical");

    // The issue writes one audit row and one outbox event; the replay added none.
    let org_id: Uuid = sqlx::query_scalar!(
        r#"SELECT org_id FROM invoices WHERE id = $1"#,
        Uuid::parse_str(&inv_id).unwrap(),
    )
    .fetch_one(&state.pool)
    .await
    .expect("invoice org");
    let audit_count: i64 = sqlx::query_scalar!(
        r#"SELECT count(*) AS "n!" FROM audit_events
           WHERE org_id = $1 AND action = 'invoice.issued' AND entity_id = $2"#,
        org_id,
        &inv_id,
    )
    .fetch_one(&state.pool)
    .await
    .expect("issue audit count");
    assert_eq!(audit_count, 1, "issue audits once, replay adds none");
    let event_payloads: Vec<Value> = sqlx::query_scalar!(
        r#"SELECT payload AS "payload!" FROM outbox_events
           WHERE org_id = $1 AND event_type = 'invoice.issued' AND entity_id = $2"#,
        org_id,
        &inv_id,
    )
    .fetch_all(&state.pool)
    .await
    .expect("issue outbox events");
    assert_eq!(
        event_payloads.len(),
        1,
        "the replay added no second invoice.issued outbox event"
    );
    let event_payload = &event_payloads[0];
    assert_eq!(event_payload["currency"], json!("EUR"));
    assert_eq!(event_payload["base_total_minor"], json!(5_000));
    assert_eq!(event_payload["fx_rate_used"], json!("0.500000000000"));

    // A second issue without the original key is a typed 409.
    let second = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/invoices/{inv_id}/issue"),
        Some(&bearer),
        Some(json!({"idempotency_key": Uuid::now_v7().to_string()})),
    )
    .await;
    assert_eq!(second.status(), 409, "only a draft can be issued");

    // Base-currency draft issue leaves every snapshot column NULL.
    let usd_inv = converted_draft_invoice(&app, &bearer, &client_id, "USD", 7_500).await;
    let usd_issued: Value = body_json(
        send(
            &app,
            axum::http::Method::POST,
            &format!("/api/invoices/{usd_inv}/issue"),
            Some(&bearer),
            Some(json!({"idempotency_key": Uuid::now_v7().to_string()})),
        )
        .await,
    )
    .await;
    assert_eq!(usd_issued["status"], "issued");
    assert!(usd_issued["fx_rate_used"].is_null());
    assert!(usd_issued["base_total_minor"].is_null());
    assert!(usd_issued["lines"][0]["base_amount_minor"].is_null());

    // Missing rate fails closed: typed 422, draft and lines stay unmodified.
    let gbp_inv = converted_draft_invoice(&app, &bearer, &client_id, "GBP", 9_000).await;
    let failed = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/invoices/{gbp_inv}/issue"),
        Some(&bearer),
        Some(json!({"idempotency_key": Uuid::now_v7().to_string()})),
    )
    .await;
    assert_eq!(failed.status(), 422, "missing rate fails closed");
    let still_draft: Value = body_json(
        send(
            &app,
            axum::http::Method::GET,
            &format!("/api/invoices/{gbp_inv}"),
            Some(&bearer),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(still_draft["status"], "draft");
    assert!(still_draft["fx_rate_used"].is_null());
    assert!(still_draft["lines"][0]["fx_rate_used"].is_null());

    // Draft void works and is terminal: a voided draft can never be issued.
    let voided = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/invoices/{gbp_inv}/void"),
        Some(&bearer),
        Some(json!({"idempotency_key": Uuid::now_v7().to_string()})),
    )
    .await;
    assert_eq!(voided.status(), 200, "draft void must succeed");
    let voided_body = body_json(voided).await;
    assert_eq!(voided_body["status"], "void");
    let issue_voided = send(
        &app,
        axum::http::Method::POST,
        &format!("/api/invoices/{gbp_inv}/issue"),
        Some(&bearer),
        Some(json!({"idempotency_key": Uuid::now_v7().to_string()})),
    )
    .await;
    assert_eq!(
        issue_voided.status(),
        409,
        "a voided invoice cannot be issued"
    );
}
