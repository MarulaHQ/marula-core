//! Snapshot suite for the typed error envelope (docs/instant-first.md IF3).
//!
//! The registry test inside `src/error.rs` proves every variant carries a
//! distinct reason code. That is a vocabulary check, not a shape check: it
//! reads one key and ignores the rest of the body. These snapshots pin the
//! whole envelope for the variants whose payload a client actually branches
//! on — status, reason, message, and the extra fields a repair surface reads.
//!
//! Snapshots are reviewed like code. A changed envelope arrives as a diff,
//! never as a silent pass; `INSTA_UPDATE=always cargo test -p core-api --test
//! contracts error_envelope_snapshots` is how a deliberate change is accepted.
//! Snapshots live under `tests/contracts/snapshots/` because insta names them
//! from the target and module path.

use axum::body::to_bytes;
use axum::http::{header::RETRY_AFTER, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use core_api::error::ApiError;
use core_api::routes::taxonomy::TargetStatusOption;
use core_domain::status::TicketStatusCategory;
use serde_json::Value;
use uuid::Uuid;

fn uuid(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

async fn envelope(err: ApiError) -> (StatusCode, HeaderMap, Value) {
    let response = err.into_response();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("envelope body is readable");
    let body: Value = serde_json::from_slice(&bytes).expect("envelope body is JSON");
    // The envelope contract (docs/instant-first.md IF3): `code` is the
    // numeric HTTP status, always. A variant whose extra payload reuses that
    // key would overwrite it, and every snapshot in this file would bless it.
    assert_eq!(
        body["error"]["code"].as_u64(),
        Some(u64::from(status.as_u16())),
        "error.code must be the HTTP status, got {} for {status}",
        body["error"]["code"]
    );
    (status, headers, body)
}

#[tokio::test]
async fn not_found_and_rls_sparse_share_no_extra_detail() {
    let (status, _, body) = envelope(ApiError::NotFound).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    insta::assert_json_snapshot!("not_found", body);

    let (status, _, body) = envelope(ApiError::RlsSparse).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    insta::assert_json_snapshot!("rls_sparse", body);
}

#[tokio::test]
async fn validation_and_forbidden_are_flat_envelopes() {
    let (status, _, body) = envelope(ApiError::Validation("amount must be positive".into())).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    insta::assert_json_snapshot!("validation_failed", body);

    let (status, _, body) = envelope(ApiError::Forbidden("commercial module".into())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    insta::assert_json_snapshot!("forbidden", body);
}

#[tokio::test]
async fn version_conflict_names_both_versions() {
    let (status, _, body) = envelope(ApiError::VersionConflict {
        expected: 7,
        provided: 5,
    })
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    insta::assert_json_snapshot!("version_conflict", body);
}

#[tokio::test]
async fn checklist_blocked_carries_every_missing_item() {
    let (status, _, body) = envelope(ApiError::ChecklistBlocked {
        missing: vec!["deposit received".into(), "signed scope".into()],
    })
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    insta::assert_json_snapshot!("pre_close_checklist_blocked", body);
}

#[tokio::test]
async fn account_mapping_missing_names_the_classes() {
    let (status, _, body) = envelope(ApiError::AccountMappingMissing {
        classes: vec!["cogs".into(), "sales".into()],
    })
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    insta::assert_json_snapshot!("account_mapping_missing", body);
}

#[tokio::test]
async fn payment_declined_keeps_provider_prose_out_of_the_message() {
    let (status, _, body) = envelope(ApiError::PaymentDeclined {
        code: "card_declined".into(),
        provider_reason: "Your card was declined (insufficient_funds)".into(),
    })
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // `code` is the HTTP status in every envelope. The typed decline rides
    // `decline_code`, so a client that branches on the status is not fooled
    // by "card_declined".
    assert_eq!(body["error"]["code"], 409);
    assert_eq!(body["error"]["decline_code"], "card_declined");
    insta::assert_json_snapshot!("payment_declined", body);
}

#[tokio::test]
async fn mfa_step_up_names_the_endpoint_and_window() {
    let (status, _, body) = envelope(ApiError::MfaStepUpRequired {
        reason: "step_up_required",
        message: "confirm your factor before changing it".into(),
        endpoint: "/api/v1/me/mfa/step-up",
        ttl_secs: 300,
    })
    .await;
    assert_eq!(status, StatusCode::PRECONDITION_REQUIRED);
    insta::assert_json_snapshot!("mfa_step_up_required", body);
}

#[tokio::test]
async fn upload_refusals_say_whether_bytes_are_held() {
    let (status, _, body) = envelope(ApiError::UploadQuarantined {
        sha256: "a".repeat(64),
        filename: "invoice.pdf".into(),
        scanner: "clamd".into(),
        detail: Some("Eicar-Test-Signature".into()),
    })
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    insta::assert_json_snapshot!("upload_quarantined", body);

    let (status, _, body) = envelope(ApiError::UploadRefused {
        sha256: "b".repeat(64),
        filename: "vault-entry".into(),
        scanner: "clamd".into(),
        detail: None,
    })
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    insta::assert_json_snapshot!("upload_refused", body);
}

#[tokio::test]
async fn rate_limit_sets_retry_after_beside_the_body() {
    let (status, headers, body) = envelope(ApiError::RateLimited {
        retry_after_secs: 42,
    })
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        headers
            .get(RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .expect("Retry-After header"),
        "42"
    );
    insta::assert_json_snapshot!("rate_limited", body);
}

#[tokio::test]
async fn board_move_conflict_lists_the_target_statuses() {
    let (status, _, body) = envelope(ApiError::BoardMoveStatusConflict {
        target_board_id: uuid(1),
        from_status_id: uuid(2),
        from_category: "open".into(),
        target_statuses: vec![
            TargetStatusOption {
                id: uuid(3),
                name: "New".into(),
                category: TicketStatusCategory::Open,
            },
            TargetStatusOption {
                id: uuid(4),
                name: "Done".into(),
                category: TicketStatusCategory::Closed,
            },
        ],
    })
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    insta::assert_json_snapshot!("board_move_status_conflict", body);
}

#[tokio::test]
async fn unique_conflict_uses_the_typed_registry_message() {
    let (status, _, body) = envelope(ApiError::UniqueConflict {
        kind: "user_email_taken",
        message: "an account with this email already exists",
    })
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    insta::assert_json_snapshot!("user_email_taken", body);
}

#[tokio::test]
async fn internal_error_never_leaks_the_cause() {
    let (status, _, body) = envelope(ApiError::Internal(anyhow::anyhow!(
        "connection refused: postgres://secret"
    )))
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let rendered = body.to_string();
    assert!(
        !rendered.contains("postgres") && !rendered.contains("connection refused"),
        "internal detail crossed the wire: {rendered}"
    );
    insta::assert_json_snapshot!("internal_error", body);
}

#[tokio::test]
async fn auth_denied_uses_a_registry_reason() {
    let (status, _, body) = envelope(ApiError::AuthDenied {
        reason: "edge_assertion_invalid",
        message: "the identity assertion could not be verified",
    })
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    insta::assert_json_snapshot!("auth_denied", body);
}
