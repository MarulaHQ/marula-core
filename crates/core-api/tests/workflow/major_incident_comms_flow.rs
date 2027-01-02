//! HTTP, seam and DB flows for the built-in Major-incident comms template
//! (`major-incident-comms`): provenance metadata and paused seeding, manual
//! start dedupe, major-incident link audience derivation, explicit-audience
//! updates, replay-safe send logging, client-scope visibility, permissions
//! and task completion/waiver gating.
//!
//! Runtime SQL is used for the assertions below on purpose: this lane adds no
//! query to the shipped `.sqlx` cache, so the offline metadata stays untouched.

use crate::common::{body_json, register_org_token, send, state_with};
use axum::http::Method;
use axum::Router;
use chrono::{Duration, Utc};
use core_api::state::AppState;
use core_domain::workflow_tasks::HumanTaskSpec;
use serde_json::{json, Value};
use uuid::Uuid;

const INTERNAL_TOKEN: &str = "major-incident-comms-internal-token";
const PASSWORD: &str = "correct-horse-battery";

async fn boot() -> (AppState, Router) {
    let state = state_with(|config| {
        config.secret_key = core_api::config::SecretKey::new([62; 32]);
        config.internal_token = Some(INTERNAL_TOKEN.to_string());
        config.email_transport = core_mail::TransportKind::Postmark {
            server_token: "test-server-token".into(),
            base_url: "http://127.0.0.1:9".into(),
        };
    })
    .await;
    let app = core_api::routes::build_router(state.clone());
    (state, app)
}

async fn me(app: &Router, token: &str) -> (Uuid, Uuid) {
    let response = send(app, Method::GET, "/api/v1/me", Some(token), None).await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    (
        body["org_id"].as_str().unwrap().parse().unwrap(),
        body["user_id"].as_str().unwrap().parse().unwrap(),
    )
}

async fn fresh_org(app: &Router, prefix: &str) -> (String, Uuid, Uuid) {
    let slug = format!("{prefix}-{}", Uuid::now_v7().simple());
    let token = register_org_token(app, "Incident Comms Co", &slug).await;
    let (org_id, user_id) = me(app, &token).await;
    (token, org_id, user_id)
}

async fn default_board(app: &Router, token: &str) -> Uuid {
    let nav =
        body_json(send(app, Method::GET, "/api/v1/boards/nav", Some(token), None).await).await;
    nav[0]["id"].as_str().unwrap().parse().expect("board id")
}

async fn create_client(app: &Router, token: &str, name: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        "/api/v1/clients",
        Some(token),
        Some(json!({ "name": name, "idempotency_key": Uuid::now_v7().to_string() })),
    )
    .await;
    assert_eq!(response.status(), 200, "client create");
    body_json(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .expect("client id")
}

async fn create_contact(app: &Router, token: &str, client_id: Uuid, email: &str) -> Uuid {
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/clients/{client_id}/contacts"),
        Some(token),
        Some(json!({ "name": format!("Contact {email}"), "email": email })),
    )
    .await;
    assert_eq!(response.status(), 200, "contact create");
    body_json(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .expect("contact id")
}

async fn create_ticket(
    app: &Router,
    token: &str,
    board: Uuid,
    title: &str,
    client_id: Option<Uuid>,
    contact_id: Option<Uuid>,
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
            "client_id": client_id,
            "contact_id": contact_id,
        })),
    )
    .await;
    assert_eq!(response.status(), 200, "ticket create");
    body_json(response).await["id"]
        .as_str()
        .unwrap()
        .parse()
        .expect("ticket id")
}

async fn link_major_incident(app: &Router, token: &str, member: Uuid, incident: Uuid) {
    let response = send(
        app,
        Method::POST,
        &format!("/api/v1/tickets/{member}/links"),
        Some(token),
        Some(json!({ "to_ticket_id": incident, "link_type": "major_incident" })),
    )
    .await;
    assert_eq!(response.status(), 200, "major_incident link");
}

