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
            target: report_authoring::AuthoringTarget::Report,
            transcript: "Tickets by priority as a bar chart.",
            base: None,
            scope: core_reports::Scope::OrgWide,
            now: chrono::Utc::now(),
            max_steps: core_api::routes::workflow_authoring::MAX_AUTHORING_STEPS,
            verification: Verification::with_rounds(&verifier, rounds),
        },
    )
    .await
}

async fn run_dashboard_loop_with(
    turns: Vec<ChatRunner::ModelTurn>,
    verifier: ScriptedVerifier,
    rounds: usize,
) -> report_authoring::ReportAuthoringOutcome {
    let transport = ChatRunner::ScriptedTransport::new(turns);
    report_authoring::run_authoring_loop(
        &transport,
        "marula-test",
        report_authoring::AuthoringRun {
            target: report_authoring::AuthoringTarget::Dashboard,
            transcript: "A dashboard of ticket cards.",
            base: None,
            scope: core_reports::Scope::OrgWide,
            now: chrono::Utc::now(),
            max_steps: report_authoring::MAX_DASHBOARD_AUTHORING_STEPS,
            verification: Verification::with_rounds(&verifier, rounds),
        },
    )
    .await
}

fn dashboard_answer_json(cards: Vec<Value>, arrangement: Option<Value>) -> String {
    dashboard_answer(cards, arrangement).to_string()
}

fn dashboard_card(key: &str, name: &str, spec: Value, card: Value) -> Value {
    json!({ "key": key, "name": name, "spec": spec, "card": card })
}

fn dashboard_answer(cards: Vec<Value>, arrangement: Option<Value>) -> Value {
    let mut body = json!({ "name": "Ops overview", "cards": cards });
    if let Some(arrangement) = arrangement {
        body["arrangement"] = arrangement;
    }
    body
}

#[tokio::test]
async fn describe_it_returns_a_dashboard_draft_and_writes_nothing() {
    let (pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "dashboard-author-happy").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "dhappy").await;
    seed_one_ticket(&app, &owner).await;
    let chart = tickets_by_priority();
    let stat = json!({
        "view": "tickets",
        "filters": [],
        "group_by": [],
        "measures": [{ "agg": "count" }],
        "viz": "stat"
    });
    let dashboard = dashboard_answer(
        vec![
            dashboard_card(
                "open",
                "Open tickets",
                chart["spec"].clone(),
                json!({ "window_days": 30 }),
            ),
            dashboard_card("total", "Total tickets", stat, json!({ "window_days": 30 })),
        ],
        Some(json!([
            { "card": "total", "span": "full", "height": "tall", "row": 2 },
            { "card": "open" }
        ])),
    );
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![
            columns_turn("c1", "tickets"),
            final_turn(180, 110, &dashboard.to_string()),
        ])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "target": "dashboard",
            "transcript": "A dashboard with open tickets and a total count.",
            "max_steps": 2
        }),
    )
    .await;
    assert_eq!(response.status(), 200, "dashboard authoring succeeds");
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(true), "{body}");
    assert_eq!(body["saved"], json!(false));
    assert!(body.get("draft").is_none(), "dashboard has no single draft");
    assert_eq!(body["issues"], json!([]));
    assert_eq!(body["dashboard"]["name"], json!("Ops overview"));
    assert!(body["dashboard"]["reads"]
        .as_str()
        .unwrap()
        .contains("dashboard of 2 cards"));
    assert_eq!(body["dashboard"]["cards"].as_array().map(Vec::len), Some(2));
    assert_eq!(body["dashboard"]["cards"][0]["shape"], json!("chart"));
    assert_eq!(body["dashboard"]["cards"][1]["shape"], json!("stat"));
    assert!(body["dashboard"]["cards"][0]["diff"]
        .as_array()
        .is_some_and(|diff| !diff.is_empty()));
    // Arrangement order and the size override written back into the card.
    assert_eq!(body["dashboard"]["arrangement"][0]["card_index"], json!(1));
    assert_eq!(body["dashboard"]["arrangement"][0]["span"], json!("full"));
    assert_eq!(body["dashboard"]["arrangement"][0]["height"], json!("tall"));
    assert_eq!(
        body["dashboard"]["cards"][1]["card"]["size"]["span"],
        json!("full")
    );
    assert_eq!(
        body["dashboard"]["cards"][1]["card"]["size"]["height"],
        json!("tall")
    );
    assert_eq!(body["dashboard"]["arrangement"][1]["card_index"], json!(0));
    assert_eq!(body["verification"]["ran"], json!(true));
    assert_eq!(body["verification"]["findings"], json!([]));
    assert_eq!(
        body["verification"]["attempts"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        body["catalogue"]["max_cards"],
        json!(report_authoring::MAX_DASHBOARD_CARDS)
    );
    assert_eq!(body["catalogue"]["max_steps"], json!(2));
    assert_eq!(
        body["catalogue"]["prompt_chars"],
        json!(report_authoring::measure_dashboard_prompt_footprint().0)
    );
    assert_eq!(
        body["tool_calls"][0]["name"],
        json!(report_authoring::VIEW_COLUMNS_TOOL)
    );
    let ledger = ledger_rows(&pool, org_id, user_id).await;
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0]["surface"], json!("general_chat"));
    let definitions = send(
        &app,
        axum::http::Method::GET,
        "/api/report-definitions",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        body_json(definitions).await["definitions"]
            .as_array()
            .map(Vec::len),
        Some(0),
        "dashboard authoring persists nothing"
    );
}

