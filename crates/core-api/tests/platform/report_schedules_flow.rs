//! Report-schedule CRUD flow (the private build tracker R4) through the REAL core-api
//! router.
//!
//! Purpose: the scheduled-delivery admin contract over HTTP —
//! 1. Admin CRUD round-trip riding the instant-first write path: create
//!    returns read-your-write `mutation` metadata and a materialized
//!    next-run preview; updates enforce the version gate (typed
//!    `version_conflict`); deletes echo the removed schedule.
//! 2. Idempotency: same key + same body replays the SAME response; only
//!    one row lands.
//! 3. Surface is owner/admin ONLY: builtin technicians (reporting:view)
//!    and even custom roles carrying the full reporting write matrix are
//!    both rejected — scheduling is org-wide delivery configuration.
//! 4. Validation fails closed with typed reasons: cadence shape, IANA
//!    zone, wall-clock time, window span, recipient and definition
//!    existence.
//! 5. The listing is cursor-paged and every row carries its next-run
//!    preview.
//! 6. Lifecycle events land in the outbox (`report_schedule.created` /
//!    `.updated` / `.deleted`).
//!
//! Database selection follows manifest_flow's contract:
//! MARULA_TEST_DATABASE_URL or DATABASE_URL (no schema reset).

use crate::common::{auth, body_json, register_org_token, send_headers as send, state_with};
use axum::Router;
use core_api::state::AppState;
use serde_json::{json, Value};
use uuid::Uuid;

async fn test_state() -> AppState {
    state_with(|config| config.secret_key = core_api::config::SecretKey::new([31; 32])).await
}

async fn register_org(app: &Router, slug: &str) -> String {
    register_org_token(app, "Delivery Co", slug).await
}

async fn me_id(app: &Router, token: &str) -> String {
    let response = send(
        app,
        axum::http::Method::GET,
        "/api/v1/me",
        &[auth(token)],
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "me must succeed");
    body_json(response).await["user_id"]
        .as_str()
        .expect("user id")
        .into()
}

