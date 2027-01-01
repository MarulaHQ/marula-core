//! Report authoring flow over the REAL core-api router (Wave 46 lane 3).
//!
//! Purpose: "describe it" → a report DRAFT through the shared AI admission path
//! and the shared transport seam — the model authors, the SAME `ReportSpec` +
//! `CardSpec` boundary the save and run routes use validates, and NOTHING is
//! written. The on-demand column tool round-trips; a bad model answer comes back
//! as a typed issue, never a stored row; AI admission refusals ride the existing
//! edge (no new admission path, no report-specific surface).
//!
//! Non-purpose: the LLM's real quality (no provider call — the answers are
//! deterministic `ScriptedTransport` turns), the registry itself (core-reports
//! suites), and the save route (report_defs). This file also emits the
//! deterministic measurement evidence.
//!
//! `MARULA_TEST_DATABASE_URL` (or `DATABASE_URL`) must point at a booted stack
//! (see `scripts/e2e-stack.sh`).

use crate::common::{body_json, boot_with, register_org_token, send};
use axum::Router;
use core_api::routes::chat_runner as ChatRunner;
use core_api::routes::report_authoring::{
    self, AuthoringSample, DraftFinding, DraftVerifier, Verification,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::Arc;
use uuid::Uuid;

async fn test_state() -> (PgPool, Router) {
    let (state, app) = boot_with(|_| {}).await;
    (state.pool.clone(), app)
}

/// Registers an org whose slug is unique per run. The database outlives a run,
/// so a fixed slug answers 409 `org_slug_taken` on the second one.
async fn register_fresh_org(app: &Router, prefix: &str) -> String {
    let slug = format!("{prefix}-{}", Uuid::now_v7().simple());
    register_org_token(app, "Report AI Co", &slug).await
}

async fn me_ids(app: &Router, bearer: &str) -> (Uuid, Uuid) {
    let response = send(app, axum::http::Method::GET, "/api/me", Some(bearer), None).await;
    assert_eq!(response.status(), 200, "auth/me must resolve");
    let me = body_json(response).await;
    (
        me["user_id"].as_str().unwrap().parse().unwrap(),
        me["org_id"].as_str().unwrap().parse().unwrap(),
    )
}

/// Catalog + org credential + surface grant + master switch: the complete
/// admit kit for the owner on `general_chat`. No report-specific surface — the
/// authoring edge is an AI surface like any other.
async fn seed_admit_kit(app: &Router, owner: &str, user_id: Uuid, hex: &str) {
    let response = send(
        app,
        axum::http::Method::PUT,
        "/api/settings/org",
        Some(owner),
        Some(json!({ "key": "ai.features_enabled", "value": true })),
    )
    .await;
    assert_eq!(response.status(), 200, "master switch on");
    let response = send(
        app,
        axum::http::Method::PUT,
        "/api/settings/ai/catalog",
        Some(owner),
        Some(json!({
            "provider": "openai",
            "model": "marula-test-chat",
            "label": "Report Authoring Test",
            "capabilities": ["chat", "completion", "tools"],
            "cost_weight": 1,
            "idempotency_key": format!("rcat-{hex}"),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "catalog seed");
    let response = send(
        app,
        axum::http::Method::PUT,
        "/api/settings/ai/credentials",
        Some(owner),
        Some(json!({
            "provider": "openai",
            "kind": "api_key",
            "secret": "sk-report-authoring-test-secret",
            "label": "org openai",
            "idempotency_key": format!("rcred-{hex}"),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "credential seed");
    let response = send(
        app,
        axum::http::Method::PUT,
        "/api/settings/ai/grants",
        Some(owner),
        Some(json!({
            "surface_key": "general_chat",
            "grantee_kind": "user",
            "user_id": user_id.to_string(),
            "idempotency_key": format!("rgrant-{hex}"),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "surface grant");
}

async fn author(app: &Router, bearer: &str, body: Value) -> axum::response::Response {
    send(
        app,
        axum::http::Method::POST,
        "/api/reports/author",
        Some(bearer),
        Some(body),
    )
    .await
}

fn final_turn(prompt: u32, completion: u32, content: &str) -> ChatRunner::ModelTurn {
    ChatRunner::ModelTurn {
        content: content.to_string(),
        tool_calls: Vec::new(),
        prompt_tokens: prompt,
        completion_tokens: completion,
    }
}

fn columns_turn(id: &str, view: &str) -> ChatRunner::ModelTurn {
    ChatRunner::ModelTurn {
        content: String::new(),
        tool_calls: vec![ChatRunner::ToolCallReq {
            id: id.to_string(),
            name: report_authoring::VIEW_COLUMNS_TOOL.to_string(),
            arguments: json!({ "view": view }),
        }],
        prompt_tokens: 30,
        completion_tokens: 6,
    }
}

fn tickets_by_priority() -> Value {
    json!({
        "name": "Tickets by priority",
        "spec": {
            "view": "tickets",
            "filters": [],
            "group_by": ["priority"],
            "measures": [{ "agg": "count" }],
            "viz": "bar"
        },
        "card": { "window_days": 30 }
    })
}

/// One ticket on the org's default board. The authoring verifier now runs a
/// draft through the real reporting path, so a scripted CHART answer needs a
/// row to draw: a fresh org has none, and a chart over zero rows is exactly
/// the failure the verifier is supposed to catch.
async fn seed_one_ticket(app: &Router, owner: &str) {
    let nav = send(
        app,
        axum::http::Method::GET,
        "/api/boards/nav",
        Some(owner),
        None,
    )
    .await;
    let nav = body_json(nav).await;
    let board = nav[0]["id"].as_str().expect("default board").to_string();
    let created = send(
        app,
        axum::http::Method::POST,
        "/api/tickets",
        Some(owner),
        Some(json!({ "board_id": board, "title": "Verifier fixture", "priority": "p2" })),
    )
    .await;
    assert_eq!(created.status(), 200, "ticket fixture");
}

async fn ledger_rows(pool: &PgPool, org_id: Uuid, user_id: Uuid) -> Vec<Value> {
    let rows: Vec<(String, i32, i32)> = sqlx::query_as(
        "SELECT surface, prompt_tokens, completion_tokens \
         FROM ai_usage_ledger WHERE org_id = $1 AND user_id = $2 ORDER BY created_at",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_all(pool)
    .await
    .expect("ledger read");
    rows.into_iter()
        .map(|(surface, prompt, completion)| {
            json!({ "surface": surface, "prompt_tokens": prompt, "completion_tokens": completion })
        })
        .collect()
}

#[tokio::test]
async fn describe_it_returns_a_validated_report_draft_and_writes_nothing() {
    let (pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "report-author-happy").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "happy").await;
    seed_one_ticket(&app, &owner).await;
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![
            columns_turn("c1", "tickets"),
            final_turn(150, 90, &tickets_by_priority().to_string()),
        ])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "transcript": "Tickets by priority as a bar chart, last thirty days."
        }),
    )
    .await;
    assert_eq!(response.status(), 200, "authoring must succeed");
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(true), "draft must validate: {body}");
    assert_eq!(body["saved"], json!(false), "authoring never saves");
    // The contract's one derivation decided the shape; the model did not send it.
    assert_eq!(body["draft"]["shape"], json!("chart"));
    // The draft was checked against the real reporting data: one round, clean.
    assert_eq!(body["verification"]["ran"], json!(true));
    assert_eq!(
        body["verification"]["attempts"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        body["verification"]["attempts"][0]["findings"],
        json!([]),
        "a chart with rows draws: {body}"
    );
    assert_eq!(
        body["verification"]["checked"].as_array().map(Vec::len),
        Some(5)
    );
    assert_eq!(body["draft"]["spec"]["view"], json!("tickets"));
    assert_eq!(body["draft"]["card"]["window_days"], json!(30));
    // The read-back is derived from the spec, so it says what the report does.
    assert_eq!(
        body["draft"]["reads"],
        json!(
            "A chart over tickets grouped by priority, showing a count of rows. It spans \
             the last 30 days, refreshes every hour, and sits half wide and regular tall."
        )
    );
    // The on-demand column tool was called and succeeded.
    assert_eq!(
        body["tool_calls"][0]["name"],
        json!(report_authoring::VIEW_COLUMNS_TOOL)
    );
    assert_eq!(body["tool_calls"][0]["argument"], json!("tickets"));
    assert_eq!(body["tool_calls"][0]["outcome"], json!("ok"));
    // A fresh description diffs against nothing → additions only.
    let diff = body["diff"].as_array().unwrap();
    assert!(diff
        .iter()
        .any(|d| d["op"] == json!("add") && d["path"] == json!("group_by/priority")));
    assert!(diff
        .iter()
        .any(|d| d["op"] == json!("add") && d["path"] == json!("card/window_days")));
    // Catalogue provenance is what the prompt actually carried.
    assert_eq!(
        body["catalogue"]["views"],
        json!(report_authoring::measure_prompt_footprint().2)
    );
    assert_eq!(body["catalogue"]["shapes"], json!(3));
    assert_eq!(body["catalogue"]["rules"], json!(3));
    assert!(body["catalogue"]["prompt_chars"].as_u64().unwrap() > 0);
    // Usage ledger row landed (caps bind across calls).
    let ledger = ledger_rows(&pool, org_id, user_id).await;
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0]["surface"], json!("general_chat"));
    assert_eq!(ledger[0]["prompt_tokens"], json!(180));
    assert_eq!(ledger[0]["completion_tokens"], json!(96));

    // NOTHING was stored: no definition exists for this org.
    let definitions = send(
        &app,
        axum::http::Method::GET,
        "/api/report-definitions",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(definitions.status(), 200);
    let body = body_json(definitions).await;
    assert_eq!(
        body["definitions"].as_array().map(Vec::len),
        Some(0),
        "authoring persists nothing: {body}"
    );
}

#[tokio::test]
async fn a_bad_model_answer_comes_back_typed_and_still_writes_nothing() {
    let (pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "report-author-bad").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "bad").await;
    // A spec naming a view the registry does not have.
    let bad = json!({
        "name": "Broken",
        "spec": {
            "view": "invoices",
            "group_by": [],
            "measures": [{ "agg": "count" }],
            "viz": "stat"
        },
        "card": { "window_days": 30 }
    });
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![final_turn(
            90,
            40,
            &bad.to_string(),
        )])),
    );

    let response = author(
        &app,
        &owner,
        json!({ "surface_key": "general_chat", "transcript": "something invalid" }),
    )
    .await;
    assert_eq!(
        response.status(),
        200,
        "the endpoint answers, it does not 5xx"
    );
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(false));
    assert_eq!(body["saved"], json!(false));
    assert!(body["draft"].is_null(), "no draft on a rejected answer");
    assert_eq!(body["issues"][0]["code"], json!("bad_spec_shape"));
    let ledger = ledger_rows(&pool, org_id, user_id).await;
    assert_eq!(ledger.len(), 1, "a rejected draft still costs tokens");
}