#[tokio::test]
async fn a_zero_row_dashboard_card_is_repaired_through_the_real_run() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "dashboard-author-repair").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "drepair").await;
    let chart = tickets_by_priority();
    let first = dashboard_answer(
        vec![dashboard_card(
            "open",
            "Open tickets",
            chart["spec"].clone(),
            chart["card"].clone(),
        )],
        None,
    );
    let repaired = dashboard_answer(
        vec![dashboard_card(
            "total",
            "Total tickets",
            json!({
                "view": "tickets",
                "filters": [],
                "group_by": [],
                "measures": [{ "agg": "count" }],
                "viz": "stat"
            }),
            json!({ "window_days": 30 }),
        )],
        None,
    );
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![
            final_turn(120, 60, &first.to_string()),
            final_turn(120, 60, &repaired.to_string()),
        ])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "target": "dashboard",
            "transcript": "A chart of tickets by priority."
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(true), "{body}");
    assert_eq!(body["dashboard"]["cards"][0]["shape"], json!("stat"));
    assert_eq!(
        body["verification"]["attempts"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        body["verification"]["attempts"][0]["findings"][0]["kind"],
        json!("no_rows")
    );
    assert_eq!(
        body["verification"]["attempts"][0]["findings"][0]["card_index"],
        json!(0)
    );
    assert_eq!(body["verification"]["repaired"][0]["card_index"], json!(0));
    assert_eq!(body["verification"]["findings"], json!([]));
}

