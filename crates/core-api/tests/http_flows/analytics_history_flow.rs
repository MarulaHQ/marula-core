//! Client lifecycle and recurring-revenue history HTTP flow (issue #527).
//!
//! Drives the real router against Postgres: lifecycle backfill/creation,
//! churn/reactivate validation, permission gating, audit + outbox rows in the
//! same transaction, explicit-only churn when contracts end, and the
//! recurring-revenue version/movement chain across create, edit, status
//! transitions, per-unit quantities and FX lock/unconverted handling.

use crate::common::{body_json, register_org, send, test_state};
use axum::http::Method;
use axum::Router;
use chrono::Utc;
use core_api::state::AppState;
use serde_json::{json, Value};
use uuid::Uuid;

fn day(offset_days: i64) -> String {
    (Utc::now().date_naive() + chrono::Duration::days(offset_days))
        .format("%Y-%m-%d")
        .to_string()
}

async fn me_org_id(app: &Router, token: &str) -> Uuid {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200, "me");
    let body = body_json(response).await;
    Uuid::parse_str(body["org_id"].as_str().expect("org_id")).expect("uuid")
}

async fn me_user_id(app: &Router, token: &str) -> String {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200, "me");
    let body = body_json(response).await;
    body["user_id"].as_str().expect("user_id").to_string()
}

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
        .expect("technician preset");
    core_db::users::assign_role(&state.pool, user_id, technician.id)
        .await
        .expect("assign role");
    let response = send(
        app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "email": email, "password": password })),
    )
    .await;
    assert_eq!(response.status(), 200, "technician login");
    body_json(response).await["access_token"]
        .as_str()
        .expect("token")
        .to_string()
}