async fn create_definition(app: &Router, token: &str, name: &str) -> String {
    let response = send(
        app,
        axum::http::Method::POST,
        "/api/v1/report-definitions",
        &[auth(token)],
        Some(json!({
            "name": name,
            "spec": {
                "view": "tickets",
                "filters": [],
                "group_by": ["status_name"],
                "measures": [{"agg": "count"}],
                "viz": "bar"
            },
            "scope": "org"
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "definition create must succeed");
    body_json(response).await["id"]
        .as_str()
        .expect("definition id")
        .into()
}

fn schedule_body(
    name: &str,
    definition_id: &str,
    recipients: &[String],
    mut patch: Value,
) -> Value {
    let mut body = json!({
        "name": name,
        "report_definition_id": definition_id,
        "recipients": recipients,
        "cadence": "weekly",
        "time_of_day": "08:00",
        "day_of_week": 0,
        "timezone": "UTC",
        "window_days": 14,
        "enabled": true
    });
    if let Some(map) = patch.as_object_mut() {
        for (k, v) in map {
            body[k] = v.clone();
        }
    }
    body
}

/// Creates a user with the builtin technician role (reporting:view only).
async fn provision_technician(state: &AppState, app: &Router, org_id: Uuid, email: &str) -> String {
    create_user_with_role(
        state,
        app,
        org_id,
        email,
        "SELECT id FROM roles WHERE org_id = $1 AND builtin = 'technician'",
    )
    .await
}

/// Creates a user with a CUSTOM role carrying the full reporting write
/// matrix but NO admin standing — the case that pins the extra
/// owner/admin gate on this surface.
async fn provision_report_author(
    state: &AppState,
    app: &Router,
    org_id: Uuid,
    email: &str,
) -> String {
    create_user_with_role(
        state,
        app,
        org_id,
        email,
        "SELECT id FROM roles WHERE org_id = $1 AND builtin IS NULL AND name = 'Report Author'",
    )
    .await
}

async fn create_user_with_role(
    state: &AppState,
    app: &Router,
    org_id: Uuid,
    email: &str,
    role_query: &str,
) -> String {
    let password_hash = core_api::auth::password::hash("author-password-1234").expect("hash");
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let role_id: Uuid = sqlx::query_scalar(role_query)
        .bind(org_id)
        .fetch_one(&mut *tx)
        .await
        .expect("role exists");
    let user_id = Uuid::now_v7();
    core_db::users::create_user(
        &mut *tx,
        user_id,
        org_id,
        email,
        "Author User",
        &password_hash,
        "UTC",
    )
    .await
    .expect("user insert");
    core_db::users::assign_role(&mut *tx, user_id, role_id)
        .await
        .expect("role assign");
    tx.commit().await.expect("commit");

    let response = send(
        app,
        axum::http::Method::POST,
        "/api/auth/login",
        &[],
        Some(json!({ "email": email, "password": "author-password-1234" })),
    )
    .await;
    assert_eq!(response.status(), 200, "user login must succeed");
    body_json(response).await["access_token"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Inserts the custom "Report Author" role for an org. The permission
/// encoding is the Permission enum's serde shape.
async fn seed_report_author_role(state: &AppState, org_id: Uuid) {
    let permissions = json!([
        {"matrix": {"module": "reporting", "action": "view"}},
        {"matrix": {"module": "reporting", "action": "create"}},
        {"matrix": {"module": "reporting", "action": "edit"}},
        {"matrix": {"module": "reporting", "action": "delete"}},
    ]);
    sqlx::query(
        "INSERT INTO roles (id, org_id, name, builtin, permissions, is_system) \
         VALUES ($1, $2, 'Report Author', NULL, $3, false)",
    )
    .bind(Uuid::now_v7())
    .bind(org_id)
    .bind(&permissions)
    .execute(&state.pool)
    .await
    .expect("custom role insert");
}

async fn org_id_of(state: &AppState, slug: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM orgs WHERE slug = $1")
        .bind(slug)
        .fetch_one(&state.pool)
        .await
        .expect("org row")
}

#[tokio::test]
async fn admin_crud_round_trip_with_next_run_preview() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("rsched-crud-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let bearer = [auth(&token)];
    let owner_id = me_id(&app, &token).await;
    let definition = create_definition(&app, &token, "Weekly ops digest").await;

    // CREATE: read-your-write metadata + materialized next-run preview.
    let (schedule_id, next_run) = {
        let response = send(
            &app,
            axum::http::Method::POST,
            "/api/v1/report-schedules",
            &bearer,
            Some(schedule_body(
                "Monday digest",
                &definition,
                std::slice::from_ref(&owner_id),
                json!({ "idempotency_key": "sched-create-1" }),
            )),
        )
        .await;
        let status = response.status();
        let body = body_json(response).await;
        assert_eq!(status, 200, "create must succeed: {body}");
        assert_eq!(body["name"], "Monday digest");
        assert_eq!(body["cadence"], "weekly");
        assert_eq!(body["day_of_week"], 0);
        assert_eq!(body["definition_name"], "Weekly ops digest");
        assert_eq!(body["mutation"]["seq"], 1, "first write is seq 1");
        assert_eq!(body["mutation"]["version"], 1);
        assert!(body["next_run_at"].is_string(), "preview materialized");
        let next_run = body["next_run_at"].as_str().unwrap().to_string();
        assert!(
            next_run.as_str() > "2",
            "preview is an RFC3339 instant: {next_run}"
        );
        (body["id"].as_str().unwrap().to_string(), next_run)
    };

    // GET one: the same view, matching preview.
    {
        let response = send(
            &app,
            axum::http::Method::GET,
            &format!("/api/v1/report-schedules/{schedule_id}"),
            &bearer,
            None,
        )
        .await;
        assert_eq!(response.status(), 200);
        let body = body_json(response).await;
        assert_eq!(body["next_run_at"].as_str().unwrap(), next_run);
    }

    // UPDATE: stale version is a typed conflict; current version applies.
    {
        let stale = schedule_body(
            "Monday digest",
            &definition,
            std::slice::from_ref(&owner_id),
            json!({ "version": 0, "cadence": "monthly", "day_of_week": null, "day_of_month": 1 }),
        );
        let response = send(
            &app,
            axum::http::Method::PUT,
            &format!("/api/v1/report-schedules/{schedule_id}"),
            &bearer,
            Some(stale),
        )
        .await;
        assert_eq!(response.status(), 409, "stale version must conflict");
        let body = body_json(response).await;
        assert_eq!(body["error"]["reason"], "version_conflict");

        let fresh = schedule_body(
            "Monday digest",
            &definition,
            std::slice::from_ref(&owner_id),
            json!({ "version": 1, "cadence": "monthly", "day_of_week": null, "day_of_month": 1 }),
        );
        let response = send(
            &app,
            axum::http::Method::PUT,
            &format!("/api/v1/report-schedules/{schedule_id}"),
            &bearer,
            Some(fresh),
        )
        .await;
        let status = response.status();
        let body = body_json(response).await;
        assert_eq!(status, 200, "current version applies: {body}");
        assert_eq!(body["cadence"], "monthly");
        assert_eq!(body["mutation"]["seq"], 2);
    }

    // DELETE: echo of the removed schedule.
    {
        let response = send(
            &app,
            axum::http::Method::DELETE,
            &format!("/api/v1/report-schedules/{schedule_id}"),
            &bearer,
            None,
        )
        .await;
        assert_eq!(response.status(), 200);
        let body = body_json(response).await;
        assert_eq!(body["id"].as_str().unwrap(), schedule_id);
        assert_eq!(body["mutation"]["seq"], 3, "delete is the third write");
    }

    // Lifecycle events in the outbox, one each.
    let org = org_id_of(&state, &slug).await;
    let events: (i64, i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE event_type='report_schedule.created'), \
                count(*) FILTER (WHERE event_type='report_schedule.updated'), \
                count(*) FILTER (WHERE event_type='report_schedule.deleted') \
         FROM outbox_events WHERE org_id = $1",
    )
    .bind(org)
    .fetch_one(&state.pool)
    .await
    .expect("events aggregate");
    assert_eq!(events, (1, 1, 1), "one created/updated/deleted event each");
}

#[tokio::test]
async fn idempotent_create_replays_the_same_schedule() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("rsched-idem-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let bearer = [auth(&token)];
    let owner_id = me_id(&app, &token).await;
    let definition = create_definition(&app, &token, "Daily digest").await;

    let body = schedule_body(
        "Daily digest",
        &definition,
        &[owner_id],
        json!({ "cadence": "daily", "day_of_week": null, "idempotency_key": "sched-idem-1" }),
    );
    let first = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/report-schedules",
        &bearer,
        Some(body.clone()),
    )
    .await;
    assert_eq!(first.status(), 200);
    let first_body = body_json(first).await;

    let replay = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/report-schedules",
        &bearer,
        Some(body),
    )
    .await;
    assert_eq!(replay.status(), 200);
    let replay_body = body_json(replay).await;

    assert_eq!(
        first_body["id"].as_str().unwrap(),
        replay_body["id"].as_str().unwrap(),
        "same key + same body replays the SAME schedule"
    );
    assert_eq!(
        first_body["mutation"]["seq"].as_i64().unwrap(),
        replay_body["mutation"]["seq"].as_i64().unwrap(),
        "replay carries the original write's sequence"
    );
}

#[tokio::test]
async fn surface_rejects_non_admins_even_with_reporting_grants() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("rsched-rbac-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let owner_id = me_id(&app, &token).await;
    let definition = create_definition(&app, &token, "RBAC digest").await;

    let org: Uuid = sqlx::query_scalar("SELECT id FROM orgs WHERE slug = $1")
        .bind(&slug)
        .fetch_one(&state.pool)
        .await
        .expect("org row");
    seed_report_author_role(&state, org).await;
    let technician = provision_technician(&state, &app, org, &format!("tech-{slug}.test")).await;
    let author = provision_report_author(&state, &app, org, &format!("author-{slug}.test")).await;

    // The body a reporting-granted non-admin would submit (their OWN id
    // is a valid recipient — the rejection is the ADMIN gate, not data).
    let author_user_id: String = {
        let response = send(
            &app,
            axum::http::Method::GET,
            "/api/v1/me",
            &[auth(&author)],
            None,
        )
        .await;
        body_json(response).await["user_id"]
            .as_str()
            .expect("author user id")
            .to_string()
    };
    let body = schedule_body(
        "author digest",
        &definition,
        std::slice::from_ref(&author_user_id),
        json!({ "idempotency_key": "sched-rbac-1" }),
    );

    // Builtin technician (reporting:view): reads and writes both 403.
    for (method, uri, body) in [
        (
            axum::http::Method::GET,
            "/api/v1/report-schedules".to_string(),
            None,
        ),
        (
            axum::http::Method::POST,
            "/api/v1/report-schedules".to_string(),
            Some(body.clone()),
        ),
    ] {
        let response = send(&app, method, &uri, &[auth(&technician)], body).await;
        assert_eq!(
            response.status(),
            403,
            "technician must not touch schedules"
        );
    }

    // Custom role with the FULL reporting write matrix, still not an
    // admin: the owner/admin gate is the second lock on this surface.
    let response = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/report-schedules",
        &[auth(&author)],
        Some(body),
    )
    .await;
    assert_eq!(
        response.status(),
        403,
        "reporting:create without admin standing must 403"
    );
    let parsed = body_json(response).await;
    assert_eq!(parsed["error"]["reason"], "forbidden");

    // The admin's own writes remain fine (definition + recipient valid).
    let response = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/report-schedules",
        &[auth(&token)],
        Some(schedule_body(
            "admin digest",
            &definition,
            &[owner_id],
            json!({}),
        )),
    )
    .await;
    assert_eq!(response.status(), 200, "admin creates cleanly");
}