#[tokio::test]
async fn a_dashboard_that_stays_undrawable_names_its_card_and_is_not_valid() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "dashboard-author-exhaust").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "dexhaust").await;
    let chart = tickets_by_priority();
    let answer = dashboard_answer(
        vec![
            dashboard_card(
                "open",
                "Open tickets",
                chart["spec"].clone(),
                chart["card"].clone(),
            ),
            dashboard_card(
                "more",
                "More tickets",
                chart["spec"].clone(),
                chart["card"].clone(),
            ),
        ],
        None,
    )
    .to_string();
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![
            final_turn(120, 60, &answer),
            final_turn(120, 60, &answer),
            final_turn(120, 60, &answer),
        ])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "target": "dashboard",
            "transcript": "Two ticket charts."
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(false));
    assert_eq!(body["saved"], json!(false));
    assert_eq!(
        body["dashboard"]["cards"].as_array().map(Vec::len),
        Some(2),
        "the draft is still handed back"
    );
    assert_eq!(
        body["verification"]["attempts"].as_array().map(Vec::len),
        Some(3),
        "the cap is spent, not exceeded"
    );
    assert_eq!(
        body["verification"]["findings"][0]["kind"],
        json!("no_rows")
    );
    assert_eq!(body["verification"]["findings"][0]["card_index"], json!(0));
    let issue = &body["issues"][0];
    assert_eq!(issue["code"], json!("no_rows"));
    assert_eq!(issue["card_index"], json!(0));
    assert_eq!(
        body["catalogue"]["max_steps"],
        json!(report_authoring::MAX_DASHBOARD_AUTHORING_STEPS)
    );
    assert_eq!(body["usage"]["steps"], json!(3));
}

#[tokio::test]
async fn a_dashboard_request_with_an_edit_base_is_refused_typed() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "dashboard-author-base").await;
    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "target": "dashboard",
            "transcript": "A dashboard.",
            "spec": tickets_by_priority()["spec"],
            "card": tickets_by_priority()["card"]
        }),
    )
    .await;
    assert_eq!(response.status(), 422);
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("validation_failed"));
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("transcript only"),
        "{body}"
    );
}

#[tokio::test]
async fn ai_admission_is_the_existing_path_for_dashboards_too() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "dashboard-author-refused").await;
    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "target": "dashboard",
            "transcript": "A dashboard."
        }),
    )
    .await;
    assert_eq!(response.status(), 403);
    let body = body_json(response).await;
    assert_eq!(body["error"]["reason"], json!("ai_features_disabled"));
}