async fn create_client(app: &Router, token: &str, name: &str, started: &str) -> Value {
    let response = send(
        app,
        Method::POST,
        "/api/v1/clients",
        Some(token),
        Some(json!({
            "name": name,
            "lifecycle_started_on": started,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "create client");
    body_json(response).await
}

async fn create_contract(app: &Router, token: &str, body: Value) -> Value {
    let mut body = body;
    body["idempotency_key"] = json!(Uuid::now_v7().to_string());
    let response = send(
        app,
        Method::POST,
        "/api/v1/contracts",
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(response.status(), 200, "create contract");
    body_json(response).await
}

async fn patch_contract(app: &Router, token: &str, id: &str, body: Value) -> Value {
    let mut body = body;
    body["idempotency_key"] = json!(Uuid::now_v7().to_string());
    let response = send(
        app,
        Method::PATCH,
        &format!("/api/v1/contracts/{id}"),
        Some(token),
        Some(body),
    )
    .await;
    assert_eq!(response.status(), 200, "patch contract");
    body_json(response).await
}

#[tokio::test]
async fn client_lifecycle_api_backfills_history_validates_and_gates_permissions() {
    let (state, app) = test_state().await;
    let slug = format!("lifecycle-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Lifecycle Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    let started = day(-120);
    let contract_start = day(-30);
    let future_start = day(1);
    let churn_on = day(-10);
    let before_reactivate_on = day(-11);
    let later_on = day(-5);

    let client = create_client(&app, &owner, "Lifecycle Client", &started).await;
    let client_id = client["id"].as_str().expect("client id").to_string();
    assert_eq!(client["lifecycle_state"], json!("active"));
    assert_eq!(client["lifecycle_started_on"], json!(started));
    assert!(client["lifecycle_ended_on"].is_null());
    assert!(client["lifecycle_end_reason"].is_null());

    // History starts with the opening active event, attributed to the actor.
    let history: Value = body_json(
        send(
            &app,
            Method::GET,
            &format!("/api/v1/clients/{client_id}/lifecycle"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(history["state"], json!("active"));
    assert_eq!(history["started_on"], json!(started));
    let events = history["events"].as_array().expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["state"], json!("active"));
    assert_eq!(events[0]["origin"], json!("live"));
    assert!(events[0]["actor_user_id"].is_string());

    // A client start date cannot be in the future either.
    let future_client = send(
        &app,
        Method::POST,
        "/api/v1/clients",
        Some(&owner),
        Some(json!({
            "name": "Future Client",
            "lifecycle_started_on": future_start,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(
        future_client.status(),
        422,
        "a future lifecycle start date is refused"
    );

    // An active contract whose status ends does not churn the client.
    let contract = create_contract(
        &app,
        &owner,
        json!({
            "client_id": client_id,
            "number": format!("L-{}", Uuid::now_v7().simple()),
            "name": "Lifecycle contract",
            "contract_type": "recurring",
            "status": "active",
            "currency": "USD",
            "effective_from": contract_start,
            "billing_frequency": "monthly",
            "billing_anchor": contract_start,
            "amount_minor": 100000,
        }),
    )
    .await;
    let contract_id = contract["id"].as_str().expect("contract id").to_string();
    patch_contract(&app, &owner, &contract_id, json!({ "status": "ended" })).await;
    let after_contract = body_json(
        send(
            &app,
            Method::GET,
            &format!("/api/v1/clients/{client_id}"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(
        after_contract["lifecycle_state"],
        json!("active"),
        "ending a contract never infers churn"
    );

    // A technician can read lifecycle history but cannot change it.
    let tech = technician_token(&state, &app, org_id, &slug).await;
    let tech_history = send(
        &app,
        Method::GET,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&tech),
        None,
    )
    .await;
    assert_eq!(tech_history.status(), 200, "clients:view reads history");

    // A restricted client's lifecycle history is absent to an unnamed viewer
    // (404, not 403: a refusal must not confirm the record exists).
    let owner_user_id = me_user_id(&app, &owner).await;
    sqlx::query!(
        "UPDATE clients SET restricted_to = $1 WHERE org_id = $2 AND id = $3",
        json!([owner_user_id]),
        org_id,
        Uuid::parse_str(&client_id).unwrap()
    )
    .execute(&state.pool)
    .await
    .expect("restrict client");
    let hidden = send(
        &app,
        Method::GET,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&tech),
        None,
    )
    .await;
    assert_eq!(
        hidden.status(),
        404,
        "restricted client hides lifecycle history"
    );
    let owner_history = send(
        &app,
        Method::GET,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(
        owner_history.status(),
        200,
        "owner bypasses the restriction"
    );

    let tech_change = send(
        &app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&tech),
        Some(json!({
            "state": "churned",
            "effective_on": day(-10),
            "reason": "Not allowed",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(
        tech_change.status(),
        403,
        "clients:edit gates lifecycle changes"
    );

    // Validation: reason required, dates bounded, transitions meaningful.
    for (body, label) in [
        (
            json!({"state":"churned","effective_on":churn_on,"idempotency_key":Uuid::now_v7().to_string()}),
            "churn without reason",
        ),
        (
            json!({"state":"churned","effective_on":day(-130),"reason":"too early","idempotency_key":Uuid::now_v7().to_string()}),
            "churn before start",
        ),
        (
            json!({"state":"churned","effective_on":day(120),"reason":"too far","idempotency_key":Uuid::now_v7().to_string()}),
            "churn dated in the future",
        ),
        (
            json!({"state":"active","effective_on":churn_on,"idempotency_key":Uuid::now_v7().to_string()}),
            "reactivate an active client",
        ),
    ] {
        let response = send(
            &app,
            Method::POST,
            &format!("/api/v1/clients/{client_id}/lifecycle"),
            Some(&owner),
            Some(body),
        )
        .await;
        assert_eq!(response.status(), 422, "{label}");
    }

    // Churn: effective date, reason, audit + outbox row; replay is idempotent.
    let churn_key = Uuid::now_v7().to_string();
    let churn_body = json!({
        "state": "churned",
        "effective_on": churn_on,
        "reason": "Moved in-house",
        "idempotency_key": churn_key,
    });
    let churned = send(
        &app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&owner),
        Some(churn_body.clone()),
    )
    .await;
    assert_eq!(churned.status(), 200, "churn succeeds");
    let churned = body_json(churned).await;
    assert_eq!(churned["lifecycle_state"], json!("churned"));
    assert_eq!(churned["lifecycle_ended_on"], json!(churn_on));
    assert_eq!(churned["lifecycle_end_reason"], json!("Moved in-house"));
    let replay = send(
        &app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&owner),
        Some(churn_body.clone()),
    )
    .await;
    assert_eq!(replay.status(), 200, "idempotent replay");
    assert_eq!(body_json(replay).await["lifecycle_state"], json!("churned"));
    // The same key and body cannot replay client A's snapshot against B.
    let other_client = create_client(&app, &owner, "Other Lifecycle Client", &started).await;
    let other_id = other_client["id"].as_str().expect("other client id");
    let cross_replay = send(
        &app,
        Method::POST,
        &format!("/api/v1/clients/{other_id}/lifecycle"),
        Some(&owner),
        Some(churn_body),
    )
    .await;
    assert_eq!(
        cross_replay.status(),
        409,
        "a replay key is bound to the client it wrote"
    );
    let other_history = body_json(
        send(
            &app,
            Method::GET,
            &format!("/api/v1/clients/{other_id}/lifecycle"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    assert_eq!(other_history["state"], json!("active"));
    let churn_events: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM client_lifecycle_events \
         WHERE org_id = $1 AND client_id = $2 AND state = 'churned'",
        org_id,
        Uuid::parse_str(&client_id).unwrap()
    )
    .fetch_one(&state.pool)
    .await
    .expect("churn events");
    assert_eq!(churn_events, 1, "replay wrote no second event");
    let churn_audit: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM audit_events WHERE org_id = $1 AND action = 'client.churned'",
        org_id
    )
    .fetch_one(&state.pool)
    .await
    .expect("churn audit");
    assert_eq!(churn_audit, 1, "audit row in the same transaction");
    let churn_outbox: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM outbox_events WHERE org_id = $1 AND event_type = 'client.churned'",
        org_id
    )
    .fetch_one(&state.pool)
    .await
    .expect("churn outbox");
    assert_eq!(churn_outbox, 1, "outbox event in the same transaction");

    // Can't churn twice; reactivation clears the current end fields.
    let twice = send(
        &app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&owner),
        Some(json!({
            "state": "churned",
            "effective_on": later_on,
            "reason": "Again",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(twice.status(), 422, "already churned");

    let before_reactivate = send(
        &app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&owner),
        Some(json!({
            "state": "active",
            "effective_on": before_reactivate_on,
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(
        before_reactivate.status(),
        422,
        "cannot precede the last effective lifecycle change"
    );

    let reactivated = send(
        &app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/lifecycle"),
        Some(&owner),
        Some(json!({
            "state": "active",
            "effective_on": later_on,
            "reason": "Signed a new agreement",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(reactivated.status(), 200, "reactivation succeeds");
    let reactivated = body_json(reactivated).await;
    assert_eq!(reactivated["lifecycle_state"], json!("active"));
    assert!(reactivated["lifecycle_ended_on"].is_null());
    assert!(reactivated["lifecycle_end_reason"].is_null());

    let history: Value = body_json(
        send(
            &app,
            Method::GET,
            &format!("/api/v1/clients/{client_id}/lifecycle"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let states: Vec<&str> = history["events"]
        .as_array()
        .expect("events")
        .iter()
        .map(|e| e["state"].as_str().expect("state"))
        .collect();
    assert_eq!(states, vec!["active", "churned", "active"]);
    let reactivated_audit: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM audit_events WHERE org_id = $1 AND action = 'client.reactivated'",
        org_id
    )
    .fetch_one(&state.pool)
    .await
    .expect("reactivated audit");
    assert_eq!(reactivated_audit, 1);
    let reactivated_outbox: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM outbox_events WHERE org_id = $1 AND event_type = 'client.reactivated'",
        org_id
    )
    .fetch_one(&state.pool)
    .await
    .expect("reactivated outbox");
    assert_eq!(reactivated_outbox, 1);
}

async fn versions(
    pool: &sqlx::PgPool,
    org_id: Uuid,
    contract_id: &str,
) -> Vec<(i32, String, bool, i64)> {
    let contract_id = Uuid::parse_str(contract_id).expect("contract uuid");
    sqlx::query!(
        "SELECT version_no, movement, included, monthly_amount_minor \
         FROM contract_revenue_versions \
         WHERE org_id = $1 AND contract_id = $2 ORDER BY version_no",
        org_id,
        contract_id
    )
    .fetch_all(pool)
    .await
    .expect("versions")
    .into_iter()
    .map(|r| (r.version_no, r.movement, r.included, r.monthly_amount_minor))
    .collect()
}

#[tokio::test]
async fn recurring_revenue_versions_append_only_on_mrr_facts_and_classify_movements() {
    let (state, app) = test_state().await;
    let slug = format!("revenue-{}", Uuid::now_v7().simple());
    let owner = register_org(&app, "Revenue Co", &slug).await["access_token"]
        .as_str()
        .expect("token")
        .to_string();
    let org_id = me_org_id(&app, &owner).await;
    let today = day(0);
    let client = create_client(&app, &owner, "Revenue Client", &day(-30)).await;
    let client_id = client["id"].as_str().expect("client id").to_string();

    // Recurring monthly: create -> new; notes edit appends nothing; two edits
    // on the same day append sequential expansion then contraction.
    let contract = create_contract(
        &app,
        &owner,
        json!({
            "client_id": client_id,
            "number": format!("R-{}", Uuid::now_v7().simple()),
            "name": "Managed services",
            "contract_type": "recurring",
            "status": "active",
            "currency": "USD",
            "effective_from": today,
            "billing_frequency": "monthly",
            "billing_anchor": today,
            "amount_minor": 100000,
        }),
    )
    .await;
    let contract_id = contract["id"].as_str().expect("contract id").to_string();
    assert_eq!(
        versions(&state.pool, org_id, &contract_id).await,
        vec![(1, "new".into(), true, 100_000)]
    );

    patch_contract(
        &app,
        &owner,
        &contract_id,
        json!({ "name": "Managed services — renamed", "notes": "MRR-neutral" }),
    )
    .await;
    assert_eq!(
        versions(&state.pool, org_id, &contract_id).await.len(),
        1,
        "MRR-neutral edits append no version"
    );

    patch_contract(
        &app,
        &owner,
        &contract_id,
        json!({ "amount_minor": 120000 }),
    )
    .await;
    patch_contract(&app, &owner, &contract_id, json!({ "amount_minor": 90000 })).await;
    assert_eq!(
        versions(&state.pool, org_id, &contract_id).await,
        vec![
            (1, "new".into(), true, 100_000),
            (2, "expansion".into(), true, 120_000),
            (3, "contraction".into(), true, 90_000),
        ]
    );

    // Movement view carries deltas and opening is excluded from movements.
    let deltas: Vec<(i32, Option<i64>, Option<i64>, bool)> = sqlx::query!(
        r#"SELECT version_no AS "version_no!",
                  delta_mrr_amount_minor,
                  delta_base_mrr_amount_minor,
                  is_opening AS "is_opening!"
           FROM ops.v1_contract_revenue_movements
           WHERE org_id = $1 AND contract_id = $2
           ORDER BY version_no"#,
        org_id,
        Uuid::parse_str(&contract_id).unwrap()
    )
    .fetch_all(&state.pool)
    .await
    .expect("movements")
    .into_iter()
    .map(|r| {
        (
            r.version_no,
            r.delta_mrr_amount_minor,
            r.delta_base_mrr_amount_minor,
            r.is_opening,
        )
    })
    .collect();
    assert_eq!(
        deltas,
        vec![
            (1, Some(100_000), Some(100_000), false),
            (2, Some(20_000), Some(20_000), false),
            (3, Some(-30_000), Some(-30_000), false),
        ]
    );

    // Reassigning the contract to another client appends a version so the
    // historical fact stays with the old client and the new MRR with the new
    // one; the movement is other because no amount changed.
    let second_client = create_client(&app, &owner, "Revenue Client Two", &day(-10)).await;
    let second_client_id = second_client["id"]
        .as_str()
        .expect("second client id")
        .to_string();
    patch_contract(
        &app,
        &owner,
        &contract_id,
        json!({ "client_id": second_client_id }),
    )
    .await;
    assert_eq!(
        versions(&state.pool, org_id, &contract_id).await,
        vec![
            (1, "new".into(), true, 100_000),
            (2, "expansion".into(), true, 120_000),
            (3, "contraction".into(), true, 90_000),
            (4, "other".into(), true, 90_000),
        ]
    );
    let attribution: Vec<(i32, String)> = sqlx::query!(
        r#"SELECT version_no, client_id::text AS "client_id!"
           FROM contract_revenue_versions
           WHERE org_id = $1 AND contract_id = $2
           ORDER BY version_no"#,
        org_id,
        Uuid::parse_str(&contract_id).unwrap()
    )
    .fetch_all(&state.pool)
    .await
    .expect("attribution")
    .into_iter()
    .map(|r| (r.version_no, r.client_id))
    .collect();
    assert_eq!(attribution[0].1, client_id);
    assert_eq!(attribution[3].1, second_client_id);

    // Status transitions: draft -> active = new; active -> draft = paused;
    // draft -> active after being live = resumed; cancelled = churned.
    let draft = create_contract(
        &app,
        &owner,
        json!({
            "client_id": client_id,
            "number": format!("D-{}", Uuid::now_v7().simple()),
            "name": "Draft recurring",
            "contract_type": "recurring",
            "status": "draft",
            "currency": "USD",
            "effective_from": today,
            "billing_frequency": "monthly",
            "billing_anchor": today,
            "amount_minor": 50000,
        }),
    )
    .await;
    let draft_id = draft["id"].as_str().expect("draft id").to_string();
    assert_eq!(
        versions(&state.pool, org_id, &draft_id).await,
        vec![(1, "other".into(), false, 50_000)],
        "a draft is a fact but not included in MRR"
    );
    patch_contract(&app, &owner, &draft_id, json!({ "status": "active" })).await;
    patch_contract(&app, &owner, &draft_id, json!({ "status": "draft" })).await;
    patch_contract(&app, &owner, &draft_id, json!({ "status": "active" })).await;
    patch_contract(&app, &owner, &draft_id, json!({ "status": "cancelled" })).await;
    assert_eq!(
        versions(&state.pool, org_id, &draft_id).await,
        vec![
            (1, "other".into(), false, 50_000),
            (2, "new".into(), true, 50_000),
            (3, "paused".into(), false, 50_000),
            (4, "resumed".into(), true, 50_000),
            (5, "churned".into(), false, 50_000),
        ]
    );

    // Quarterly retainer normalises to a monthly amount with half-even math.
    let retainer = create_contract(
        &app,
        &owner,
        json!({
            "client_id": client_id,
            "number": format!("Q-{}", Uuid::now_v7().simple()),
            "name": "Quarterly retainer",
            "contract_type": "retainer",
            "status": "active",
            "currency": "USD",
            "effective_from": today,
            "billing_frequency": "quarterly",
            "billing_anchor": today,
            "amount_minor": 30000,
            "included_minutes": 600,
            "overage_rate_minor": 15000,
        }),
    )
    .await;
    let retainer_id = retainer["id"].as_str().expect("retainer id");
    let row = sqlx::query!(
        "SELECT period_amount_minor, monthly_amount_minor \
         FROM contract_revenue_versions WHERE org_id = $1 AND contract_id = $2",
        org_id,
        Uuid::parse_str(retainer_id).unwrap()
    )
    .fetch_one(&state.pool)
    .await
    .expect("retainer version");
    assert_eq!(
        (row.period_amount_minor, row.monthly_amount_minor),
        (30_000, 10_000),
        "30,000 quarterly = 10,000 monthly"
    );

    // Per-unit recurring counts active devices and multiplies by unit price.
    for tag in ["U-1", "U-2"] {
        let asset = send(
            &app,
            Method::POST,
            &format!("/api/v1/clients/{client_id}/assets"),
            Some(&owner),
            Some(json!({ "tag": tag, "name": format!("Device {tag}") })),
        )
        .await;
        assert_eq!(asset.status(), 200, "create asset");
    }
    let per_unit = create_contract(
        &app,
        &owner,
        json!({
            "client_id": client_id,
            "number": format!("U-{}", Uuid::now_v7().simple()),
            "name": "Per-device",
            "contract_type": "per_unit",
            "status": "active",
            "currency": "USD",
            "effective_from": today,
            "billing_frequency": "monthly",
            "billing_anchor": today,
            "unit_price_minor": 5000,
            "unit_basis": "devices",
        }),
    )
    .await;
    let per_unit_id = per_unit["id"].as_str().expect("per-unit id");
    let per_unit_row = sqlx::query!(
        "SELECT period_amount_minor, monthly_amount_minor, unit_quantity \
         FROM contract_revenue_versions WHERE org_id = $1 AND contract_id = $2",
        org_id,
        Uuid::parse_str(per_unit_id).unwrap()
    )
    .fetch_one(&state.pool)
    .await
    .expect("per-unit version");
    assert_eq!(
        (
            per_unit_row.period_amount_minor,
            per_unit_row.monthly_amount_minor,
            per_unit_row.unit_quantity
        ),
        (10_000, 10_000, Some(2)),
        "2 active devices × 5,000"
    );

    // Non-MRR contracts produce no versions at all.
    let tm = create_contract(
        &app,
        &owner,
        json!({
            "client_id": client_id,
            "number": format!("T-{}", Uuid::now_v7().simple()),
            "name": "T and M",
            "contract_type": "time_and_materials",
            "status": "active",
            "currency": "USD",
            "effective_from": today,
            "hourly_rate_minor": 18000,
        }),
    )
    .await;
    let tm_id = tm["id"].as_str().expect("tm id");
    let tm_versions: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM contract_revenue_versions \
         WHERE org_id = $1 AND contract_id = $2",
        org_id,
        Uuid::parse_str(tm_id).expect("tm uuid")
    )
    .fetch_one(&state.pool)
    .await
    .expect("tm versions");
    assert_eq!(tm_versions, 0);

    // FX: foreign fact without a rate is unconverted; adding the rate later
    // does not re-convert the old fact; the next version locks the snapshot.
    let eur = create_contract(
        &app,
        &owner,
        json!({
            "client_id": client_id,
            "number": format!("E-{}", Uuid::now_v7().simple()),
            "name": "EUR recurring",
            "contract_type": "recurring",
            "status": "active",
            "currency": "EUR",
            "effective_from": today,
            "billing_frequency": "monthly",
            "billing_anchor": today,
            "amount_minor": 11000,
        }),
    )
    .await;
    let eur_id = eur["id"].as_str().expect("eur id").to_string();
    let first_fx = sqlx::query!(
        r#"SELECT base_monthly_amount_minor,
                  fx_status AS "fx_status!",
                  fx_rate_used::text AS "fx_rate_used"
           FROM ops.v1_contract_revenue_versions
           WHERE org_id = $1 AND contract_id = $2 AND version_no = 1"#,
        org_id,
        Uuid::parse_str(&eur_id).unwrap()
    )
    .fetch_one(&state.pool)
    .await
    .expect("unconverted fx row");
    assert_eq!(
        (
            first_fx.base_monthly_amount_minor,
            first_fx.fx_status,
            first_fx.fx_rate_used
        ),
        (None, "unconverted".into(), None)
    );

    let rate = send(
        &app,
        Method::POST,
        "/api/v1/fx/rates",
        Some(&owner),
        Some(json!({
            "base_currency": "USD",
            "quote_currency": "EUR",
            "as_of_date": today,
            "rate": "1.10",
            "idempotency_key": Uuid::now_v7().to_string(),
        })),
    )
    .await;
    assert_eq!(rate.status(), 200, "record EUR rate");

    patch_contract(&app, &owner, &eur_id, json!({ "notes": "no MRR change" })).await;
    assert_eq!(
        versions(&state.pool, org_id, &eur_id).await.len(),
        1,
        "notes edit did not re-convert or append"
    );
    patch_contract(&app, &owner, &eur_id, json!({ "amount_minor": 22000 })).await;
    let second_fx = sqlx::query!(
        r#"SELECT monthly_amount_minor AS "monthly_amount_minor!",
                  base_monthly_amount_minor,
                  fx_status AS "fx_status!",
                  fx_rate_used::text AS "fx_rate_used",
                  fx_source
           FROM ops.v1_contract_revenue_versions
           WHERE org_id = $1 AND contract_id = $2 AND version_no = 2"#,
        org_id,
        Uuid::parse_str(&eur_id).unwrap()
    )
    .fetch_one(&state.pool)
    .await
    .expect("converted fx row");
    assert_eq!(second_fx.monthly_amount_minor, 22_000);
    assert_eq!(
        second_fx.base_monthly_amount_minor,
        Some(20_000),
        "22,000 EUR at 1 USD = 1.10 EUR = 20,000 USD"
    );
    assert_eq!(second_fx.fx_status, "converted");
    assert_eq!(second_fx.fx_rate_used.as_deref(), Some("0.909090909091"));
    assert_eq!(second_fx.fx_source.as_deref(), Some("manual"));
    // The first fact stays unconverted: no re-conversion on read.
    let first_after = sqlx::query!(
        r#"SELECT base_monthly_amount_minor, fx_status AS "fx_status!"
           FROM ops.v1_contract_revenue_versions
           WHERE org_id = $1 AND contract_id = $2 AND version_no = 1"#,
        org_id,
        Uuid::parse_str(&eur_id).unwrap()
    )
    .fetch_one(&state.pool)
    .await
    .expect("old fx row");
    assert_eq!(
        (first_after.base_monthly_amount_minor, first_after.fx_status),
        (None, "unconverted".into())
    );

    // Coverage is recorded for the new org once it has revenue history.
    let coverage = sqlx::query!(
        r#"SELECT coverage_starts_on::text AS "coverage_starts_on!",
                  origin AS "origin!"
           FROM ops.v1_contract_revenue_coverage WHERE org_id = $1"#,
        org_id
    )
    .fetch_one(&state.pool)
    .await
    .expect("coverage row");
    assert_eq!(
        (coverage.coverage_starts_on, coverage.origin),
        (today.clone(), "live".into())
    );

    // Outbox carries one revenue_changed event per appended version.
    let version_count: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM contract_revenue_versions WHERE org_id = $1",
        org_id
    )
    .fetch_one(&state.pool)
    .await
    .expect("version count");
    let revenue_outbox: i64 = sqlx::query_scalar!(
        "SELECT count(*) AS \"n!\" FROM outbox_events \
         WHERE org_id = $1 AND event_type = 'contract.revenue_changed'",
        org_id
    )
    .fetch_one(&state.pool)
    .await
    .expect("revenue outbox");
    assert_eq!(
        revenue_outbox, version_count,
        "each version rides the outbox"
    );
}
