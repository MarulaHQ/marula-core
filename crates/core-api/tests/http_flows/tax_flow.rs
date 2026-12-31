//! Tax foundation HTTP flow (issue #426): profile, registration, starter copy,
//! publish/activate, deterministic calculation and offline ID validation.

use crate::common::{body_json, register_org, send, test_state};
use axum::http::Method;
use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test]
async fn tax_foundation_configures_publishes_and_calculates() {
    let (_state, app) = test_state().await;
    let org = register_org(&app, "Tax Co", &format!("tax-{}", Uuid::now_v7().simple())).await;
    let token = org["access_token"].as_str().expect("token").to_string();

    let profile_response = send(
        &app,
        Method::GET,
        "/api/v1/tax/org-profile",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(profile_response.status(), 200, "GET org tax profile");
    let profile = body_json(profile_response).await;
    assert_eq!(profile["legal_country"], Value::Null);

    let updated = send(
        &app,
        Method::PATCH,
        "/api/v1/tax/org-profile",
        Some(&token),
        Some(json!({
            "legal_name": "Tax Co Ltd",
            "legal_country": "ZA",
            "idempotency_key": "tax-org-profile-1",
        })),
    )
    .await;
    assert_eq!(updated.status(), 200);
    let updated = body_json(updated).await;
    assert_eq!(updated["profile"]["legal_country"], json!("ZA"));
    assert_eq!(updated["profile"]["legal_name"], json!("Tax Co Ltd"));

    // An omitted field keeps its stored value; an explicit null clears it.
    let partial = send(
        &app,
        Method::PATCH,
        "/api/v1/tax/org-profile",
        Some(&token),
        Some(json!({
            "legal_country": "ZA",
            "idempotency_key": "tax-org-profile-partial",
        })),
    )
    .await;
    assert_eq!(partial.status(), 200);
    let partial = body_json(partial).await;
    assert_eq!(partial["profile"]["legal_name"], json!("Tax Co Ltd"));
    let cleared = send(
        &app,
        Method::PATCH,
        "/api/v1/tax/org-profile",
        Some(&token),
        Some(json!({
            "legal_name": null,
            "idempotency_key": "tax-org-profile-clear",
        })),
    )
    .await;
    assert_eq!(cleared.status(), 200);
    let cleared = body_json(cleared).await;
    assert_eq!(cleared["profile"]["legal_name"], Value::Null);
    assert_eq!(cleared["profile"]["legal_country"], json!("ZA"));

    let reg = send(
        &app,
        Method::POST,
        "/api/v1/tax/registrations",
        Some(&token),
        Some(json!({
            "kind": "vat",
            "country": "ZA",
            "registration_number": "4123456789",
            "idempotency_key": "tax-reg-1",
        })),
    )
    .await;
    assert_eq!(reg.status(), 200);
    let reg = body_json(reg).await;
    assert_eq!(reg["profile"]["country"], json!("ZA"));
    assert_eq!(reg["profile"]["status"], json!("active"));

    let codes: Value =
        body_json(send(&app, Method::GET, "/api/v1/tax/codes", Some(&token), None).await).await;
    let standard_id = codes["items"]
        .as_array()
        .expect("codes array")
        .iter()
        .find(|c| c["code"] == json!("standard"))
        .and_then(|c| c["id"].as_str())
        .expect("standard code")
        .to_string();

    // Draft copy of the starter release, then publish and activate it.
    let copied = send(
        &app,
        Method::POST,
        "/api/v1/tax/releases/from-starter",
        Some(&token),
        Some(json!({ "starter_key": "starter-2026-01", "label": "Tax starter copy", "idempotency_key": "tax-copy-1" })),
    )
    .await;
    assert_eq!(copied.status(), 200);
    let copied = body_json(copied).await;
    let release_id = copied["release"]["id"]
        .as_str()
        .expect("release id")
        .to_string();
    assert_eq!(copied["release"]["status"], json!("draft"));

    let published = send(
        &app,
        Method::POST,
        &format!("/api/v1/tax/releases/{release_id}/publish"),
        Some(&token),
        Some(json!({ "idempotency_key": "tax-pub-1" })),
    )
    .await;
    assert_eq!(published.status(), 200, "publish draft release");
    let published = body_json(published).await;
    assert_eq!(published["release"]["status"], json!("published"));
    assert!(published["release"]["content_hash"].as_str().is_some());

    let activated = send(
        &app,
        Method::POST,
        &format!("/api/v1/tax/releases/{release_id}/activate"),
        Some(&token),
        Some(json!({ "idempotency_key": "tax-act-1" })),
    )
    .await;
    assert_eq!(activated.status(), 200);

    // A second copy of the same starter release in the same org must succeed:
    // release rows own fresh rule ids rather than reusing starter ids.
    let second_copy = send(
        &app,
        Method::POST,
        "/api/v1/tax/releases/from-starter",
        Some(&token),
        Some(json!({ "starter_key": "starter-2026-01", "label": "Tax starter copy 2", "idempotency_key": "tax-copy-2" })),
    )
    .await;
    assert_eq!(second_copy.status(), 200, "second starter copy");

    // Offline ID validation fact, valid and invalid.
    let valid_id = body_json(
        send(
            &app,
            Method::POST,
            "/api/v1/tax/validate-tax-id",
            Some(&token),
            Some(json!({ "country": "AU", "tax_id_type": "au_abn", "value": "51 824 753 556" })),
        )
        .await,
    )
    .await;
    assert_eq!(valid_id["valid"], json!(true));
    let invalid_id = body_json(
        send(
            &app,
            Method::POST,
            "/api/v1/tax/validate-tax-id",
            Some(&token),
            Some(json!({ "country": "AU", "tax_id_type": "au_abn", "value": "12345" })),
        )
        .await,
    )
    .await;
    assert_eq!(invalid_id["valid"], json!(false));

    // ZA standard 15% on 100.00 ZAR.
    let calculated = send(
        &app,
        Method::POST,
        "/api/v1/tax/calculate",
        Some(&token),
        Some(json!({
            "currency": "ZAR",
            "tax_point": "2026-12-31",
            "ship_to": { "country": "ZA" },
            "lines": [{
                "id": "l1",
                "description": "Managed service",
                "quantity_milli": 1000,
                "unit_amount_minor": 10000,
                "tax_code_id": standard_id,
                "discount_minor": 0,
            }],
            "rounding_policy": "per_line",
        })),
    )
    .await;
    assert_eq!(calculated.status(), 200, "calculate");
    let assessment = body_json(calculated).await;
    assert_eq!(assessment["status"], json!("final"));
    assert_eq!(assessment["subtotal_net"]["minor"], json!(10000));
    assert_eq!(assessment["tax_total"]["minor"], json!(1500));
    assert_eq!(assessment["gross_total"]["minor"], json!(11500));
    assert_eq!(assessment["provider"], json!("table"));
}