#[tokio::test]
async fn described_dashboard_cards_save_and_render_through_existing_routes() {
    let (_pool, app) = test_state().await;
    let owner = register_fresh_org(&app, "dashboard-author-render").await;
    let (user_id, org_id) = me_ids(&app, &owner).await;
    seed_admit_kit(&app, &owner, user_id, "drender").await;
    seed_one_ticket(&app, &owner).await;
    let chart = tickets_by_priority();
    let answer = dashboard_answer(
        vec![dashboard_card(
            "open",
            "Open tickets",
            chart["spec"].clone(),
            json!({ "window_days": 30 }),
        )],
        Some(json!([{ "card": "open", "span": "half", "height": "regular" }])),
    );
    ChatRunner::seed_transport_for_org(
        org_id,
        Arc::new(ChatRunner::ScriptedTransport::new(vec![final_turn(
            120,
            80,
            &answer.to_string(),
        )])),
    );

    let response = author(
        &app,
        &owner,
        json!({
            "surface_key": "general_chat",
            "target": "dashboard",
            "transcript": "Open tickets by priority."
        }),
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    assert_eq!(body["valid"], json!(true), "{body}");
    let card = &body["dashboard"]["cards"][0];
    let created = send(
        &app,
        axum::http::Method::POST,
        "/api/report-definitions",
        Some(&owner),
        Some(json!({
            "name": "Open tickets",
            "spec": card["spec"],
            "card": card["card"],
            "scope": "self",
            "idempotency_key": "described-dashboard-card-1"
        })),
    )
    .await;
    assert_eq!(
        created.status(),
        200,
        "existing definition route creates the card"
    );
    let created = body_json(created).await;
    let definition_id = created["id"].as_str().expect("definition id").to_string();
    let widget_id = format!("definition:{definition_id}");
    let arrangement = json!({
        "version": 2,
        "widgets": [{ "id": widget_id.clone(), "size": card["card"]["size"] }]
    });
    let saved = send(
        &app,
        axum::http::Method::PUT,
        "/api/settings/user",
        Some(&owner),
        Some(json!({ "key": "dashboards.widgets", "value": arrangement.to_string() })),
    )
    .await;
    assert_eq!(
        saved.status(),
        200,
        "existing settings route writes the arrangement"
    );

    let snapshot = send(
        &app,
        axum::http::Method::GET,
        "/api/dashboards/me/snapshot",
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(snapshot.status(), 200);
    let snapshot = body_json(snapshot).await;
    assert_eq!(snapshot["order"], json!([widget_id.clone()]));
    let page = &snapshot["widgets"][widget_id.as_str()];
    assert!(
        page["rows"].is_array(),
        "the saved described card renders through the dashboard snapshot: {snapshot}"
    );
    assert!(!page["columns"]
        .as_array()
        .map(Vec::is_empty)
        .unwrap_or(true));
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

    let now = chrono::Utc::now();
    let scope = core_reports::Scope::OrgWide;
    let realistic_measure = report_authoring::measure_corpus(&realistic, scope, now);
    let boundary_measure = report_authoring::measure_corpus(&boundary, scope, now);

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
    let (prompt_chars, column_chars, views) = report_authoring::measure_prompt_footprint();

    // Dashboard samples: the same deterministic boundary exercise with the
    // multi-card envelope, plus the dashboard prompt footprint and loop rates.
    let chart = tickets_by_priority();
    let chart_spec = chart["spec"].clone();
    let chart_card = chart["card"].clone();
    let stat_spec = json!({
        "view": "tickets",
        "filters": [],
        "group_by": [],
        "measures": [{ "agg": "count" }],
        "viz": "stat"
    });
    let two_cards = || {
        vec![
            dashboard_card(
                "open",
                "Open tickets",
                chart_spec.clone(),
                chart_card.clone(),
            ),
            dashboard_card(
                "total",
                "Total tickets",
                stat_spec.clone(),
                chart_card.clone(),
            ),
        ]
    };
    let realistic_dashboard = vec![
        AuthoringSample {
            name: "two-cards".into(),
            candidate: dashboard_answer_json(two_cards(), None),
        },
        AuthoringSample {
            name: "arranged".into(),
            candidate: dashboard_answer_json(
                two_cards(),
                Some(json!([{ "card": "total", "span": "full", "height": "tall" }])),
            ),
        },
    ];
    let mut nine_cards = Vec::new();
    for index in 0..=report_authoring::MAX_DASHBOARD_CARDS {
        nine_cards.push(dashboard_card(
            &format!("card-{index}"),
            "Card",
            chart_spec.clone(),
            chart_card.clone(),
        ));
    }
    let boundary_dashboard = vec![
        AuthoringSample {
            name: "no-cards".into(),
            candidate: json!({ "cards": [] }).to_string(),
        },
        AuthoringSample {
            name: "too-many".into(),
            candidate: dashboard_answer_json(nine_cards, None),
        },
        AuthoringSample {
            name: "duplicate-key".into(),
            candidate: dashboard_answer_json(
                vec![
                    dashboard_card("same", "One", chart_spec.clone(), chart_card.clone()),
                    dashboard_card("same", "Two", chart_spec.clone(), chart_card.clone()),
                ],
                None,
            ),
        },
        AuthoringSample {
            name: "duplicate-arrangement".into(),
            candidate: dashboard_answer_json(
                two_cards(),
                Some(json!([{ "card": "open" }, { "card": "open" }])),
            ),
        },
        AuthoringSample {
            name: "unknown-arrangement".into(),
            candidate: dashboard_answer_json(two_cards(), Some(json!([{ "card": "missing" }]))),
        },
        AuthoringSample {
            name: "invalid-span".into(),
            candidate: dashboard_answer_json(
                two_cards(),
                Some(json!([{ "card": "open", "span": "giant" }])),
            ),
        },
        AuthoringSample {
            name: "prose-only".into(),
            candidate: "Here is a dashboard for you.".into(),
        },
    ];
    let realistic_dashboard_measure =
        report_authoring::measure_dashboard_corpus(&realistic_dashboard, scope, now);
    let boundary_dashboard_measure =
        report_authoring::measure_dashboard_corpus(&boundary_dashboard, scope, now);
    let dashboard_one = dashboard_answer_json(
        vec![dashboard_card(
            "open",
            "Open tickets",
            chart_spec.clone(),
            chart_card.clone(),
        )],
        None,
    );
    let dashboard_clean = run_dashboard_loop_with(
        vec![answer_turn_at(&dashboard_one)],
        ScriptedVerifier::failing(0),
        2,
    )
    .await;
    let dashboard_repaired = run_dashboard_loop_with(
        vec![
            answer_turn_at(&dashboard_one),
            answer_turn_at(&dashboard_one),
        ],
        ScriptedVerifier::failing(1),
        2,
    )
    .await;
    let dashboard_exhausted = run_dashboard_loop_with(
        vec![
            answer_turn_at(&dashboard_one),
            answer_turn_at(&dashboard_one),
            answer_turn_at(&dashboard_one),
            answer_turn_at(&dashboard_one),
        ],
        ScriptedVerifier::failing(usize::MAX),
        2,
    )
    .await;
    let dashboard_loop_measure = report_authoring::measure_verification(&[
        dashboard_clean,
        dashboard_repaired,
        dashboard_exhausted,
    ]);
    let (dashboard_prompt_chars, dashboard_column_chars, _) =
        report_authoring::measure_dashboard_prompt_footprint();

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
        realistic_dashboard_measure.boundary_valid, realistic_dashboard_measure.total,
        "every realistic dashboard validates: {realistic_dashboard_measure:?}"
    );
    assert!(
        boundary_dashboard_measure.boundary_rejected >= 6,
        "the dashboard boundary rejects each malformation class: {boundary_dashboard_measure:?}"
    );
    for code in [
        "no_cards",
        "too_many_cards",
        "duplicate_card_key",
        "duplicate_arrangement_card",
        "unknown_arrangement_card",
        "invalid_arrangement",
        "not_json",
    ] {
        assert!(
            boundary_dashboard_measure.issue_classes.contains_key(code),
            "dashboard boundary class {code} missing: {:?}",
            boundary_dashboard_measure.issue_classes
        );
    }
    assert!(
        realistic_dashboard_measure
            .card_counts
            .get(&2)
            .copied()
            .unwrap_or(0)
            >= 2,
        "card counts are recorded: {:?}",
        realistic_dashboard_measure.card_counts
    );
    assert_eq!(
        dashboard_loop_measure.drafts, 3,
        "{dashboard_loop_measure:?}"
    );
    assert_eq!(dashboard_loop_measure.failed, 2);
    assert_eq!(dashboard_loop_measure.repaired, 1);
    assert_eq!(dashboard_loop_measure.unrepairable, 1);
    assert_eq!(dashboard_loop_measure.rounds_to_repair, vec![2]);
    assert!(
        dashboard_prompt_chars > prompt_chars,
        "the dashboard prompt carries the multi-card instructions on top"
    );
    assert!(dashboard_column_chars > 0);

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
        "verification_loop": loop_measure,
        "dashboard_realistic_corpus": realistic_dashboard_measure,
        "dashboard_boundary_corpus": boundary_dashboard_measure,
        "dashboard_verification_loop": dashboard_loop_measure,
        "dashboard_prompt_footprint": {
            "prompt_chars": dashboard_prompt_chars,
            "column_inventory_chars": dashboard_column_chars,
            "prompt_with_columns_chars": dashboard_prompt_chars + dashboard_column_chars,
            "column_share_pct": ((dashboard_column_chars as f64
                / (dashboard_prompt_chars + dashboard_column_chars) as f64) * 100.0).round(),
            "max_cards": report_authoring::MAX_DASHBOARD_CARDS,
            "max_steps": report_authoring::MAX_DASHBOARD_AUTHORING_STEPS,
        },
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
        "dashboard_boundary_issue_classes": boundary_dashboard_measure.issue_classes,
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