#[tokio::test]
async fn editing_diffs_against_the_current_draft_instead_of_nothing() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "report-author-edit").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "edit").await;
    seed_one_ticket(&app, &owner).await;
    // Same report plus a second dimension and a narrower window.
    let proposal = json!({
        "name": "Tickets by priority",
        "spec": {
            "view": "tickets",
            "filters": [],
            "group_by": ["priority", "status_name"],
            "measures": [{ "agg": "count" }],
            "viz": "bar"
        },
        "card": { "window_days": 7 }
    });
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![final_turn(
            120,
            70,
            &proposal.to_string(),
        )])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "transcript": "Also break it down by status, and only the last week.",
            "name": "Tickets by priority",
            "spec": {
                "view": "tickets",
                "filters": [],
                "group_by": ["priority"],
                "measures": [{ "agg": "count" }],
                "viz": "bar"
            },
            "card": { "window_days": 30 }
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(true), "{body}");
    let diff = body["diff"].as_array().unwrap();
    // The added dimension is an add; the one that was already there is not in
    // the diff at all.
    assert!(diff
        .iter()
        .any(|d| d["op"] == json!("add") && d["path"] == json!("group_by/status name")));
    assert!(
        !diff.iter().any(|d| d["path"] == json!("group_by/priority")),
        "an unchanged dimension is not a change: {diff:?}"
    );
    let window = diff
        .iter()
        .find(|d| d["path"] == json!("card/window_days"))
        .expect("the window change is in the diff");
    assert_eq!(window["op"], json!("change"));
    assert_eq!(window["before"], json!(30));
    assert_eq!(window["after"], json!(7));
    // The unchanged parts are absent too.
    assert!(!diff.iter().any(|d| d["path"] == json!("view")));
}