async fn configure_email_transport(state: &AppState, org_id: Uuid, user_id: Uuid) {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    core_db::settings::upsert_org_setting(
        &mut tx,
        org_id,
        "email.transport",
        &json!("postmark"),
        user_id,
    )
    .await
    .expect("email transport setting");
    core_db::byok::upsert_secret(
        &mut tx,
        Uuid::now_v7(),
        org_id,
        "mail.postmark",
        b"sealed-test-secret",
        Some(user_id),
    )
    .await
    .expect("sealed postmark secret");
    tx.commit().await.expect("commit");
}

fn template() -> core_domain::workflow_templates::WorkflowTemplate {
    core_domain::workflow_templates::get("major-incident-comms")
        .expect("major-incident-comms template ships")
}

async fn workflow_id_for(app: &Router, token: &str, key: &str) -> Uuid {
    let response = send(
        app,
        Method::GET,
        "/api/v1/workflows/documents",
        Some(token),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    let body = body_json(response).await;
    body["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|doc| doc["template_key"] == json!(key))
        .unwrap_or_else(|| panic!("{key} installs by default"))["id"]
        .as_str()
        .unwrap()
        .parse()
        .expect("workflow id")
}

#[allow(clippy::too_many_arguments)]
async fn seam_node(
    app: &Router,
    org_id: Uuid,
    actor: Uuid,
    node_id: &str,
    params: Value,
    ticket_id: Uuid,
    call_scope: &str,
    node_key: &str,
    inputs: Value,
) -> axum::response::Response {
    send(
        app,
        Method::POST,
        "/api/internal/workflow/node",
        Some(INTERNAL_TOKEN),
        Some(json!({
            "org_id": org_id,
            "actor_user_id": actor,
            "node_id": node_id,
            "params": params,
            "context": {
                "event": { "ticket_id": ticket_id },
                "event_type": "workflow.manual",
                "run_id": Uuid::now_v7(),
                "subject_kind": "ticket",
                "subject_id": ticket_id,
                "inputs": inputs,
                "call_scope": call_scope,
                "node_key": node_key,
            },
        })),
    )
    .await
}

async fn add_user_with_role(state: &AppState, org_id: Uuid, builtin: &str) -> (Uuid, String) {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE org_id = $1 AND builtin = $2")
        .bind(org_id)
        .bind(builtin)
        .fetch_one(&mut *tx)
        .await
        .expect("builtin role");
    let id = Uuid::now_v7();
    let email = format!("{builtin}-{id}@incident.test");
    core_db::users::create_user(
        &mut *tx,
        id,
        org_id,
        &email,
        builtin,
        &core_api::auth::password::hash(PASSWORD).expect("hash"),
        "UTC",
    )
    .await
    .expect("user");
    core_db::users::assign_role(&mut *tx, id, role)
        .await
        .expect("role assign");
    tx.commit().await.expect("commit");
    (id, email)
}

async fn login(app: &Router, email: &str) -> String {
    let response = send(
        app,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "email": email, "password": PASSWORD })),
    )
    .await;
    assert_eq!(response.status(), 200, "login");
    body_json(response).await["access_token"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn outbound_count(state: &AppState, org_id: Uuid, ticket_id: Uuid) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM email_messages WHERE org_id = $1 AND ticket_id = $2 AND direction = 'outbound'",
    )
    .bind(org_id)
    .bind(ticket_id)
    .fetch_one(&mut *tx)
    .await
    .expect("outbound count");
    tx.commit().await.expect("commit");
    count
}

async fn comment_count(state: &AppState, org_id: Uuid, ticket_id: Uuid) -> i64 {
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM ticket_comments WHERE org_id = $1 AND ticket_id = $2",
    )
    .bind(org_id)
    .bind(ticket_id)
    .fetch_one(&mut *tx)
    .await
    .expect("comment count");
    tx.commit().await.expect("commit");
    count
}