#[tokio::test]
async fn validation_fails_closed_typed() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("rsched-valid-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let bearer = [auth(&token)];
    let owner_id = me_id(&app, &token).await;
    let definition = create_definition(&app, &token, "Valid digest").await;

    let cases: Vec<(Value, &str)> = vec![
        // Weekly without its day field.
        (
            schedule_body(
                "bad-weekly",
                &definition,
                std::slice::from_ref(&owner_id),
                json!({ "day_of_week": null }),
            ),
            "cadence weekly requires day_of_week",
        ),
        // Unknown IANA zone.
        (
            schedule_body(
                "bad-tz",
                &definition,
                std::slice::from_ref(&owner_id),
                json!({ "timezone": "Mars/Olympus" }),
            ),
            "unknown timezone",
        ),
        // Garbage wall clock.
        (
            schedule_body(
                "bad-time",
                &definition,
                std::slice::from_ref(&owner_id),
                json!({ "time_of_day": "25:99" }),
            ),
            "time_of_day",
        ),
        // Window span out of range.
        (
            schedule_body(
                "bad-window",
                &definition,
                std::slice::from_ref(&owner_id),
                json!({ "window_days": 400 }),
            ),
            "window_days",
        ),
        // Unknown definition reference.
        (
            schedule_body(
                "bad-def",
                &Uuid::now_v7().to_string(),
                std::slice::from_ref(&owner_id),
                json!({}),
            ),
            "report_definition_id",
        ),
        // Recipient outside the org.
        (
            schedule_body(
                "bad-recipient",
                &definition,
                &[Uuid::now_v7().to_string()],
                json!({}),
            ),
            "not a user of this org",
        ),
        // No recipients at all.
        (
            schedule_body("no-recipients", &definition, &[], json!({})),
            "at least one recipient",
        ),
    ];

    for (body, expect_fragment) in cases {
        let response = send(
            &app,
            axum::http::Method::POST,
            "/api/v1/report-schedules",
            &bearer,
            Some(body),
        )
        .await;
        let status = response.status();
        let parsed = body_json(response).await;
        assert_eq!(
            status, 422,
            "expected typed 422 for {expect_fragment}: {parsed}"
        );
        assert_eq!(parsed["error"]["reason"], "validation_failed");
        let message = parsed["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(expect_fragment),
            "message {message:?} should mention {expect_fragment}"
        );
    }
}