#[tokio::test]
async fn a_current_draft_that_is_not_saveable_is_refused_before_the_model_call() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "report-author-base").await;
    // No admit kit on purpose: the base check must run first, so this answers
    // 422 rather than the 403 an un-admitted AI call would give.
    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "transcript": "anything",
            "spec": {
                "view": "tickets",
                "filters": [],
                "group_by": [],
                "measures": [],
                "viz": "table"
            },
            "card": { "window_days": 30 }
        }),
    )
    .await;
    assert_eq!(response.status(), 422);
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("validation_failed"));

    // Dashboard authoring starts fresh; a report edit base is refused typed.
    let response = author(
        &app,
        &owner,
        json!({
            "target": "dashboard",
            "surface_key": "general_chat",
            "transcript": "anything",
            "name": "Existing report"
        }),
    )
    .await;
    assert_eq!(response.status(), 422);
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("validation_failed"));

    // Half a draft is a caller bug, not a fresh generation.
    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "transcript": "anything",
            "card": { "window_days": 30 }
        }),
    )
    .await;
    assert_eq!(response.status(), 422);

    // A pasted document is not a description: refused typed, never truncated.
    let long = "x".repeat(report_authoring::MAX_TRANSCRIPT_CHARS + 1);
    let response = author(
        &app,
        &owner,
        json!({ "surface_key": "general_chat", "transcript": long }),
    )
    .await;
    assert_eq!(response.status(), 422);
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("validation_failed"));
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains(&report_authoring::MAX_TRANSCRIPT_CHARS.to_string()));
}

#[tokio::test]
async fn ai_admission_is_the_existing_path() {
    let (_pool, app) = test_state().await;
    // No admit kit: AI features are off by default → typed refusal, not a run.
    let owner = register_fresh_org(&app, "report-author-refused").await;
    let response = author(
        &app,
        &owner,
        json!({ "surface_key": "general_chat", "transcript": "anything" }),
    )
    .await;
    assert_eq!(
        response.status(),
        403,
        "an un-admitted AI call is refused typed on the shared edge"
    );
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("ai_features_disabled"));

    // A dashboard request rides the same admission path and refusal envelope.
    let response = author(
        &app,
        &owner,
        json!({
            "target": "dashboard",
            "surface_key": "general_chat",
            "transcript": "A service desk overview."
        }),
    )
    .await;
    assert_eq!(response.status(), 403);
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("ai_features_disabled"));
}