#[tokio::test]
async fn template_seeds_paused_and_manual_start_dedupes_with_trigger_payload() {
    let (state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "incident-seed").await;

    let catalogue = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/workflows/templates",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let listed = catalogue["templates"]
        .as_array()
        .expect("templates")
        .iter()
        .find(|t| t["key"] == json!("major-incident-comms"))
        .expect("major-incident-comms in catalogue");
    assert_eq!(listed["version"], json!(1));
    assert_eq!(listed["subject_kind"], json!("ticket"));
    assert_eq!(listed["trigger_kind"], json!("manual"));
    assert_eq!(listed["trigger_event"], json!("trigger.manual"));
    assert_eq!(listed["execution_mode"], json!("deterministic"));
    assert_eq!(listed["install_by_default"], json!(true));
    assert_eq!(listed["external_side_effects"], json!(true));
    assert_eq!(listed["steps"].as_array().map(Vec::len), Some(6));
    assert_eq!(
        listed["installed"].as_array().map(Vec::len),
        Some(1),
        "default install exists for the registering org"
    );

    let workflow_id = workflow_id_for(&app, &owner, "major-incident-comms").await;
    let docs = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/workflows/documents",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let installed = docs["documents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == json!(workflow_id.to_string()))
        .expect("installed workflow");
    assert_eq!(installed["enabled"], json!(false));
    assert_eq!(installed["lifecycle_state"], json!("paused"));
    assert_eq!(
        installed["definition"]["duplicate_policy"],
        json!("refuse_active")
    );
    assert_eq!(
        installed["definition"]["execution_mode"],
        json!("deterministic")
    );
    assert!(
        installed["definition"]["loop_max_depth"]
            .as_u64()
            .unwrap_or(0)
            >= 6
    );

    let board = default_board(&app, &owner).await;
    let incident = create_ticket(&app, &owner, board, "Major outage", None, None).await;
    let member = create_ticket(&app, &owner, board, "Member outage", None, None).await;
    link_major_incident(&app, &owner, member, incident).await;

    // The additive ticket.linked payload names the incident so an optional
    // ticket.linked trigger starts comms on the incident, not the member.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM outbox_events WHERE org_id = $1 AND event_type = 'ticket.linked' \
         ORDER BY occurred_at DESC LIMIT 1",
    )
    .bind(org_id)
    .fetch_one(&mut *tx)
    .await
    .expect("linked event payload");
    tx.commit().await.expect("commit");
    assert_eq!(payload["ticket_id"], json!(incident.to_string()));
    assert_eq!(payload["member_ticket_id"], json!(member.to_string()));
    assert_eq!(payload["link_type"], json!("major_incident"));

    let key = format!("incident-{}", Uuid::now_v7());
    let request = json!({
        "subject_kind": "ticket",
        "subject_id": incident,
        "inputs": {
            "incident_summary": "Core network outage",
            "impact_summary": "Two clients offline",
            "update_cadence": "Every 30 minutes",
            "next_update_at": "2027-01-02T16:00:00Z"
        },
        "idempotency_key": key,
    });
    let first = body_json(
        send(
            &app,
            Method::POST,
            &format!("/api/v1/workflows/documents/{workflow_id}/run"),
            Some(&owner),
            Some(request.clone()),
        )
        .await,
    )
    .await;
    assert_eq!(first["status"], json!("queued"));
    let job_id: Uuid = first["job_id"].as_str().unwrap().parse().unwrap();
    let replay = body_json(
        send(
            &app,
            Method::POST,
            &format!("/api/v1/workflows/documents/{workflow_id}/run"),
            Some(&owner),
            Some(request),
        )
        .await,
    )
    .await;
    assert_eq!(replay["job_id"], json!(job_id.to_string()));
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let job_count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM jobs WHERE org_id = $1 AND kind = $2 AND payload->>'subject_id' = $3",
    )
    .bind(org_id)
    .bind(core_domain::workflow_runs::WORKFLOW_RESUME_JOB)
    .bind(incident.to_string())
    .fetch_one(&mut *tx)
    .await
    .expect("job count");
    tx.commit().await.expect("commit");
    assert_eq!(job_count, 1, "replay adds no second start job");

    // One active run per incident: a second start is refused while it runs.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    core_db::workflow_runs::insert_run(
        &mut tx,
        org_id,
        &core_db::workflow_runs::NewRun {
            rule_id: Some(workflow_id),
            rule_name: "Major-incident comms".into(),
            rule_version: 1,
            rule_definition: template().document,
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: core_domain::workflow_runs::RunTrigger::Manual,
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(user_id),
            owner_user_id: Some(user_id),
            subject_kind: Some("ticket".into()),
            subject_id: Some(incident),
            inputs: json!({}),
            schedule_id: None,
            schedule_slot: None,
            resumed_from: None,
            resume_cursor: None,
        },
        core_domain::workflow_runs::RunStatus::Running,
    )
    .await
    .expect("insert active run");
    tx.commit().await.expect("commit");
    let response = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflows/documents/{workflow_id}/run"),
        Some(&owner),
        Some(json!({ "subject_kind": "ticket", "subject_id": incident })),
    )
    .await;
    assert_eq!(
        response.status(),
        409,
        "active comms run refuses another start"
    );
}