#[tokio::test]
async fn financial_schedule_recipients_must_hold_the_view_gate() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("rsched-gate-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let bearer = [auth(&token)];
    let owner_id = me_id(&app, &token).await;

    let response = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/report-definitions",
        &bearer,
        Some(json!({
            "name": "Financial digest",
            "spec": {
                "view": "profitability_daily",
                "filters": [],
                "group_by": ["client_id"],
                "measures": [{"agg": "count"}],
                "viz": "bar"
            },
            "scope": "org"
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "owner creates financial definition");
    let definition = body_json(response).await["id"]
        .as_str()
        .expect("definition id")
        .to_string();

    let org = org_id_of(&state, &slug).await;
    let tech_email = format!("tech-{slug}.test");
    let technician = provision_technician(&state, &app, org, &tech_email).await;
    let tech_id = {
        let response = send(
            &app,
            axum::http::Method::GET,
            "/api/v1/me",
            &[auth(&technician)],
            None,
        )
        .await;
        body_json(response).await["user_id"]
            .as_str()
            .expect("technician id")
            .to_string()
    };

    // A recipient without financial:read cannot be attached to the schedule.
    let rejected = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/report-schedules",
        &bearer,
        Some(schedule_body(
            "Blocked financial digest",
            &definition,
            std::slice::from_ref(&tech_id),
            json!({}),
        )),
    )
    .await;
    assert_eq!(rejected.status(), 422, "recipient gate fails closed");
    let rejected_body = body_json(rejected).await;
    let message = rejected_body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(
        message.contains("financial:read"),
        "message names the missing gate: {rejected_body}"
    );

    // A permitted recipient (the owner) saves cleanly.
    let created = send(
        &app,
        axum::http::Method::POST,
        "/api/v1/report-schedules",
        &bearer,
        Some(schedule_body(
            "Allowed financial digest",
            &definition,
            std::slice::from_ref(&owner_id),
            json!({}),
        )),
    )
    .await;
    assert_eq!(created.status(), 200, "permitted recipient saves");
    let created_body = body_json(created).await;
    let schedule_id = created_body["id"]
        .as_str()
        .expect("schedule id")
        .to_string();
    let version = created_body["mutation"]["version"].as_i64().unwrap_or(1);

    // Replacing the recipient on update re-checks the same gate.
    let rejected_update = send(
        &app,
        axum::http::Method::PUT,
        &format!("/api/v1/report-schedules/{schedule_id}"),
        &bearer,
        Some(schedule_body(
            "Allowed financial digest",
            &definition,
            std::slice::from_ref(&tech_id),
            json!({ "version": version }),
        )),
    )
    .await;
    assert_eq!(
        rejected_update.status(),
        422,
        "update re-checks recipient gate"
    );
}

#[tokio::test]
async fn listing_is_cursor_paged_with_previews() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("rsched-list-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let bearer = [auth(&token)];
    let owner_id = me_id(&app, &token).await;
    let definition = create_definition(&app, &token, "Listed digest").await;

    for name in ["alpha", "beta", "gamma"] {
        let response = send(
            &app,
            axum::http::Method::POST,
            "/api/v1/report-schedules",
            &bearer,
            Some(schedule_body(
                name,
                &definition,
                std::slice::from_ref(&owner_id),
                json!({ "cadence": "daily", "day_of_week": null, "time_of_day": "07:00" }),
            )),
        )
        .await;
        assert_eq!(response.status(), 200, "{name} must create");
    }

    // Page 1: two rows in (name, id) order + a cursor.
    let page1 = send(
        &app,
        axum::http::Method::GET,
        "/api/v1/report-schedules?limit=2",
        &bearer,
        None,
    )
    .await;
    assert_eq!(page1.status(), 200);
    let page1 = body_json(page1).await;
    let names: Vec<&str> = page1["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["alpha", "beta"]);
    assert!(
        page1["schedules"][0]["next_run_at"].is_string(),
        "preview present"
    );
    let cursor = page1["next_cursor"].as_str().expect("page 1 has a cursor");

    // Page 2: the remainder, no further cursor.
    let page2 = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/report-schedules?limit=2&cursor={cursor}"),
        &bearer,
        None,
    )
    .await;
    assert_eq!(page2.status(), 200);
    let page2 = body_json(page2).await;
    let names: Vec<&str> = page2["schedules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["gamma"]);
    assert!(
        page2["next_cursor"].is_null(),
        "exhausted page carries no cursor"
    );
}

// --- delivery history (R4 backend gap, backend-gaps lane) -----------------------

/// GET /{id}/deliveries surfaces the worker-written `report_deliveries`
/// ledger (0038) — paged, newest slot first, org-scoped total, bare 404
/// for a schedule outside scope.
#[tokio::test]
async fn delivery_history_reads_the_ledger_paged() {
    let state = test_state().await;
    let app = core_api::routes::build_router(state.clone());
    let slug = format!("rsched-deliv-{}", Uuid::now_v7().simple());
    let token = register_org(&app, &slug).await;
    let bearer = [auth(&token)];
    let owner_id = me_id(&app, &token).await;
    let definition = create_definition(&app, &token, "Ledger digest").await;

    let schedule_id: Uuid = {
        let response = send(
            &app,
            axum::http::Method::POST,
            "/api/v1/report-schedules",
            &bearer,
            Some(schedule_body(
                "Ledger schedule",
                &definition,
                std::slice::from_ref(&owner_id),
                json!({}),
            )),
        )
        .await;
        assert_eq!(response.status(), 200);
        let body = body_json(response).await;
        body["id"].as_str().unwrap().parse().unwrap()
    };

    // Seed the ledger directly (the worker owns these writes).
    let org = org_id_of(&state, &slug).await;
    let mut conn = state.pool.acquire().await.expect("pool conn");
    for n in 0..7i64 {
        core_db::report_schedules::record_delivery(
            &mut conn,
            &core_db::report_schedules::DeliveryRecord {
                id: Uuid::now_v7(),
                org_id: org,
                schedule_id,
                slot_at: chrono::DateTime::from_timestamp(1_700_000_000 + n * 86_400, 0)
                    .expect("slot"),
                status: if n % 3 == 0 { "failed" } else { "delivered" }.into(),
                detail: serde_json::json!({ "delivered": 1 }),
            },
        )
        .await
        .expect("seed delivery row");
    }

    // Page 1 (limit 3) + page 2 (offset 3) — newest first, total present.
    let response = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/report-schedules/{schedule_id}/deliveries?limit=3"),
        &bearer,
        None,
    )
    .await;
    assert_eq!(response.status(), 200, "history read must succeed");
    let page = body_json(response).await;
    assert_eq!(page["total"], 7);
    let rows = page["deliveries"].as_array().expect("deliveries list");
    assert_eq!(rows.len(), 3);
    assert!(
        rows.windows(2)
            .all(|w| w[0]["slot_at"].as_str().unwrap() >= w[1]["slot_at"].as_str().unwrap()),
        "newest slot first"
    );
    assert!(rows[0]["status"].is_string());
    assert!(rows[0]["detail"].is_object());

    let response = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/report-schedules/{schedule_id}/deliveries?limit=5&offset=3"),
        &bearer,
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let page2 = body_json(response).await;
    let rows2 = page2["deliveries"].as_array().expect("deliveries list");
    assert_eq!(rows2.len(), 4);
    assert_ne!(
        rows2[0]["id"], page["deliveries"][0]["id"],
        "pages do not overlap"
    );
    assert_eq!(page2["total"], 7);

    // A schedule outside scope is a bare 404 (RLS), not an empty list.
    let response = send(
        &app,
        axum::http::Method::GET,
        &format!("/api/v1/report-schedules/{}/deliveries", Uuid::now_v7()),
        &bearer,
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
}