/// A whole-dashboard draft checks every card through the real reporting path,
/// returns a canonical arrangement, and writes nothing.
#[tokio::test]
async fn a_dashboard_draft_checks_every_card_and_returns_an_arrangement() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "report-author-dashboard").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "dash").await;
    seed_one_ticket(&app, &owner).await;

    let dashboard = json!({
        "name": "Service desk overview",
        "cards": [
            {
                "name": "Tickets by priority",
                "spec": {
                    "view": "tickets",
                    "filters": [],
                    "group_by": ["priority"],
                    "measures": [{ "agg": "count" }],
                    "viz": "bar"
                },
                "card": {
                    "size": { "span": "half", "height": "regular" },
                    "window_days": 30
                }
            },
            {
                "name": "Open tickets",
                "spec": {
                    "view": "tickets",
                    "filters": [],
                    "group_by": [],
                    "measures": [{ "agg": "count" }],
                    "viz": "stat"
                },
                "card": {
                    "size": { "span": "third", "height": "compact" },
                    "window_days": 30
                }
            }
        ],
        "arrangement": [1, 1, 9]
    });
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![final_turn(
            140,
            70,
            &dashboard.to_string(),
        )])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "target": "dashboard",
            "surface_key": "general_chat",
            "transcript": "A service desk overview with two cards."
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(true), "{body}");
    assert_eq!(body["saved"], json!(false));
    assert!(
        body.get("draft").is_none(),
        "dashboard target returns no single draft"
    );
    assert_eq!(body["dashboard"]["cards"].as_array().map(Vec::len), Some(2));
    assert_eq!(body["dashboard"]["valid"], json!(true));
    assert_eq!(
        body["dashboard"]["arrangement"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["card_index"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![1, 0],
        "duplicate and out-of-range references are normalized; the missing card is appended"
    );
    assert_eq!(body["dashboard"]["arrangement"][0]["span"], json!("third"));
    assert_eq!(body["dashboard"]["arrangement"][1]["span"], json!("half"));
    let kinds: Vec<&str> = body["dashboard"]["arrangement_adjustments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"duplicate"));
    assert!(kinds.contains(&"out_of_range"));
    assert!(kinds.contains(&"missing"));
    assert_eq!(body["verification"]["ran"], json!(true));
    assert_eq!(body["verification"]["findings"], json!([]));
    assert_eq!(
        body["verification"]["attempts"].as_array().map(Vec::len),
        Some(1)
    );

    let list = send(
        &app,
        axum::http::Method::GET,
        "/api/report-definitions",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(list.status(), 200);
    let list = body_json(list).await;
    assert_eq!(
        list["definitions"].as_array().map(Vec::len),
        Some(0),
        "an authoring draft is never stored"
    );
}

/// A zero-row card is caught by the verifier — through the real reporting
/// path, not a re-implementation — and the loop repairs it within the cap.
#[tokio::test]
async fn a_zero_row_draft_is_caught_by_the_real_run_and_repaired() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "report-author-zero").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "zero").await;
    // No ticket is seeded on purpose: a chart over tickets resolves to no
    // rows, which is the class this test exists for.
    let repaired = json!({
        "name": "Tickets in the window",
        "spec": {
            "view": "tickets",
            "filters": [],
            "group_by": [],
            "measures": [{ "agg": "count" }],
            "viz": "stat"
        },
        "card": { "window_days": 30 }
    });
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![
            final_turn(120, 60, &tickets_by_priority().to_string()),
            final_turn(120, 60, &repaired.to_string()),
        ])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "transcript": "Tickets by priority as a bar chart, last thirty days."
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(true), "{body}");
    assert_eq!(
        body["draft"]["shape"],
        json!("stat"),
        "the repair is the draft"
    );
    assert_eq!(body["issues"], json!([]));
    assert_eq!(body["verification"]["ran"], json!(true));
    assert_eq!(
        body["verification"]["attempts"].as_array().map(Vec::len),
        Some(2),
        "one check, one repair: {body}"
    );
    assert_eq!(
        body["verification"]["attempts"][0]["findings"][0]["kind"],
        json!("no_rows")
    );
    assert!(
        body["verification"]["attempts"][0]["findings"][0]["message"]
            .as_str()
            .unwrap()
            .contains("has no rows at this window"),
        "{body}"
    );
    assert_eq!(body["verification"]["attempts"][1]["findings"], json!([]));
    assert_eq!(
        body["verification"]["repaired"][0]["kind"],
        json!("no_rows")
    );
    assert_eq!(body["verification"]["findings"], json!([]));
}

/// On exhaustion the draft comes back with the failure named and `valid` is
/// false: a card the data cannot fill is never presented as clean.
#[tokio::test]
async fn a_draft_that_stays_undrawable_is_handed_back_with_its_failure() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "report-author-exhaust").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "exhaust").await;
    // The model repeats the same undrawable chart three times: round 0 and the
    // two repairs the cap allows.
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![
            final_turn(120, 60, &tickets_by_priority().to_string()),
            final_turn(120, 60, &tickets_by_priority().to_string()),
            final_turn(120, 60, &tickets_by_priority().to_string()),
        ])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "transcript": "Tickets by priority as a bar chart, last thirty days."
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(false));
    assert_eq!(body["saved"], json!(false));
    assert!(body["draft"].is_object(), "the draft is still handed back");
    assert_eq!(
        body["verification"]["attempts"].as_array().map(Vec::len),
        Some(3),
        "the cap is spent, not exceeded: {body}"
    );
    assert_eq!(
        body["verification"]["findings"][0]["kind"],
        json!("no_rows")
    );
    assert_eq!(body["issues"][0]["code"], json!("no_rows"));
    assert_eq!(body["usage"]["steps"], json!(3));
}