#[tokio::test]
async fn audience_derives_members_and_updates_are_audience_explicit_and_replay_safe() {
    let (state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "incident-flow").await;
    configure_email_transport(&state, org_id, user_id).await;
    let board = default_board(&app, &owner).await;

    let client_a = create_client(&app, &owner, "Northwind").await;
    let client_b = create_client(&app, &owner, "Contoso").await;
    let a1 = format!("a1-{}@northwind.test", Uuid::now_v7().simple());
    let a2 = format!("a2-{}@northwind.test", Uuid::now_v7().simple());
    let b1 = format!("b1-{}@contoso.test", Uuid::now_v7().simple());
    let contact_a1 = create_contact(&app, &owner, client_a, &a1).await;
    let _contact_a2 = create_contact(&app, &owner, client_a, &a2).await;
    let _contact_b1 = create_contact(&app, &owner, client_b, &b1).await;

    let incident = create_ticket(&app, &owner, board, "Major outage", None, None).await;
    let member_a = create_ticket(
        &app,
        &owner,
        board,
        "Northwind outage",
        Some(client_a),
        Some(contact_a1),
    )
    .await;
    let member_b = create_ticket(&app, &owner, board, "Contoso outage", Some(client_b), None).await;

    let audience = seam_node(
        &app,
        org_id,
        user_id,
        "incident.audience",
        json!({ "memberTicketIds": format!("{member_a}, {member_b}") }),
        incident,
        "run-incident-1",
        "audience:0:1",
        json!({
            "incident_summary": "Gateway down",
            "impact_summary": "Email and VPN offline",
            "update_cadence": "Every hour",
            "next_update_at": "2027-01-02T16:00:00Z",
            "affected_services": "Email, VPN",
            "internal_responders": "On-call"
        }),
    )
    .await;
    assert_eq!(audience.status(), 200, "audience derived");
    let out = body_json(audience).await["output"].clone();
    assert_eq!(out["memberCount"], json!(2));
    let emails: Vec<&str> = out["contactEmails"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        emails.contains(&a1.as_str()),
        "contact A1 derived: {emails:?}"
    );
    assert!(
        emails.contains(&a2.as_str()),
        "contact A2 derived: {emails:?}"
    );
    assert!(
        emails.contains(&b1.as_str()),
        "contact B1 derived: {emails:?}"
    );
    assert!(out["summary"]
        .as_str()
        .unwrap_or("")
        .contains("Member tickets (2)"));
    assert!(out["summary"].as_str().unwrap_or("").contains(&a1));

    // Repeating the audience step is idempotent for the links and derivation.
    let again = seam_node(
        &app,
        org_id,
        user_id,
        "incident.audience",
        json!({ "memberTicketIds": format!("{member_a}, {member_b}") }),
        incident,
        "run-incident-1",
        "audience:0:1",
        json!({}),
    )
    .await;
    assert_eq!(again.status(), 200);
    assert_eq!(body_json(again).await["output"]["memberCount"], json!(2));

    // Client-visible initial notice with email to the two selected contacts.
    let initial_params = json!({
        "audience": "client_visible",
        "phase": "initial",
        "body": "Initial notice: we are investigating the email and VPN outage.",
        "authorId": user_id.to_string(),
        "emailTo": format!("{a1}, {a2}"),
        "emailSubject": "[{{ticket.number}}] Major incident update: {{ticket.summary}}"
    });
    let first = seam_node(
        &app,
        org_id,
        user_id,
        "incident.recordUpdate",
        initial_params.clone(),
        incident,
        "run-incident-1",
        "initial_update:0:2",
        json!({}),
    )
    .await;
    assert_eq!(first.status(), 200, "initial notice recorded");
    let initial = body_json(first).await["output"].clone();
    assert_eq!(initial["audience"], json!("client_visible"));
    assert_eq!(initial["kind"], json!("client_visible"));
    assert_eq!(initial["deliveryState"], json!("queued"));
    assert_eq!(initial["recipients"].as_array().map(Vec::len), Some(2));
    assert_eq!(initial["messageIds"].as_array().map(Vec::len), Some(2));
    assert_eq!(initial["duplicate"], json!(false));
    let initial_comment_id = initial["commentId"].as_str().unwrap().to_string();
    assert_eq!(outbound_count(&state, org_id, incident).await, 2);

    // Replay of the same workflow step returns the same comment and sends nothing new.
    let replay = seam_node(
        &app,
        org_id,
        user_id,
        "incident.recordUpdate",
        initial_params,
        incident,
        "run-incident-1",
        "initial_update:0:2",
        json!({}),
    )
    .await;
    assert_eq!(replay.status(), 200);
    let replayed = body_json(replay).await["output"].clone();
    assert_eq!(replayed["duplicate"], json!(true));
    assert_eq!(replayed["commentId"], json!(initial_comment_id));
    assert_eq!(outbound_count(&state, org_id, incident).await, 2);

    // Internal and in-house updates can never notify contacts.
    let leaked = seam_node(
        &app,
        org_id,
        user_id,
        "incident.recordUpdate",
        json!({
            "audience": "internal",
            "phase": "status",
            "body": "Root cause investigation notes",
            "authorId": user_id.to_string(),
            "emailTo": a1
        }),
        incident,
        "run-incident-1",
        "status_internal:0:3",
        json!({}),
    )
    .await;
    assert_eq!(
        leaked.status(),
        422,
        "internal update refuses email recipients"
    );
    let in_house_leak = seam_node(
        &app,
        org_id,
        user_id,
        "incident.recordUpdate",
        json!({
            "audience": "in_house_update",
            "phase": "status",
            "body": "Technical interim note",
            "emailTo": b1
        }),
        incident,
        "run-incident-1",
        "status_in_house:0:4",
        json!({}),
    )
    .await;
    assert_eq!(
        in_house_leak.status(),
        422,
        "in-house update refuses email recipients"
    );

    // Staff-only internal note, in-house update and a ticket-only client update.
    for (audience, phase, body, key) in [
        (
            "internal",
            "status",
            "Staff-only handoff note",
            "status_internal:0:5",
        ),
        (
            "in_house_update",
            "status",
            "In-house technical update",
            "status_in_house:0:6",
        ),
        (
            "client_visible",
            "resolution",
            "The incident is resolved.",
            "resolution:0:7",
        ),
    ] {
        let response = seam_node(
            &app,
            org_id,
            user_id,
            "incident.recordUpdate",
            json!({
                "audience": audience,
                "phase": phase,
                "body": body,
                "authorId": user_id.to_string(),
                "emailTo": "none"
            }),
            incident,
            "run-incident-1",
            key,
            json!({}),
        )
        .await;
        assert_eq!(response.status(), 200, "{audience} update recorded");
        let output = body_json(response).await["output"].clone();
        assert_eq!(output["audience"], json!(audience));
        assert_eq!(output["kind"], json!(audience));
        assert_eq!(output["deliveryState"], json!("not_requested"));
    }
    assert_eq!(outbound_count(&state, org_id, incident).await, 2);
    assert_eq!(
        comment_count(&state, org_id, incident).await,
        4,
        "one initial, internal, in-house and resolution comment"
    );

    // The standard ticket read shows the full staff timeline; the portal
    // client-visible read returns only the client-visible notes.
    let timeline = body_json(
        send(
            &app,
            Method::GET,
            &format!("/api/v1/tickets/{incident}/comments"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let kinds: Vec<&str> = timeline
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"internal"));
    assert!(kinds.contains(&"in_house_update"));
    assert!(kinds.contains(&"client_visible"));
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let visible = core_db::tickets::list_client_visible_comments(&mut *tx, org_id, incident)
        .await
        .expect("visible comments");
    tx.commit().await.expect("commit");
    assert_eq!(visible.len(), 2, "initial + resolution are client-visible");
    assert!(visible
        .iter()
        .all(|c| c.kind == core_domain::status::NoteKind::ClientVisible));

    let emails = body_json(
        send(
            &app,
            Method::GET,
            &format!("/api/v1/tickets/{incident}/emails"),
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let messages = emails["messages"].as_array().expect("emails");
    assert_eq!(messages.len(), 2);
    assert!(messages.iter().all(|m| m["direction"] == json!("outbound")));
    assert!(messages
        .iter()
        .all(|m| m["delivery"]["status"] == json!("queued")));

    let audit_count: i64 = {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM audit_events WHERE org_id = $1 AND action = 'incident.comms_update_recorded'",
        )
        .bind(org_id)
        .fetch_one(&mut *tx)
        .await
        .expect("audit count");
        tx.commit().await.expect("commit");
        count
    };
    assert_eq!(audit_count, 4, "every recorded update is audited");
}

#[tokio::test]
async fn restricted_client_is_omitted_and_unconfigured_email_stays_honest() {
    let (state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "incident-scope").await;
    let board = default_board(&app, &owner).await;
    let visible_client = create_client(&app, &owner, "Visible Client").await;
    let restricted_client = create_client(&app, &owner, "Restricted Client").await;
    let visible_email = format!("visible-{}@client.test", Uuid::now_v7().simple());
    let restricted_email = format!("secret-{}@client.test", Uuid::now_v7().simple());
    create_contact(&app, &owner, visible_client, &visible_email).await;
    create_contact(&app, &owner, restricted_client, &restricted_email).await;

    let (tech_id, tech_email) = add_user_with_role(&state, org_id, "technician").await;
    let tech_token = login(&app, &tech_email).await;
    // Mark the second client restricted to someone else so the technician cannot see it.
    {
        let mut tx = state.pool.begin().await.expect("tx");
        core_db::set_org(&mut tx, org_id).await.expect("set_org");
        sqlx::query("UPDATE clients SET restricted_to = $1::jsonb WHERE org_id = $2 AND id = $3")
            .bind(json!([Uuid::now_v7()]))
            .bind(org_id)
            .bind(restricted_client)
            .execute(&mut *tx)
            .await
            .expect("restrict client");
        tx.commit().await.expect("commit");
    }

    let incident = create_ticket(&app, &owner, board, "Scoped incident", None, None).await;
    let member_visible = create_ticket(
        &app,
        &owner,
        board,
        "Visible member",
        Some(visible_client),
        None,
    )
    .await;
    let member_restricted = create_ticket(
        &app,
        &owner,
        board,
        "Restricted member",
        Some(restricted_client),
        None,
    )
    .await;
    link_major_incident(&app, &owner, member_visible, incident).await;
    link_major_incident(&app, &owner, member_restricted, incident).await;

    // The owner sees both members.
    let owner_view = seam_node(
        &app,
        org_id,
        user_id,
        "incident.audience",
        json!({}),
        incident,
        "run-scope",
        "audience:0:0",
        json!({}),
    )
    .await;
    assert_eq!(owner_view.status(), 200);
    assert_eq!(
        body_json(owner_view).await["output"]["memberCount"],
        json!(2)
    );

    // The technician derives only the visible member and contact.
    let tech_view = seam_node(
        &app,
        org_id,
        tech_id,
        "incident.audience",
        json!({}),
        incident,
        "run-scope",
        "audience:0:0",
        json!({}),
    )
    .await;
    assert_eq!(
        tech_view.status(),
        200,
        "technician derives visible audience"
    );
    let tech_out = body_json(tech_view).await["output"].clone();
    assert_eq!(tech_out["memberCount"], json!(1));
    let summary = tech_out["summary"].as_str().unwrap_or("");
    assert!(
        !summary.contains("Restricted Client"),
        "restricted client name omitted"
    );
    assert!(
        !summary.contains(&restricted_email),
        "restricted contact omitted"
    );
    assert!(summary.contains(&visible_email));

    // Explicitly naming a restricted member refuses rather than linking it.
    let explicit = seam_node(
        &app,
        org_id,
        tech_id,
        "incident.audience",
        json!({ "memberTicketIds": member_restricted.to_string() }),
        incident,
        "run-scope",
        "audience:0:0",
        json!({}),
    )
    .await;
    assert_eq!(explicit.status(), 422, "restricted member link refused");

    // Without email transport configuration the client update posts on the
    // ticket and records not_configured instead of claiming an email was sent.
    let response = seam_node(
        &app,
        org_id,
        user_id,
        "incident.recordUpdate",
        json!({
            "audience": "client_visible",
            "phase": "initial",
            "body": "Initial ticket-only notice",
            "emailTo": visible_email
        }),
        incident,
        "run-scope",
        "initial:0:1",
        json!({}),
    )
    .await;
    assert_eq!(response.status(), 200);
    let out = body_json(response).await["output"].clone();
    assert_eq!(out["deliveryState"], json!("not_configured"));
    assert_eq!(outbound_count(&state, org_id, incident).await, 0);

    // Permissions: a read-only member cannot run the audience action and the
    // refusal is audited.
    let (readonly_id, readonly_email) = add_user_with_role(&state, org_id, "read_only").await;
    let readonly_token = login(&app, &readonly_email).await;
    let denied = seam_node(
        &app,
        org_id,
        readonly_id,
        "incident.audience",
        json!({}),
        incident,
        "run-scope",
        "audience:0:0",
        json!({}),
    )
    .await;
    assert_eq!(denied.status(), 403, "read-only author refused");
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let denied_audit: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM audit_events WHERE org_id = $1 AND action = 'workflow.node_denied'",
    )
    .bind(org_id)
    .fetch_one(&mut *tx)
    .await
    .expect("denied audit");
    tx.commit().await.expect("commit");
    assert!(denied_audit >= 1);

    // Another organisation cannot read the ticket's comments or emails (RLS).
    let (other_owner, _, _) = fresh_org(&app, "incident-other").await;
    for path in [
        format!("/api/v1/tickets/{incident}/comments"),
        format!("/api/v1/tickets/{incident}/emails"),
    ] {
        let response = send(&app, Method::GET, &path, Some(&other_owner), None).await;
        assert!(
            response.status() == 404 || response.status() == 403,
            "{path} hidden across orgs"
        );
    }
    let _ = (readonly_token, tech_token);
}

#[tokio::test]
async fn shipped_tasks_require_evidence_and_record_waiver_reason_and_actor() {
    let (state, app) = boot().await;
    let (owner, org_id, user_id) = fresh_org(&app, "incident-tasks").await;
    let board = default_board(&app, &owner).await;
    let incident = create_ticket(&app, &owner, board, "Task incident", None, None).await;
    let workflow_id = workflow_id_for(&app, &owner, "major-incident-comms").await;
    let template = template();
    let doc = core_domain::workflow_document::WorkflowDocument::parse(&template.document)
        .expect("template document");
    let task_nodes: Vec<_> = doc
        .nodes
        .iter()
        .filter(|node| node.node_type == "human.task")
        .collect();
    assert_eq!(task_nodes.len(), 6);

    // Insert one active run and each shipped task with its declared spec.
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let run = core_db::workflow_runs::insert_run(
        &mut tx,
        org_id,
        &core_db::workflow_runs::NewRun {
            rule_id: Some(workflow_id),
            rule_name: "Major-incident comms".into(),
            rule_version: 1,
            rule_definition: template.document.clone(),
            catalogue_version: core_domain::node_registry::CATALOGUE_VERSION.to_string(),
            trigger: core_domain::workflow_runs::RunTrigger::Manual,
            trigger_event_id: None,
            trigger_job_id: None,
            trigger_user_id: Some(user_id),
            owner_user_id: Some(user_id),
            subject_kind: Some("ticket".into()),
            subject_id: Some(incident),
            inputs: json!({}),
            schedule_id: None,
            schedule_slot: None,
            resumed_from: None,
            resume_cursor: None,
        },
        core_domain::workflow_runs::RunStatus::Running,
    )
    .await
    .expect("insert run");
    let now = Utc::now();
    let mut task_ids = Vec::new();
    for node in &task_nodes {
        let mut params = node.params.clone();
        if params.get("instructions").is_some_and(Value::is_object) {
            if let Some(object) = params.as_object_mut() {
                object.remove("instructions");
            }
        }
        let spec = HumanTaskSpec::from_params(&params).expect("task spec");
        let task_id = Uuid::now_v7();
        core_db::workflow_tasks::insert_task(
            &mut tx,
            task_id,
            &core_db::workflow_tasks::NewTask {
                org_id,
                run_id: run.id,
                rule_id: Some(workflow_id),
                node_id: node.id.clone(),
                iteration: 0,
                title: spec.title.clone(),
                instructions: spec.instructions.clone(),
                assignee_kind: "starter".into(),
                assignee_user_id: Some(user_id),
                assignee_role: None,
                subject_kind: Some("ticket".into()),
                subject_id: Some(incident),
                client_id: None,
                due_at: Some(now + Duration::hours(2)),
                expires_at: now + Duration::hours(24),
                form: serde_json::to_value(&spec.fields).expect("form"),
                checklist: serde_json::to_value(&spec.checklist).expect("checklist"),
                evidence: serde_json::to_value(&spec.evidence).expect("evidence"),
            },
        )
        .await
        .expect("insert task");
        task_ids.push((node.id.clone(), task_id));
    }
    tx.commit().await.expect("commit");

    let inbox = body_json(
        send(
            &app,
            Method::GET,
            "/api/v1/workflow-tasks?history=true",
            Some(&owner),
            None,
        )
        .await,
    )
    .await;
    let tasks = inbox["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 6);
    for (_, task_id) in &task_ids {
        assert!(tasks.iter().any(|t| t["id"] == json!(task_id.to_string())));
    }

    let confirm = task_ids
        .iter()
        .find(|(node, _)| node == "confirm_impact")
        .unwrap()
        .1;
    let initial = task_ids
        .iter()
        .find(|(node, _)| node == "initial_notice")
        .unwrap()
        .1;

    // Evidence note and required fields gate completion.
    let missing = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{confirm}/complete"),
        Some(&owner),
        Some(json!({ "fields": {}, "files": [] })),
    )
    .await;
    assert_eq!(missing.status(), 422, "missing evidence note refuses");
    let completed = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{confirm}/complete"),
        Some(&owner),
        Some(json!({
            "note": "Confirmed with the incident lead",
            "fields": {
                "incident_lead": user_id.to_string(),
                "impact_confirmed": "Email and VPN are offline for two clients",
                "affected_clients": "Northwind, Contoso",
                "client_contacts": "a1@northwind.test"
            },
            "files": []
        })),
    )
    .await;
    assert_eq!(completed.status(), 200, "confirm task completed");
    let body = body_json(completed).await;
    assert_eq!(body["task"]["status"], json!("completed"));
    assert_eq!(body["task"]["completed_by"], json!(user_id.to_string()));

    // Waiver requires a reason and records the actor and reason.
    let blank = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{initial}/waive"),
        Some(&owner),
        Some(json!({ "reason": "  " })),
    )
    .await;
    assert_eq!(blank.status(), 422, "blank waiver reason refuses");
    let waived = send(
        &app,
        Method::POST,
        &format!("/api/v1/workflow-tasks/{initial}/waive"),
        Some(&owner),
        Some(json!({ "reason": "No external client contacts for this incident" })),
    )
    .await;
    assert_eq!(waived.status(), 200, "initial notice waived with reason");
    let waived_body = body_json(waived).await;
    assert_eq!(waived_body["task"]["status"], json!("waived"));
    assert_eq!(
        waived_body["task"]["waiver_reason"],
        json!("No external client contacts for this incident")
    );
    let mut tx = state.pool.begin().await.expect("tx");
    core_db::set_org(&mut tx, org_id).await.expect("set_org");
    let waiver_audit: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM audit_events WHERE org_id = $1 AND action = 'workflow.task_waived'",
    )
    .bind(org_id)
    .fetch_one(&mut *tx)
    .await
    .expect("waiver audit");
    tx.commit().await.expect("commit");
    assert!(waiver_audit >= 1, "waiver actor and reason are audited");

    // Cross-org task reads are invisible under RLS.
    let (other_owner, _, _) = fresh_org(&app, "incident-task-other").await;
    let response = send(
        &app,
        Method::GET,
        &format!("/api/v1/workflow-tasks/{confirm}"),
        Some(&other_owner),
        None,
    )
    .await;
    assert_eq!(response.status(), 404);
}