/// The extraction behind the verifier did not change the HTTP contract: an
/// undrawable card is the same typed 422, and a plain run is still a 200.
#[tokio::test]
async fn run_spec_still_answers_the_same_contract() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "report-author-runspec").await;
    // No ticket: the card cannot be drawn.
    let chart = json!({
        "view": "tickets",
        "filters": [],
        "group_by": ["priority"],
        "measures": [{ "agg": "count" }],
        "viz": "bar"
    });

    let with_card = json!({ "spec": chart, "card": { "window_days": 30 } });
    let response = send(
        &app,
        axum::http::Method::POST,
        "/api/reports/run-spec",
        Some(&owner),
        Some(with_card),
    )
    .await;
    assert_eq!(response.status(), 422, "an undrawable card is refused");
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("card_contract"));
    assert_eq!(body["error"]["shape"], json!("chart"));
    assert_eq!(body["error"]["failure"], json!("no_rows"));

    // The same spec without a card is a plain run: zero rows is a legitimate
    // page, not a refusal.
    let response = send(
        &app,
        axum::http::Method::POST,
        "/api/reports/run-spec",
        Some(&owner),
        Some(json!({ "spec": chart })),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["rows"], json!([]));
    assert_eq!(body["kind"], json!("tickets"));
    assert!(!body["columns"].as_array().unwrap().is_empty());
}

/// One final-answer turn for the loop measurement.
fn answer_turn_at(content: &str) -> ChatRunner::ModelTurn {
    final_turn(100, 40, content)
}

/// A verifier whose first `failing` calls report a zero-row chart, then clean.
struct ScriptedVerifier {
    failing: usize,
    seen: std::sync::Mutex<usize>,
}

impl ScriptedVerifier {
    fn failing(n: usize) -> Self {
        Self {
            failing: n,
            seen: std::sync::Mutex::new(0),
        }
    }
}

impl DraftVerifier for ScriptedVerifier {
    fn verify<'a>(
        &'a self,
        _spec: &'a core_reports::ReportSpec,
        _card: &'a core_reports::CardSpec,
        _scope: core_reports::Scope,
        _window: core_reports::RunWindow,
        _card_index: Option<usize>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<DraftFinding>> + Send + 'a>> {
        let mut seen = self.seen.lock().expect("seen lock poisoned");
        let round = *seen;
        *seen += 1;
        let fails = round < self.failing;
        Box::pin(async move {
            if fails {
                vec![DraftFinding::new(
                    "no_rows",
                    None,
                    "The chart has no rows at this window.".to_string(),
                )]
            } else {
                Vec::new()
            }
        })
    }
}

/// A dashboard answer with two valid cards in a controlled order.
fn dashboard_two_cards(arrangement: Value) -> Value {
    json!({
        "name": "Service desk overview",
        "cards": [
            {
                "name": "Tickets by priority",
                "spec": {
                    "view": "tickets",
                    "filters": [],
                    "group_by": ["priority"],
                    "measures": [{ "agg": "count" }],
                    "viz": "bar"
                },
                "card": { "window_days": 30 }
            },
            {
                "name": "Open tickets",
                "spec": {
                    "view": "tickets",
                    "filters": [],
                    "group_by": [],
                    "measures": [{ "agg": "count" }],
                    "viz": "stat"
                },
                "card": {
                    "window_days": 30,
                    "size": { "span": "third", "height": "compact" }
                }
            }
        ],
        "arrangement": arrangement
    })
}

/// A verifier that fails one named card every round, or only once.
struct DashboardCardVerifier {
    card: usize,
    always: bool,
    failed: std::sync::Mutex<bool>,
}

impl DashboardCardVerifier {
    fn once(card: usize) -> Self {
        Self {
            card,
            always: false,
            failed: std::sync::Mutex::new(false),
        }
    }

    fn always(card: usize) -> Self {
        Self {
            card,
            always: true,
            failed: std::sync::Mutex::new(false),
        }
    }
}

impl DraftVerifier for DashboardCardVerifier {
    fn verify<'a>(
        &'a self,
        _spec: &'a core_reports::ReportSpec,
        _card: &'a core_reports::CardSpec,
        _scope: core_reports::Scope,
        _window: core_reports::RunWindow,
        card_index: Option<usize>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<DraftFinding>> + Send + 'a>> {
        let failure = {
            let mut failed = self.failed.lock().expect("failed lock poisoned");
            let should_fail = card_index == Some(self.card) && (self.always || !*failed);
            if should_fail {
                *failed = true;
            }
            should_fail
        };
        let card = self.card;
        Box::pin(async move {
            if failure {
                vec![DraftFinding::new(
                    "no_rows",
                    Some(card),
                    "Card 2's chart has no rows at this window.".to_string(),
                )]
            } else {
                Vec::new()
            }
        })
    }
}

async fn run_dashboard_loop_with(
    turns: Vec<ChatRunner::ModelTurn>,
    verification: Verification<'_>,
) -> report_authoring::ReportAuthoringOutcome {
    let transport = ChatRunner::ScriptedTransport::new(turns);
    report_authoring::run_authoring_loop(
        &transport,
        "marula-test",
        report_authoring::AuthoringRun {
            transcript: "A service desk overview with two cards.",
            target: report_authoring::ReportAuthoringTarget::Dashboard,
            base: None,
            scope: core_reports::Scope::OrgWide,
            now: chrono::Utc::now(),
            max_steps: core_api::routes::workflow_authoring::MAX_AUTHORING_STEPS,
            verification,
        },
    )
    .await
}

async fn run_loop_with(
    turns: Vec<ChatRunner::ModelTurn>,
    verifier: ScriptedVerifier,
    rounds: usize,
) -> report_authoring::ReportAuthoringOutcome {
    let transport = ChatRunner::ScriptedTransport::new(turns);
    report_authoring::run_authoring_loop(
        &transport,
        "marula-test",
        report_authoring::AuthoringRun {
            transcript: "Tickets by priority as a bar chart.",
            target: report_authoring::ReportAuthoringTarget::Report,
            base: None,
            scope: core_reports::Scope::OrgWide,
            now: chrono::Utc::now(),
            max_steps: core_api::routes::workflow_authoring::MAX_AUTHORING_STEPS,
            verification: Verification::with_rounds(&verifier, rounds),
        },
    )
    .await
}

/// The deterministic measurement evidence. Runs two corpora through the REAL
/// registry validation and the real compile path, and — when a lane names its
/// evidence directory in `MARULA_EVIDENCE_DIR` — writes the report beneath it.
/// Without that variable it writes nothing: the report is lane evidence, which
/// is company material and must never land in this public tree.
#[tokio::test]
async fn measurement_report_is_recorded() {
    let realistic = vec![
        AuthoringSample {
            name: "chart".into(),
            candidate: tickets_by_priority().to_string(),
        },
        AuthoringSample {
            name: "stat".into(),
            candidate: json!({
                "name": "Total hours",
                "spec": {
                    "view": "time_entries",
                    "filters": [],
                    "group_by": [],
                    "measures": [{ "agg": "sum", "column": "minutes" }],
                    "viz": "stat"
                },
                "card": { "window_days": 7 }
            })
            .to_string(),
        },
        AuthoringSample {
            name: "table-with-filter".into(),
            candidate: json!({
                "name": "P1 tickets",
                "spec": {
                    "view": "tickets",
                    "filters": [{ "column": "priority", "op": "eq", "value": { "text": "p1" } }],
                    "group_by": [],
                    "measures": [{ "agg": "count" }],
                    "viz": "table"
                },
                "card": { "window_days": 1 }
            })
            .to_string(),
        },
        AuthoringSample {
            name: "fenced-chart".into(),
            candidate: format!("```json\n{}\n```", tickets_by_priority()),
        },
    ];
    let boundary = vec![
        AuthoringSample {
            name: "unknown-view".into(),
            candidate: json!({
                "spec": { "view": "invoices", "group_by": [], "measures": [{ "agg": "count" }], "viz": "stat" },
                "card": { "window_days": 30 }
            })
            .to_string(),
        },
        AuthoringSample {
            name: "unknown-column".into(),
            candidate: json!({
                "spec": {
                    "view": "tickets",
                    "group_by": ["nonsense"],
                    "measures": [{ "agg": "count" }],
                    "viz": "bar"
                },
                "card": { "window_days": 30 }
            })
            .to_string(),
        },
        AuthoringSample {
            name: "stat-with-dimension".into(),
            candidate: json!({
                "spec": {
                    "view": "tickets",
                    "group_by": ["priority"],
                    "measures": [{ "agg": "count" }],
                    "viz": "stat"
                },
                "card": { "window_days": 30 }
            })
            .to_string(),
        },
        AuthoringSample {
            name: "window-wider-than-refresh".into(),
            candidate: json!({
                "spec": {
                    "view": "tickets",
                    "group_by": ["priority"],
                    "measures": [{ "agg": "count" }],
                    "viz": "bar"
                },
                "card": { "window_days": 30, "refresh": { "every_minutes": 60, "reach_days": 7 } }
            })
            .to_string(),
        },
        AuthoringSample {
            name: "prose-only".into(),
            candidate: "I am not able to build that.".into(),
        },
    ];

    let dashboard_realistic = vec![
        AuthoringSample {
            name: "dashboard-valid".into(),
            candidate: dashboard_two_cards(json!([0, 1])).to_string(),
        },
        AuthoringSample {
            name: "dashboard-duplicate-missing-order".into(),
            candidate: dashboard_two_cards(json!([1, 1, 9])).to_string(),
        },
        AuthoringSample {
            name: "dashboard-duplicate-names".into(),
            candidate: json!({
                "cards": [
                    {
                        "name": "Tickets",
                        "spec": {
                            "view": "tickets",
                            "group_by": ["priority"],
                            "measures": [{ "agg": "count" }],
                            "viz": "bar"
                        },
                        "card": { "window_days": 30 }
                    },
                    {
                        "name": "Tickets",
                        "spec": {
                            "view": "tickets",
                            "group_by": [],
                            "measures": [{ "agg": "count" }],
                            "viz": "stat"
                        },
                        "card": { "window_days": 30 }
                    }
                ],
                "arrangement": [0, 1]
            })
            .to_string(),
        },
    ];
    let dashboard_boundary = vec![
        AuthoringSample {
            name: "dashboard-non-json".into(),
            candidate: "I cannot build that dashboard.".into(),
        },
        AuthoringSample {
            name: "dashboard-bad-card-shape".into(),
            candidate: json!({
                "cards": [
                    {
                        "name": "Broken",
                        "spec": {
                            "view": "tickets",
                            "group_by": ["priority"],
                            "measures": [{ "agg": "count" }],
                            "viz": "bar"
                        },
                        "card": { "window_days": "thirty" }
                    }
                ],
                "arrangement": [0]
            })
            .to_string(),
        },
        AuthoringSample {
            name: "dashboard-unknown-view".into(),
            candidate: json!({
                "cards": [
                    {
                        "name": "Unknown view",
                        "spec": {
                            "view": "invoices",
                            "group_by": [],
                            "measures": [{ "agg": "count" }],
                            "viz": "stat"
                        },
                        "card": { "window_days": 30 }
                    }
                ],
                "arrangement": [0]
            })
            .to_string(),
        },
        AuthoringSample {
            name: "dashboard-unknown-column".into(),
            candidate: json!({
                "cards": [
                    {
                        "name": "Unknown",
                        "spec": {
                            "view": "tickets",
                            "group_by": ["nonsense"],
                            "measures": [{ "agg": "count" }],
                            "viz": "bar"
                        },
                        "card": { "window_days": 30 }
                    }
                ],
                "arrangement": [0]
            })
            .to_string(),
        },
        AuthoringSample {
            name: "dashboard-too-many-cards".into(),
            candidate: json!({ "cards": (0..=report_authoring::MAX_DASHBOARD_CARDS).map(|_| json!({})).collect::<Vec<_>>() }).to_string(),
        },
    ];

    let now = chrono::Utc::now();
    let scope = core_reports::Scope::OrgWide;
    let realistic_measure = report_authoring::measure_corpus(&realistic, scope, now);
    let boundary_measure = report_authoring::measure_corpus(&boundary, scope, now);
    let dashboard_realistic_measure =
        report_authoring::measure_dashboard_corpus(&dashboard_realistic, scope, now);
    let dashboard_boundary_measure =
        report_authoring::measure_dashboard_corpus(&dashboard_boundary, scope, now);

    // The loop's own rates: three deterministic scenarios through the REAL
    // loop (the transport is scripted, the verifier answers from a script), so
    // the repair cap and the recording are measured rather than asserted.
    let clean = run_loop_with(
        vec![answer_turn_at(&tickets_by_priority().to_string())],
        ScriptedVerifier::failing(0),
        2,
    )
    .await;
    let repaired = run_loop_with(
        vec![
            answer_turn_at(&tickets_by_priority().to_string()),
            answer_turn_at(&tickets_by_priority().to_string()),
        ],
        ScriptedVerifier::failing(1),
        2,
    )
    .await;
    let exhausted = run_loop_with(
        vec![
            answer_turn_at(&tickets_by_priority().to_string()),
            answer_turn_at(&tickets_by_priority().to_string()),
            answer_turn_at(&tickets_by_priority().to_string()),
            answer_turn_at(&tickets_by_priority().to_string()),
        ],
        ScriptedVerifier::failing(usize::MAX),
        2,
    )
    .await;
    let loop_measure = report_authoring::measure_verification(&[clean, repaired, exhausted]);

    // Dashboard loop cases: clean, one failing card repaired, the same failure
    // surviving the cap, and a no-verifier outcome that must never be clean.
    let dashboard_answer = dashboard_two_cards(json!([0, 1])).to_string();
    let clean_card_verifier = DashboardCardVerifier::once(1);
    let dashboard_clean = run_dashboard_loop_with(
        vec![answer_turn_at(&dashboard_answer)],
        Verification::with_rounds(&clean_card_verifier, 2),
    )
    .await;
    let repaired_card_verifier = DashboardCardVerifier::once(1);
    let dashboard_repaired = run_dashboard_loop_with(
        vec![
            answer_turn_at(&dashboard_answer),
            answer_turn_at(&dashboard_answer),
        ],
        Verification::with_rounds(&repaired_card_verifier, 2),
    )
    .await;
    let exhausted_card_verifier = DashboardCardVerifier::always(1);
    let dashboard_exhausted = run_dashboard_loop_with(
        vec![
            answer_turn_at(&dashboard_answer),
            answer_turn_at(&dashboard_answer),
            answer_turn_at(&dashboard_answer),
            answer_turn_at(&dashboard_answer),
        ],
        Verification::with_rounds(&exhausted_card_verifier, 2),
    )
    .await;
    let dashboard_unchecked = run_dashboard_loop_with(
        vec![answer_turn_at(&dashboard_answer)],
        Verification::none(),
    )
    .await;
    let dashboard_loop_measure = report_authoring::measure_dashboard_verification(&[
        dashboard_clean.clone(),
        dashboard_repaired.clone(),
        dashboard_exhausted.clone(),
    ]);
    let (prompt_chars, column_chars, views) = report_authoring::measure_prompt_footprint();

    // The boundary MUST accept every realistic draft and reject every
    // malformed one — this is the registry holding, not the model.
    assert_eq!(
        realistic_measure.boundary_valid, realistic_measure.total,
        "every realistic draft validates: {realistic_measure:?}"
    );
    assert!(
        boundary_measure.boundary_rejected >= 4,
        "the boundary rejects each malformation class: {boundary_measure:?}"
    );
    // Per-class tallies, so a rate per failure class is readable from the
    // evidence rather than inferred from one aggregate.
    assert!(
        boundary_measure.issue_classes.len() >= 4,
        "each malformation is counted under its own class: {boundary_measure:?}"
    );
    assert!(boundary_measure
        .issue_classes
        .contains_key("window_wider_than_refresh"));
    assert!(boundary_measure.issue_classes.contains_key("not_json"));
    // The loop's mechanics, measured: one clean draft, one repaired in one
    // round, one handed back with its finding.
    assert_eq!(loop_measure.drafts, 3, "{loop_measure:?}");
    assert_eq!(loop_measure.failed, 2);
    assert_eq!(loop_measure.repaired, 1);
    assert_eq!(loop_measure.unrepairable, 1);
    assert_eq!(loop_measure.rounds_to_repair, vec![2]);
    assert_eq!(
        dashboard_realistic_measure.boundary_valid, dashboard_realistic_measure.total,
        "every realistic dashboard validates: {dashboard_realistic_measure:?}"
    );
    assert!(
        dashboard_boundary_measure.boundary_rejected >= 4,
        "the dashboard boundary rejects each malformation: {dashboard_boundary_measure:?}"
    );
    for class in [
        "not_json",
        "bad_card_shape",
        "unknown_column",
        "too_many_cards",
    ] {
        assert!(
            dashboard_boundary_measure.issue_classes.contains_key(class),
            "missing dashboard issue class {class}: {dashboard_boundary_measure:?}"
        );
    }
    assert!(
        dashboard_clean.valid(),
        "clean dashboard: {:?}",
        dashboard_clean.issues
    );
    assert!(
        dashboard_repaired.valid(),
        "repaired dashboard: {:?}",
        dashboard_repaired.issues
    );
    assert!(!dashboard_exhausted.valid());
    assert!(!dashboard_unchecked.valid());
    assert!(!dashboard_unchecked.verification.ran);
    assert_eq!(dashboard_loop_measure.drafts, 3);
    assert_eq!(dashboard_loop_measure.cards, 6);
    assert_eq!(dashboard_loop_measure.failed_cards, 2);
    assert_eq!(dashboard_loop_measure.repaired_cards, 1);
    assert_eq!(dashboard_loop_measure.unrepairable_cards, 1);
    assert_eq!(dashboard_loop_measure.by_class.get("no_rows"), Some(&4));

    let report = json!({
        "lane": "p46-authoring-draft",
        "catalogue": {
            "views": views,
            "shapes": core_reports::shape_catalogue().len(),
            "rules": core_reports::rules().len(),
        },
        "prompt_footprint": {
            "prompt_chars": prompt_chars,
            "column_inventory_chars": column_chars,
            "prompt_with_columns_chars": prompt_chars + column_chars,
            "column_share_pct": ((column_chars as f64
                / (prompt_chars + column_chars) as f64) * 100.0).round(),
            "note": "The prompt does not grow when a column is added; the inventory \
                     column does. With the compact catalogue the rules prose still dominates, so \
                     inlining today would cost the share printed, and that share \
                     rises with every column."
        },
        "realistic_corpus": realistic_measure,
        "boundary_corpus": boundary_measure,
        "dashboard_realistic_corpus": dashboard_realistic_measure,
        "dashboard_boundary_corpus": dashboard_boundary_measure,
        "verification_loop": loop_measure,
        "dashboard_verification_loop": dashboard_loop_measure,
        "dashboard_unchecked_valid": dashboard_unchecked.valid(),
        "note": "Deterministic (ScriptedTransport) corpus through the REAL \
                 registry validation and the real compile path. `realistic_corpus` \
                 = plausible model answers (all must validate). `boundary_corpus` = \
                 deliberate malformations (the boundary must reject each). This \
                 measures the boundary and the prompt footprint, not a live \
                 model's rate. `verification_loop` measures the LOOP (check, \
                 repair cap, recording) with a scripted verifier: it says \
                 nothing about how often a real model repairs a real card, \
                 which only a run with a live provider can measure.",
    });
    // This lane's own block: the verification classes, the loop's measured
    // behaviour, and the per-class refusal tallies the boundary produced.
    let verification_report = json!({
        "lane": "p46-draft-verification",
        "checks": report_authoring::verification_checks(),
        "repair_rounds_cap": report_authoring::MAX_VERIFICATION_ROUNDS,
        "verification_loop": loop_measure,
        "boundary_issue_classes": boundary_measure.issue_classes,
        "dashboard_verification_loop": dashboard_loop_measure,
        "dashboard_issue_classes": dashboard_boundary_measure.issue_classes,
        "dashboard_unchecked_valid": dashboard_unchecked.valid(),
        "note": "Deterministic. `verification_loop` runs the real loop three \
                 times with a scripted verifier (clean, repaired in one round, \
                 exhausted at the cap) and counts what the loop recorded. \
                 `boundary_issue_classes` counts the registry refusals each \
                 malformed candidate produced. Neither says how often a live \
                 model produces a valid draft or repairs a real card: that \
                 needs a provider this suite does not have.",
    });

    let Some(dir) = std::env::var_os("MARULA_EVIDENCE_DIR") else {
        return;
    };
    for (name, document) in [
        ("qa-p46-authoring-draft/measurement.json", &report),
        (
            "qa-p46-draft-verification/verification.json",
            &verification_report,
        ),
    ] {
        let path = std::path::Path::new(&dir).join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("evidence dir");
        }
        std::fs::write(&path, serde_json::to_string_pretty(document).unwrap())
            .expect("write measurement");
    }
}
