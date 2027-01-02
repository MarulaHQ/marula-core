//! Internal send-pipeline endpoints for the worker (machine-to-machine).
//!
//! Purpose: claim due outbound sends and accept per-message results, and
//! run the missing-time gap audit for (org, user, day) triples the worker
//! scheduler deems due — the core-api-callback pattern that keeps core-api
//! the ONLY database writer (§4.1) while the worker performs transport
//! calls and clock scheduling. Authenticated by a shared internal token
//! header. An unset or blank token closes the endpoint (`404`), and a profile
//! that serves the seam refuses boot without one (`Config::validate_machine_seam`).
//! Deliberately NOT in OpenAPI/SDK.
//!
//! Non-purpose: no rendering, no retry math (core-mail), no direct worker
//! DB access, no nudge scheduling (the worker decides what is due; the
//! audit ledger here makes repeats inert).

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use core_domain::events::types;
use core_domain::settings as registry;
use core_mail::internal::{
    ClaimRequest, ClaimResponse, CsatEmailRequest, DigestEmailRequest, EnqueueEmailResponse,
    NotificationEmailRequest, ResultsRequest,
};
use core_mail::outbound::backoff_delay;
use plugin_host::exec as plugin_exec;
use plugin_host::surface::SurfaceKind;
use serde_json::{json, Value};
use std::collections::HashMap;

pub const INTERNAL_TOKEN_HEADER: &str = "X-Internal-Token";

/// Constant-time shared-token gate. Unset or blank token closes both endpoints.
fn ensure_internal_token(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    ensure_internal_token_matches(state.config.email_internal_token.as_deref(), headers)
}

/// The gate itself, split from `AppState` so a unit test can exercise it
/// without a pool.
///
/// NEITHER side may be empty. A missing `X-Internal-Token` header reads as
/// `""`, so an empty expectation used to match it: `EMAIL_INTERNAL_TOKEN=`
/// in a deployment file authorized every anonymous caller. A blank
/// expectation is treated as absent (the seam closes with `404`, exactly as
/// when the variable is unset), and a blank presentation is `401`. "Blank"
/// means whitespace-only too, the same rule the boot check applies.
fn ensure_internal_token_matches(expected: Option<&str>, headers: &HeaderMap) -> ApiResult<()> {
    let Some(expected) = expected.filter(|token| !token.trim().is_empty()) else {
        return Err(ApiError::NotFound);
    };
    let presented = headers
        .get(INTERNAL_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if presented.is_empty() {
        return Err(ApiError::Unauthorized("missing internal token".into()));
    }
    if subtle_ct_eq(expected.as_bytes(), presented.as_bytes()) {
        Ok(())
    } else {
        Err(ApiError::Unauthorized("invalid internal token".into()))
    }
}

/// Length-checked constant-time byte equality (subtle without the crate).
fn subtle_ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// POST /api/internal/email/outbound/claim — atomically hands out due
/// messages (queued past backoff, or abandoned leases). Runs as table
/// owner because one batch spans orgs.
pub async fn claim_outbound(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ClaimRequest>,
) -> ApiResult<Response> {
    ensure_internal_token(&state, &headers)?;
    let limit = req.limit.clamp(1, 100);
    let lease_secs = req.lease_secs.clamp(30, 3_600) as f64;

    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    let rows =
        core_db::emails::claim_due_outbound_for_app(&mut tx, limit, lease_secs as i64).await?;
    // Enrich each claimed row with the Reply-To resolved from the org/board
    // identity. A resolution failure rolls the claim back (the lease was
    // never committed) — a claim is never lost to a lookup error.
    let mut messages = Vec::with_capacity(rows.len());
    for r in rows {
        let reply_to =
            core_db::emails::resolved_reply_to(&mut tx, r.org_id, &r.from_address).await?;
        messages.push(core_mail::internal::ClaimedOutbound {
            id: r.id,
            org_id: r.org_id,
            rfc_message_id: r.rfc_message_id,
            from_address: r.from_address,
            from_name: r.from_name,
            reply_to,
            to_addresses: r.to_addresses,
            subject: r.subject,
            body_text: r.body_text,
            // The 0181 HTML part rides the claim bridge the same way the
            // worker's row mapping already reads it.
            body_html: r.body_html,
            in_reply_to: r.in_reply_to,
            references: r.references,
            attempts: r.attempts,
        });
    }
    tx.commit().await.map_err(ApiError::from)?;

    Ok(Json(ClaimResponse { messages }).into_response())
}

/// POST /api/internal/email/outbound/results — applies worker reports.
/// Guards on `sending` state make stale/duplicate reports inert.
pub async fn report_results(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ResultsRequest>,
) -> ApiResult<Response> {
    ensure_internal_token(&state, &headers)?;
    let mut applied = 0_usize;
    for result in &req.results {
        let outcome = core_db::emails::SendOutcome {
            id: result.id,
            ok: result.ok,
            provider_message_id: result.provider_message_id.clone(),
            error: result.error.clone(),
            retry_delay_secs: backoff_delay(i64::from(result.attempts))
                .num_seconds()
                .max(1),
            // The worker's transport classified this attempt; the ledger
            // dead-letters a permanent refusal now instead of spending the rest
            // of the attempt budget on the same answer. An older worker omits
            // the field and reads as "not permanent" — the previous behaviour.
            permanent: result.permanent,
        };
        // Each report in its own short transaction: one poisoned row must
        // not roll back the whole batch.
        let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
        if core_db::emails::apply_send_outcome_for_app(&mut tx, &outcome).await? {
            applied += 1;
        }
        tx.commit().await.map_err(ApiError::from)?;
    }
    Ok((StatusCode::OK, Json(json!({ "applied": applied }))).into_response())
}

// --- Wave 34 lane 8: notification + digest email enqueue --------------------

/// POST /api/internal/email/notification — the worker decided the email leg
/// of one notification delivers (per-channel prefs + quiet hours already
/// applied). core-api renders the branded message and enqueues it on the
/// outbound ledger; the normal send loop carries it.
pub async fn notification_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<NotificationEmailRequest>,
) -> ApiResult<Response> {
    ensure_internal_token(&state, &headers)?;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, req.org_id, req.user_id)
        .await
        .map_err(ApiError::from)?;
    let recipient = match core_db::users::get_user(&mut *tx, req.org_id, req.user_id).await {
        Ok(user) if user.is_active => user,
        Ok(_) => {
            tx.rollback().await.ok();
            return Ok(Json(EnqueueEmailResponse::skipped("skipped_no_recipient")).into_response());
        }
        Err(core_db::DbError::NotFound) => {
            tx.rollback().await.ok();
            return Ok(Json(EnqueueEmailResponse::skipped("skipped_no_recipient")).into_response());
        }
        Err(e) => return Err(e.into()),
    };
    let brand = crate::email::resolve_brand(&mut tx, req.org_id).await?;
    // A notification is the PRODUCT writing to one of its own staff, so
    // the signer is the system: no personal rung applies, and the envelope
    // resolves to the org's own greeting and signature. The recipient's
    // first name is the fallback salutation when the org has not set one.
    let envelope = crate::email::resolve_envelope(
        &mut tx,
        req.org_id,
        req.ticket_id,
        None,
        &crate::email::EnvelopeOverrides::default(),
    )
    .await?;
    let greeting = envelope
        .greeting
        .clone()
        .unwrap_or_else(|| greeting_for(&recipient.display_name));
    let rendered = core_mail::brand::render_notification(
        &core_mail::brand::Brand {
            brand_name: &brand.brand_name,
            logo_url: brand.logo_url.as_deref(),
            greeting: Some(greeting.as_str()),
            signoff: envelope.signature.as_deref(),
        },
        &req.title,
        req.body.as_deref(),
    );
    let message_id = crate::email::enqueue_rendered_outbound(
        &mut tx,
        &state.mail,
        req.org_id,
        &recipient.email,
        &rendered.subject,
        &rendered.text_body,
        req.ticket_id,
        crate::email::RenderedSources::of(&envelope),
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(EnqueueEmailResponse {
        outcome: "queued".into(),
        message_id: Some(message_id),
    })
    .into_response())
}

/// POST /api/internal/email/digest — the worker determined the recipient's
/// local digest hour arrived. core-api enforces the org policy and the
/// once-per-local-day marker under a per-recipient advisory lock, renders
/// the digest, and enqueues it. Repeats for the same day are inert.
pub async fn digest_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DigestEmailRequest>,
) -> ApiResult<Response> {
    ensure_internal_token(&state, &headers)?;
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org_and_user(&mut tx, req.org_id, req.user_id)
        .await
        .map_err(ApiError::from)?;
    core_db::settings::lock_digest_slot(&mut tx, req.org_id, req.user_id).await?;

    let policy =
        core_db::settings::get_org_value(&mut *tx, req.org_id, registry::EMAIL_DIGEST_POLICY)
            .await?;
    if policy.as_ref().and_then(Value::as_str) == Some("disabled") {
        tx.rollback().await.ok();
        return Ok(Json(EnqueueEmailResponse::skipped("skipped_disabled")).into_response());
    }
    let marker = core_db::settings::get_user_value(
        &mut *tx,
        req.org_id,
        req.user_id,
        registry::EMAIL_DIGEST_LAST_SENT,
    )
    .await?;
    if marker.as_ref().and_then(Value::as_str) == Some(req.day.as_str()) {
        tx.rollback().await.ok();
        return Ok(Json(EnqueueEmailResponse::skipped("skipped_already_sent")).into_response());
    }
    if req.items.is_empty() {
        tx.rollback().await.ok();
        return Ok(Json(EnqueueEmailResponse::skipped("skipped_empty")).into_response());
    }
    let recipient = match core_db::users::get_user(&mut *tx, req.org_id, req.user_id).await {
        Ok(user) if user.is_active => user,
        Ok(_) => {
            tx.rollback().await.ok();
            return Ok(Json(EnqueueEmailResponse::skipped("skipped_no_recipient")).into_response());
        }
        Err(core_db::DbError::NotFound) => {
            tx.rollback().await.ok();
            return Ok(Json(EnqueueEmailResponse::skipped("skipped_no_recipient")).into_response());
        }
        Err(e) => return Err(e.into()),
    };
    let brand = crate::email::resolve_brand(&mut tx, req.org_id).await?;
    // Same shape as the notification fan-out: the product writes this, so
    // the org's own greeting and signature resolve, and the recipient's
    // first name is the salutation fallback.
    let envelope = crate::email::resolve_envelope(
        &mut tx,
        req.org_id,
        None,
        None,
        &crate::email::EnvelopeOverrides::default(),
    )
    .await?;
    let greeting = envelope
        .greeting
        .clone()
        .unwrap_or_else(|| greeting_for(&recipient.display_name));
    let items: Vec<core_mail::brand::DigestItem> = req
        .items
        .iter()
        .map(|item| core_mail::brand::DigestItem {
            title: item.title.clone(),
            detail: item.detail.clone(),
        })
        .collect();
    let rendered = core_mail::brand::render_digest(
        &core_mail::brand::Brand {
            brand_name: &brand.brand_name,
            logo_url: brand.logo_url.as_deref(),
            greeting: Some(greeting.as_str()),
            signoff: envelope.signature.as_deref(),
        },
        &req.day,
        &items,
    );
    let message_id = crate::email::enqueue_rendered_outbound(
        &mut tx,
        &state.mail,
        req.org_id,
        &recipient.email,
        &rendered.subject,
        &rendered.text_body,
        None,
        crate::email::RenderedSources::of(&envelope),
    )
    .await?;
    core_db::settings::upsert_user_setting(
        &mut tx,
        req.org_id,
        req.user_id,
        registry::EMAIL_DIGEST_LAST_SENT,
        &json!(req.day),
    )
    .await?;
    tx.commit().await.map_err(ApiError::from)?;
    Ok(Json(EnqueueEmailResponse {
        outcome: "queued".into(),
        message_id: Some(message_id),
    })
    .into_response())
}

/// First word of the display name, or a neutral `Hi,`.
fn greeting_for(display_name: &str) -> String {
    match display_name.split_whitespace().next() {
        Some(first) if !first.is_empty() => format!("Hi {first},"),
        _ => "Hi,".to_string(),
    }
}

// --- Wave 34 lane 2: CSAT survey mail enqueue -------------------------------

/// POST /api/internal/email/csat — the worker ran the survey policy for a
/// resolved ticket (send-on-resolve, per-client interval, quiet hours).
/// core-api renders the branded tokenized survey mail, flips the survey row
/// to `sent` IN THE SAME TRANSACTION as the ledger insert, and emits
/// `csat.survey_sent` — retries stay inert because `mark_sent` only wins
/// once, and row state and ledger state never diverge.
pub async fn csat_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CsatEmailRequest>,
) -> ApiResult<Response> {
    ensure_internal_token(&state, &headers)?;
    let mail = state.mail.clone();
    let link_base = state.config.web_base_url.trim_end_matches('/').to_string();
    let response = org_tx::with_org_tx(&state, req.org_id, req.org_id, |mut ctx| async move {
        // Only the FIRST delivery attempt transitions the row; a redelivered
        // request answers `already_sent` without touching the ledger.
        let won = core_db::csat::mark_sent(
            &mut *ctx.tx,
            req.org_id,
            req.survey_id,
            chrono::Utc::now(),
        )
        .await?;
        if won.is_none() {
            return Ok((
                ctx,
                Json(EnqueueEmailResponse::skipped("skipped_already_sent")),
            ));
        }
        let brand = crate::email::resolve_brand(&mut ctx.tx, req.org_id).await?;
        // The survey is the PRODUCT writing to a client about a resolved
        // ticket, so the signer is the system: the personal rungs are
        // skipped and the board's signature (then the org's) applies. The
        // salutation stays the fixed neutral "Hi," — the survey link is
        // single-use and the respondent is not named on the envelope — so
        // the ledger records it as the product's own line rather than
        // claiming a rung supplied it.
        let envelope = crate::email::resolve_envelope(
            &mut ctx.tx,
            req.org_id,
            Some(req.ticket_id),
            None,
            &crate::email::EnvelopeOverrides::default(),
        )
        .await?;
        let link = format!("{link_base}/portal/csat?token={}", req.token);
        let rendered = core_mail::brand::render_notification(
            &core_mail::brand::Brand {
                brand_name: &brand.brand_name,
                logo_url: brand.logo_url.as_deref(),
                greeting: Some("Hi,"),
                signoff: envelope.signature.as_deref(),
            },
            "How did we do?",
            Some(&format!(
                "Your request has been resolved. Rate your experience here: {link}\n\nThe link works once and stays valid for the period stated in the survey."
            )),
        );
        let message_id = crate::email::enqueue_rendered_outbound(
            &mut ctx.tx,
            &mail,
            req.org_id,
            &req.contact_email,
            &rendered.subject,
            &rendered.text_body,
            Some(req.ticket_id),
            crate::email::RenderedSources {
                greeting: Some(
                    core_domain::email_signature::SignatureSource::Product
                        .as_str()
                        .to_string(),
                ),
                signature: Some(envelope.signature_source.as_str().to_string()),
            },
        )
        .await?;
        let client_id = core_db::csat::get(&mut *ctx.tx, req.org_id, req.survey_id)
            .await?
            .and_then(|s| s.client_id);
        ctx.emit(
            types::CSAT_SURVEY_SENT,
            "csat_survey",
            Some(req.survey_id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::CsatSurveyQueued {
                ticket_id: req.ticket_id,
                client_id,
                status: "sent".to_string(),
                skip_reason: None,
                occurred_at: chrono::Utc::now(),
            })
            .unwrap_or_default(),
        )
        .await?;
        Ok((
            ctx,
            Json(EnqueueEmailResponse {
                outcome: "queued".into(),
                message_id: Some(message_id),
            }),
        ))
    })
    .await?;
    Ok(response.into_response())
}

// --- missing-time gap audit run (the private build tracker 2.10) -----------------------------

/// POST /api/internal/time/gap-audit/run — computes and persists the
/// activity-vs-entries comparison for each item and nudges gap days once
/// (ledger claim + notification row + `notification.created` event, all in
/// the item's transaction). Idempotent under worker retries by design.
pub async fn run_gap_audit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<core_domain::time_audit::GapAuditRunRequest>,
) -> ApiResult<Response> {
    ensure_internal_token(&state, &headers)?;
    let mut results = Vec::with_capacity(req.items.len().min(500));
    for item in req.items.iter().take(500) {
        results.push(run_one_gap_audit(&state, *item).await);
    }
    Ok(Json(
        serde_json::to_value(core_domain::time_audit::GapAuditRunResponse { results })
            .unwrap_or_default(),
    )
    .into_response())
}

async fn run_one_gap_audit(
    state: &AppState,
    item: core_domain::time_audit::GapAuditRunItem,
) -> core_domain::time_audit::GapAuditRunResult {
    let mut result = core_domain::time_audit::GapAuditRunResult {
        org_id: item.org_id,
        user_id: item.user_id,
        day: item.day,
        activity: false,
        logged_minutes: 0,
        expected_minutes: 0,
        has_gap: false,
        nudged: false,
        error: None,
    };
    let outcome =
        crate::org_tx::with_org_tx(state, item.org_id, item.user_id, |mut ctx| async move {
            let settings =
                core_db::time_audit::org_time_settings(&mut *ctx.tx, item.org_id).await?;
            let user = core_db::users::get_user(&mut *ctx.tx, item.org_id, item.user_id).await?;
            let tz: chrono_tz::Tz = user.timezone.parse().map_err(|_| {
                ApiError::Validation(format!("unknown timezone: {}", user.timezone))
            })?;
            let (start, end) = core_domain::time_audit::local_day_window(item.day, tz);
            let activity = core_db::time_audit::day_activity(
                &mut *ctx.tx,
                item.org_id,
                item.user_id,
                start,
                end,
            )
            .await?;
            let logged = core_db::timers::minutes_logged_on(
                &mut *ctx.tx,
                item.user_id,
                item.org_id,
                start,
                end,
            )
            .await?;
            let expected = i64::from(settings.time_gap_min_minutes);
            let gap = core_domain::time_audit::evaluate_day(item.day, activity, logged, expected);

            let audit = core_db::time_audit::upsert_gap_audit(
                &mut *ctx.tx,
                &core_db::time_audit::GapAuditFacts {
                    org_id: item.org_id,
                    user_id: item.user_id,
                    day: item.day,
                    activity: gap.activity,
                    logged_minutes: i32::try_from(gap.logged_minutes).unwrap_or(i32::MAX),
                    expected_minutes: i32::try_from(gap.expected_minutes).unwrap_or(i32::MAX),
                    has_gap: gap.has_gap(),
                },
            )
            .await?;

            let mut nudged = false;
            if audit.has_gap
                && audit.nudge_sent_at.is_none()
                && core_db::time_audit::claim_nudge(&mut *ctx.tx, audit.id).await?
            {
                let title = format!("Missing time on {}", item.day);
                let body = format!(
                    "{}m logged of {}m expected — log your time to close the gap",
                    gap.logged_minutes, gap.expected_minutes
                );
                let notification = core_db::notifications::insert(
                    &mut *ctx.tx,
                    uuid::Uuid::now_v7(),
                    item.org_id,
                    item.user_id,
                    "missing_time",
                    None,
                    &title,
                    Some(&body),
                )
                .await?;
                ctx.emit(
                    types::NOTIFICATION_CREATED,
                    "notification",
                    Some(notification.id.to_string().as_str()),
                    &serde_json::to_value(core_domain::events::NotificationCreated {
                        user_id: item.user_id,
                        kind: notification.kind.as_str().to_string(),
                        ticket_id: None,
                        title: notification.title.clone(),
                    })
                    .unwrap_or_default(),
                )
                .await?;
                nudged = true;
            }
            Ok((
                ctx,
                (
                    gap.activity,
                    i32::try_from(gap.logged_minutes).unwrap_or(i32::MAX),
                    i32::try_from(gap.expected_minutes).unwrap_or(i32::MAX),
                    gap.has_gap(),
                    nudged,
                ),
            ))
        })
        .await;
    match outcome {
        Ok((activity, logged, expected, has_gap, nudged)) => {
            result.activity = activity;
            result.logged_minutes = logged;
            result.expected_minutes = expected;
            result.has_gap = has_gap;
            result.nudged = nudged;
        }
        Err(err) => result.error = Some(err.to_string()),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers_with(token: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(token) = token {
            headers.insert(INTERNAL_TOKEN_HEADER, HeaderValue::from_str(token).unwrap());
        }
        headers
    }

    /// `EMAIL_INTERNAL_TOKEN=` is absent, not a token. Before this guard the
    /// blank expectation matched the blank a missing header reads as, so the
    /// seam authorized an anonymous caller.
    #[test]
    fn a_blank_configured_token_closes_the_seam() {
        let err = ensure_internal_token_matches(Some(""), &headers_with(None))
            .expect_err("a blank token must not match a missing header");
        assert!(matches!(err, ApiError::NotFound), "got: {err:?}");
        assert!(
            ensure_internal_token_matches(Some("   "), &headers_with(Some("   "))).is_err(),
            "whitespace-only counts as blank, the rule the boot check applies"
        );
    }

    #[test]
    fn an_unset_token_closes_the_seam() {
        let err = ensure_internal_token_matches(None, &headers_with(Some("anything")))
            .expect_err("unset disables the seam");
        assert!(matches!(err, ApiError::NotFound), "got: {err:?}");
    }

    #[test]
    fn a_blank_presented_token_is_refused() {
        let err = ensure_internal_token_matches(Some("shared"), &headers_with(None))
            .expect_err("a missing header is not the token");
        assert!(matches!(err, ApiError::Unauthorized(_)), "got: {err:?}");
        let err = ensure_internal_token_matches(Some("shared"), &headers_with(Some("")))
            .expect_err("an empty header is not the token");
        assert!(matches!(err, ApiError::Unauthorized(_)), "got: {err:?}");
    }

    #[test]
    fn the_configured_token_is_accepted() {
        assert!(
            ensure_internal_token_matches(Some("shared"), &headers_with(Some("shared"))).is_ok()
        );
        let err = ensure_internal_token_matches(Some("shared"), &headers_with(Some("other")))
            .expect_err("a different token is refused");
        assert!(matches!(err, ApiError::Unauthorized(_)), "got: {err:?}");
    }

    #[test]
    fn constant_time_compare_matches_only_equal_buffers() {
        assert!(subtle_ct_eq(b"abc", b"abc"));
        assert!(!subtle_ct_eq(b"abc", b"abd"));
        assert!(!subtle_ct_eq(b"abc", b"abcd"));
        assert!(!subtle_ct_eq(b"", b"a"));
    }

    #[test]
    fn backoff_from_reported_attempts_is_positive() {
        // The jittered value always waits at least a second…
        assert!(backoff_delay(i64::from(1)).num_seconds() >= 1);
        // …and the unjittered curve reaches the policy's cap rather than a
        // constant in this file.
        let cap = core_domain::retry::policy(core_domain::retry::Subsystem::Email).cap;
        assert_eq!(
            core_mail::outbound::backoff_delay_with(i64::from(9), 1.0).num_seconds(),
            i64::try_from(cap.as_secs()).expect("cap fits in i64")
        );
    }
}

// --- SLA/automation effect surface (stage2-sla lane) ---
// Internal machine surface for the worker (§4.1 single-writer contract).
//
// Purpose: the ONLY write path for worker-computed effects. The SLA
// evaluation loop posts ladder verdicts here; the automations evaluator
// posts rule effects here. core-api applies them through its normal,
// event-emitting, audit-logged code paths — the worker itself never
// touches domain tables.
//
// Auth: `Authorization: Bearer <MARULA_INTERNAL_TOKEN>`, compared in
// constant time. When the env var is unset the whole surface is disabled
// (404) — a deployment without the token has no machine seam at all.
//
// Non-purpose: no user-facing endpoints, no evaluation logic of its own —
// verdicts arrive precomputed and are re-verified only for idempotency.
// Most machine callers carry no principal, so most of this surface has no
// permission matrix to apply. The ONE exception is the workflow node seam
// below: a run acts as its author, so that endpoint takes a principal and
// applies the same matrix a user route would (Wave 56 lane
// `p56-workflow-seam`).

use crate::auth::middleware::require_permission;
use crate::org_tx;
use crate::routes::board_access::authorize_board_op;
use core_db::search::SearchKind;

use core_domain::entities::{Actor, AuditEvent, Principal};
use core_domain::policy::{Action, BoardOp, Module, Permission};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use uuid::Uuid;

/// Constant-time bearer check against the configured internal token.
pub(crate) fn require_internal_token(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    let Some(expected) = state
        .config
        .internal_token
        .as_deref()
        .filter(|token| !token.trim().is_empty())
    else {
        // No token configured — or a blank one, which is not a token — so the
        // surface is disabled entirely rather than matching a bare
        // `Authorization: Bearer `.
        return Err(ApiError::NotFound);
    };
    let provided = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| ApiError::Unauthorized("missing bearer token".into()))?;
    let ok = expected.as_bytes().ct_eq(provided.as_bytes()).into();
    if ok {
        Ok(())
    } else {
        Err(ApiError::Unauthorized("invalid internal token".into()))
    }
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct SlaVerdictRequest {
    pub org_id: Uuid,
    pub ticket_id: Uuid,
    /// 'first_response' | 'resolution'
    pub target: String,
    /// Ladder step that fired (ledger key).
    pub step_id: Uuid,
    /// 'risk' | 'breach' | 'escalate'
    pub trigger: String,
    /// Extra recipients from the ladder step; the assignee is added
    /// server-side.
    pub notify_user_ids: Vec<Uuid>,
    /// Human-facing headline, e.g. "[MAR-12] SLA risk on resolution".
    pub title: String,
    pub body: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct VerdictResponse {
    /// False when the ledger had already recorded this fire (idempotent
    /// replay after a worker retry) — nothing was written or notified.
    pub applied: bool,
    pub reason: Option<String>,
}

/// POST /api/internal/sla/verdict — fire-once application of one ladder
/// step: ledger insert (PK-guarded), breach flip, notification fan-out with
/// preference gates, events + audit, all in ONE transaction.
#[utoipa::path(operation_id = "internal_sla_verdict", post, path = "/api/internal/sla/verdict", tag = "sla",
    request_body = SlaVerdictRequest,
    responses((status = 200, body = VerdictResponse)))]
pub async fn sla_verdict(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SlaVerdictRequest>,
) -> ApiResult<Json<VerdictResponse>> {
    require_internal_token(&state, &headers)?;
    let trigger = core_domain::sla_engine::StepTrigger::parse(&req.trigger)
        .ok_or_else(|| ApiError::Validation(format!("unknown trigger {}", req.trigger)))?;
    let target = core_domain::sla_engine::SlaTarget::parse(&req.target)
        .ok_or_else(|| ApiError::Validation(format!("unknown target {}", req.target)))?;
    if req.title.trim().is_empty() {
        return Err(ApiError::Validation("title is required".into()));
    }
    let kind = trigger.notification_kind();

    let applied = org_tx::with_org_tx(&state, req.org_id, req.org_id, |mut ctx| async move {
        let ticket =
            match core_db::tickets::get_ticket(&mut *ctx.tx, req.org_id, req.ticket_id).await {
                Ok(t) => t,
                Err(_) => {
                    return Ok((
                        ctx,
                        VerdictResponse {
                            applied: false,
                            reason: Some("ticket_not_found".into()),
                        },
                    ));
                }
            };

        // Idempotency floor: the PK decides. A racing duplicate loses here
        // and NOTHING below executes.
        let first_fire = core_db::sla::try_record_fired(
            &mut *ctx.tx,
            req.org_id,
            req.ticket_id,
            req.step_id,
            target.as_str(),
        )
        .await?;
        if !first_fire {
            return Ok((
                ctx,
                VerdictResponse {
                    applied: false,
                    reason: Some("already_fired".into()),
                },
            ));
        }

        if trigger == core_domain::sla_engine::StepTrigger::Breach {
            core_db::sla::mark_breached(&mut *ctx.tx, req.ticket_id).await?;
        }

        // Recipients: explicit ladder recipients ∪ ticket assignee.
        let mut recipients = req.notify_user_ids.clone();
        if let Some(assignee) = ticket.assignee_id {
            if !recipients.contains(&assignee) {
                recipients.push(assignee);
            }
        }
        for user_id in recipients {
            // Preference chain gates whether the inbox row exists; the
            // email leg is decided later by the worker notifier against
            // the same chain (quiet hours auto-bypass for breach/escalate).
            let pref = core_db::notifications::effective_preference(
                &mut *ctx.tx,
                req.org_id,
                user_id,
                kind.as_str(),
            )
            .await?;
            if !pref.in_app {
                continue;
            }
            let notification = core_db::notifications::insert(
                &mut *ctx.tx,
                Uuid::now_v7(),
                req.org_id,
                user_id,
                kind.as_str(),
                Some(req.ticket_id),
                req.title.trim(),
                req.body.as_deref(),
            )
            .await?;
            ctx.emit(
                types::NOTIFICATION_CREATED,
                "notification",
                Some(notification.id.to_string().as_str()),
                &serde_json::to_value(core_domain::events::NotificationCreated {
                    user_id,
                    kind: kind.as_str().to_string(),
                    ticket_id: Some(req.ticket_id),
                    title: notification.title.clone(),
                })
                .unwrap_or_default(),
            )
            .await?;
        }

        ctx.emit(
            types::SLA_ESCALATION_FIRED,
            "ticket",
            Some(req.ticket_id.to_string().as_str()),
            &serde_json::json!({
                "ticket_id": req.ticket_id,
                "target": target.as_str(),
                "trigger": trigger.as_str(),
                "step_id": req.step_id,
                "title": req.title.trim(),
            }),
        )
        .await?;

        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id: req.org_id,
                actor: Actor::System,
                action: "sla.escalation".into(),
                entity_type: Some("ticket".into()),
                entity_id: Some(req.ticket_id.to_string()),
                detail: serde_json::json!({
                    "target": target.as_str(),
                    "trigger": trigger.as_str(),
                    "step_id": req.step_id,
                }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;

        Ok((
            ctx,
            VerdictResponse {
                applied: true,
                reason: None,
            },
        ))
    })
    .await?;

    Ok(Json(applied))
}

/// A plugin invocation FAULT as the HTTP answer the caller classifies on.
///
/// `503 service_unavailable` is not a new code: `core_domain::retry` already
/// reads 5xx as `ErrorClass::Transient`, so the workflow executor records the
/// step as `node_unreachable` and stops the run `Failed` (the retryable state),
/// and the automation runner retries its batch under the queue's backoff. A 4xx
/// would be classified permanent and kill the job instead. The reason is the
/// audit row's own word, so the two records agree.
fn plugin_fault(outcome: &plugin_exec::SurfaceOutcome) -> ApiError {
    ApiError::Unavailable(format!("plugin runtime fault: {}", outcome.skip_reason()))
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct EffectsRequest {
    pub org_id: Uuid,
    /// The rule whose effects these are. Required in practice: the rule's
    /// recorded author is the principal the batch runs as (Wave 58 lane
    /// `p58-effects-seam`), so a call that names no rule is refused. Optional
    /// in the wire shape so "no rule" is expressible and refusable rather than
    /// a sentinel the seam guesses at.
    #[serde(default)]
    pub rule_id: Option<Uuid>,
    /// The ticket the subject resolved to. `None` on a board-subject match
    /// (Wave 43 lane 3) — there is no ticket to act on.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub ticket_id: Option<Uuid>,
    /// The board a ticket-less subject is scoped to.
    #[schema(value_type = Option<uuid::Uuid>)]
    pub board_id: Option<Uuid>,
    /// AutomationAction documents, parsed and validated via core-domain.
    pub actions: serde_json::Value,
}

/// POST /api/internal/effects — applies automation-rule effects to one
/// ticket through the SAME write paths users go through (ticket patch,
/// comment insert, notification fan-out), emitting every corresponding
/// domain event tagged `via_automation` so evaluators never loop.
///
/// The subject may be ticket-less (Wave 43 lane 3): a board-scoped rule
/// whose envelope carried no ticket. Then the board is resolved for scope
/// and only subject-agnostic effects (notifications) run — every
/// ticket-writing effect skips with a warn, never fails the batch, so one
/// bad rule can never wedge the queue.
///
/// # The batch runs as the rule's author (Wave 58 lane `p58-effects-seam`)
///
/// The token is one deployment-wide bearer, so before this lane the request's
/// `org_id` was both the RLS scope and the actor: the holder of the token could
/// name any org and write there with no permission check. The principal is now
/// the author recorded on `automation_rules.created_by`, resolved into a full
/// [`Principal`] exactly as a session builds one, and the grant a manual write
/// would need is applied before dispatch ([`effects_authority`]). A rule with
/// no author is refused rather than attributed: the remedy is an admin
/// re-saving it, which records the editor as the author. The batch's action
/// list must be the rule's own, so a rule id authorises that rule's effects and
/// not the author's whole authority. Every refusal is a
/// typed 4xx with an `automation.effects_denied` audit row, and nothing the
/// batch asked to write survives: the identity and matrix gates refuse before
/// the write transaction opens, and a board denial rolls it back.
#[utoipa::path(operation_id = "internal_effects", post, path = "/api/internal/effects", tag = "automations",
    request_body = EffectsRequest,
    responses((status = 200, body = Object)))]
pub async fn effects(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EffectsRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    require_internal_token(&state, &headers)?;
    let actions: Vec<core_domain::automations::AutomationAction> =
        serde_json::from_value(req.actions.clone()).map_err(|e| {
            // Raw serde text stays server-side (Wave 13 lane 1).
            tracing::debug!(error = %e, "actions document failed to parse");
            ApiError::Validation("actions document is malformed or has the wrong shape".into())
        })?;
    core_domain::automations::validate_actions(&actions)?;
    let org_id = req.org_id;
    // The subject survives the write closure, which takes `req` by move, so a
    // refusal raised by the board gate can still name what was being written.
    let ticket_id = req.ticket_id;
    // Which grants this batch needs is decided by the actions it carries, not
    // by the route it arrived on.
    let authority = effects_authority(&actions);

    // A call that names no rule names no principal: the rule's author is what
    // this seam runs as, so there is nothing to resolve and nothing to check.
    let Some(rule_id) = req.rule_id else {
        let error = ApiError::Forbidden(
            "the effects call names no rule, and a rule's author is the principal its effects run as"
                .into(),
        );
        audit_effects_refusal(
            &state,
            EffectsRefusal {
                org_id,
                rule_id: None,
                ticket_id,
                author: None,
                reason_code: "no_rule",
                required: None,
                board_scoped: false,
                error: &error,
            },
        )
        .await;
        return Err(error);
    };
    let (author, principal) =
        match effects_principal(&state, org_id, rule_id, authority, &actions).await? {
            EffectsPreflight::Resolved { author, principal } => (author, principal),
            EffectsPreflight::Refused(gate) => {
                audit_effects_refusal(
                    &state,
                    EffectsRefusal {
                        org_id,
                        rule_id: Some(rule_id),
                        ticket_id,
                        author: gate.author,
                        reason_code: gate.reason_code,
                        required: gate.required,
                        board_scoped: false,
                        error: &gate.error,
                    },
                )
                .await;
                return Err(gate.error);
            }
        };

    // The plugin action arm needs the artifact store and the plugin pool; both
    // are cheap clones, and taking them before the transaction means the
    // closure does not have to borrow the state it is running inside.
    let db = state.pool.clone();
    let store = state.store.clone();
    let plugin_pool = state.plugin_pool.clone();
    // The at-rest key the parent-side egress transport needs (W53-12): it is
    // cloned here, so it rides into the closure beside the handles.
    let secret_key = state.config.secret_key.clone();

    let applied = org_tx::with_org_tx(&state, org_id, author, move |mut ctx| async move {
        // The grant check a manual write needs is the matrix one, and the org
        // half of it already passed before this transaction opened. The board
        // half needs the ticket, so it runs here, inside the same transaction
        // that writes: a role revoked a moment ago refuses the batch instead of
        // letting it through on a stale read.
        //
        // Ticket subject: the ticket row the effects write through. Board
        // subject: no ticket, and the board must resolve in this org or the
        // whole request is refused — a board that is not ours is not a scope.
        let ticket = match req.ticket_id {
            Some(ticket_id) => Some(
                core_db::tickets::get_ticket(&mut *ctx.tx, req.org_id, ticket_id)
                    .await
                    .map_err(|_| ApiError::NotFound)?,
            ),
            None => {
                if let Some(board_id) = req.board_id {
                    core_db::boards::get_board(&mut *ctx.tx, req.org_id, board_id)
                        .await
                        .map_err(|_| ApiError::NotFound)?;
                }
                None
            }
        };
        if authority.ticket_write {
            if let Some(ticket) = ticket.as_ref() {
                authorize_board_op(
                    &mut ctx.tx,
                    &principal,
                    ticket.board_id,
                    BoardOp::WorkTicket,
                )
                .await?;
            }
        }
        // `ticket.board_id` rides every emitted payload so the realtime
        // layer can fan these automation writes out to the board channel.

        // Every payload this request emits carries the loop guard.
        let marker = serde_json::json!({ core_domain::automations::VIA_AUTOMATION_KEY: true });

        for action in &actions {
            match action {
                core_domain::automations::AutomationAction::AssignUser { user_id } => {
                    let Some(ticket) = ticket.as_ref() else {
                        skip_ticket_effect(rule_id, action);
                        continue;
                    };
                    let user =
                        match core_db::users::get_user(&mut *ctx.tx, req.org_id, *user_id).await {
                            Ok(u) if u.is_active => u,
                            _ => continue, // unknown/inactive target: skip, never fail the batch
                        };
                    core_db::tickets::update_ticket(
                        &mut *ctx.tx,
                        req.org_id,
                        ticket.id,
                        core_db::tickets::TicketPatch {
                            title: None,
                            body: None,
                            priority: None,
                            assignee_id: Some(Some(*user_id)),
                            client_id: None,
                            site_id: None,
                            contact_id: None,
                            due_at: None,

                            type_id: None,
                            category_id: None,
                        },
                    )
                    .await?;
                    let mut payload = serde_json::to_value(core_domain::events::TicketAssigned {
                        ticket_id: ticket.id,
                        board_id: ticket.board_id,
                        assignee_id: Some(*user_id),
                        // The rule's author is the one doing the assigning.
                        assigned_by: Some(author),
                    })
                    .unwrap_or_default();
                    payload["via_automation"] = marker["via_automation"].clone();
                    ctx.emit(
                        types::TICKET_ASSIGNED,
                        "ticket",
                        Some(ticket.id.to_string().as_str()),
                        &payload,
                    )
                    .await?;
                    let _ = user;
                }
                core_domain::automations::AutomationAction::SetPriority { priority } => {
                    let Some(ticket) = ticket.as_ref() else {
                        skip_ticket_effect(rule_id, action);
                        continue;
                    };
                    core_db::tickets::update_ticket(
                        &mut *ctx.tx,
                        req.org_id,
                        ticket.id,
                        core_db::tickets::TicketPatch {
                            title: None,
                            body: None,
                            priority: Some(*priority),
                            assignee_id: None,
                            client_id: None,
                            site_id: None,
                            contact_id: None,
                            due_at: None,
                            type_id: None,
                            category_id: None,
                        },
                    )
                    .await?;
                    let mut payload = marker.clone();
                    payload["ticket_id"] = serde_json::json!(ticket.id);
                    ctx.emit(
                        types::TICKET_UPDATED,
                        "ticket",
                        Some(ticket.id.to_string().as_str()),
                        &payload,
                    )
                    .await?;
                }
                core_domain::automations::AutomationAction::AddInternalComment { body } => {
                    let Some(ticket) = ticket.as_ref() else {
                        skip_ticket_effect(rule_id, action);
                        continue;
                    };
                    let comment = core_db::tickets::insert_comment(
                        &mut *ctx.tx,
                        core_db::tickets::NewTicketComment {
                            id: Uuid::now_v7(),
                            org_id: req.org_id,
                            ticket_id: ticket.id,
                            // The batch runs as the rule's author, so the note
                            // is theirs rather than an unattributed row.
                            author_id: Some(author),
                            kind: core_domain::status::NoteKind::Internal,
                            body: body.trim(),
                            workflow_meta: None,
                        },
                    )
                    .await?;
                    let mut payload =
                        serde_json::to_value(core_domain::events::TicketCommentAdded {
                            comment: comment.clone(),
                            mentioned_user_ids: vec![],
                        })
                        .unwrap_or_default();
                    payload["via_automation"] = marker["via_automation"].clone();
                    ctx.emit(
                        types::TICKET_COMMENT_ADDED,
                        "ticket_comment",
                        Some(comment.id.to_string().as_str()),
                        &payload,
                    )
                    .await?;
                }
                core_domain::automations::AutomationAction::NotifyUsers {
                    user_ids,
                    kind,
                    title,
                } => {
                    // Subject-agnostic: a notification links to the ticket
                    // when there is one, and stands alone when there is not.
                    let ticket_id = ticket.as_ref().map(|t| t.id);
                    for user_id in user_ids {
                        let pref = core_db::notifications::effective_preference(
                            &mut *ctx.tx,
                            req.org_id,
                            *user_id,
                            kind.as_str(),
                        )
                        .await?;
                        if !pref.in_app {
                            continue;
                        }
                        let notification = core_db::notifications::insert(
                            &mut *ctx.tx,
                            Uuid::now_v7(),
                            req.org_id,
                            *user_id,
                            kind.as_str(),
                            ticket_id,
                            title.trim(),
                            None,
                        )
                        .await?;
                        let mut payload =
                            serde_json::to_value(core_domain::events::NotificationCreated {
                                user_id: *user_id,
                                kind: kind.as_str().to_string(),
                                ticket_id,
                                title: notification.title.clone(),
                            })
                            .unwrap_or_default();
                        payload["via_automation"] = marker["via_automation"].clone();
                        ctx.emit(
                            types::NOTIFICATION_CREATED,
                            "notification",
                            Some(notification.id.to_string().as_str()),
                            &payload,
                        )
                        .await?;
                    }
                }
                core_domain::automations::AutomationAction::PluginAction { entry_key, params } => {
                    let Some(ticket) = ticket.as_ref() else {
                        skip_ticket_effect(rule_id, action);
                        continue;
                    };
                    // The invocation path owns every gate: the registry row, the
                    // install, the pinned manifest, `authorize_invocation`, the
                    // module and the audit row (ADR 0023 Decisions 3 and 7).
                    // A refused attempt is a skip for this batch, exactly as the
                    // hardcoded effect skipped — and now it is audited.
                    // `secret_key` is cloned before the transaction, so this
                    // closure does not borrow the state it runs inside.
                    let mut egress = crate::plugin_http::ParentEgress::new(secret_key.clone());
                    let outcome = plugin_exec::invoke_surface_with(
                        &mut ctx.tx,
                        &db,
                        &*store,
                        &plugin_pool,
                        &mut egress,
                        &plugin_exec::SurfaceCall {
                            org_id: req.org_id,
                            entry_key,
                            surface: SurfaceKind::Action,
                            params,
                            ticket_id: Some(ticket.id),
                        },
                    )
                    .await?;
                    // A FAULT is not a skip. The worker died or the transport
                    // broke, so the comment did not happen because something is
                    // broken; a 5xx makes the automation job retry the batch
                    // (`worker::effects` classifies 5xx as transient), where a
                    // skip would record the outage as the plugin's decision.
                    if outcome.is_fault() {
                        return Err(plugin_fault(&outcome));
                    }
                    let Some(comment) = outcome.comment else {
                        continue;
                    };
                    let mut payload =
                        serde_json::to_value(core_domain::events::TicketCommentAdded {
                            comment: comment.clone(),
                            mentioned_user_ids: vec![],
                        })
                        .unwrap_or_default();
                    payload["via_automation"] = marker["via_automation"].clone();
                    payload["plugin_action"] = serde_json::json!(entry_key);
                    ctx.emit(
                        types::TICKET_COMMENT_ADDED,
                        "ticket_comment",
                        Some(comment.id.to_string().as_str()),
                        &payload,
                    )
                    .await?;
                }
            }
        }

        ctx.emit(
            types::AUTOMATION_TRIGGERED,
            "automation_rule",
            Some(rule_id.to_string().as_str()),
            &serde_json::json!({
                "rule_id": rule_id,
                "ticket_id": req.ticket_id,
                "actions_applied": actions.len(),
                "actor_user_id": author,
                "via_automation": true,
            }),
        )
        .await?;

        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id: req.org_id,
                // The rule's author is the principal the batch ran as, so the
                // row names them rather than the anonymous system actor it
                // used to carry.
                actor: Actor::Human(author),
                action: "automation.applied".into(),
                // A ticket-less subject audits against the rule that fired;
                // the ticket variant keeps its per-ticket row.
                entity_type: Some(if req.ticket_id.is_some() {
                    "ticket".into()
                } else {
                    "automation_rule".into()
                }),
                entity_id: match req.ticket_id {
                    Some(ticket_id) => Some(ticket_id.to_string()),
                    None => Some(rule_id.to_string()),
                },
                detail: serde_json::json!({
                    "rule_id": rule_id,
                    "board_id": req.board_id,
                    "actions": actions.len(),
                    "actor_user_id": author,
                }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;

        Ok((ctx, serde_json::json!({ "applied": actions.len() })))
    })
    .await;

    let applied = match applied {
        Ok(applied) => applied,
        Err(error @ (ApiError::Forbidden(_) | ApiError::Unauthorized(_))) => {
            // The only refusal this transaction can raise is the board gate:
            // the matrix half, the identity and the author were checked before
            // it opened. The transaction rolled back with the error, so the
            // record is written on its own connection.
            audit_effects_refusal(
                &state,
                EffectsRefusal {
                    org_id,
                    rule_id: Some(rule_id),
                    ticket_id,
                    author: Some(author),
                    reason_code: "missing_grant",
                    required: Some("tickets:edit"),
                    board_scoped: authority.ticket_write,
                    error: &error,
                },
            )
            .await;
            return Err(error);
        }
        Err(error) => return Err(error),
    };

    Ok(Json(applied))
}

/// One warn line for a ticket-writing effect a board-subject rule cannot
/// apply. Kept out of the match arms so each arm stays a `continue`.
fn skip_ticket_effect(rule_id: Uuid, action: &core_domain::automations::AutomationAction) {
    tracing::warn!(
        rule = ?rule_id,
        effect = action.as_str(),
        "board-subject rule: effect needs a ticket, skipped"
    );
}

/// Which grants one effects batch needs, derived from the actions it carries.
///
/// This is a mapping onto the one matrix in `core_domain::policy`, not a second
/// matrix: every field below resolves to a `Permission` the direct route checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct EffectsAuthority {
    /// The batch writes to a ticket. The manual route needs the matrix grant
    /// `tickets:edit` and then `BoardOp::WorkTicket` on the ticket's board
    /// (`routes/tickets.rs`), which is what this seam now applies.
    ticket_write: bool,
    /// The batch puts text in org members' inboxes. No user route sends an
    /// in-app notification on someone else's behalf; the org surface that
    /// governs fan-out is the admin matrix, so the grant is `admin:edit` —
    /// the same answer the workflow seam gives `notification.send`.
    notify: bool,
}

/// The authority one action list requires. An action set that asks for both is
/// checked for both; an empty set needs neither, and writes nothing either.
fn effects_authority(actions: &[core_domain::automations::AutomationAction]) -> EffectsAuthority {
    let mut authority = EffectsAuthority::default();
    for action in actions {
        match action {
            core_domain::automations::AutomationAction::AssignUser { .. }
            | core_domain::automations::AutomationAction::SetPriority { .. }
            | core_domain::automations::AutomationAction::AddInternalComment { .. } => {
                authority.ticket_write = true;
            }
            core_domain::automations::AutomationAction::NotifyUsers { .. } => {
                authority.notify = true;
            }
            // The plugin arm is gated by the install's granted capabilities,
            // re-checked against the live install at execution time by
            // `authorize_invocation` (ADR 0023, Decisions 3 and 7). That is the
            // workflow seam's `plugin.action` posture, and this seam keeps it:
            // the author still has to be a real, active member.
            core_domain::automations::AutomationAction::PluginAction { .. } => {}
        }
    }
    authority
}

/// What resolving a batch's principal produced.
enum EffectsPreflight {
    Resolved { author: Uuid, principal: Principal },
    Refused(EffectsGate),
}

/// A refusal the effects gate produced, in the terms the audit row needs.
struct EffectsGate {
    error: ApiError,
    /// Stable machine word: `rule_not_found`, `no_author`, `author_not_member`,
    /// `author_inactive`, `missing_grant`.
    reason_code: &'static str,
    /// The permission key when the refusal was a grant, not an identity.
    required: Option<&'static str>,
    author: Option<Uuid>,
}

impl EffectsGate {
    fn new(error: ApiError, reason_code: &'static str) -> Self {
        Self {
            error,
            reason_code,
            required: None,
            author: None,
        }
    }
}

/// Resolves the principal an effects batch runs as: the author on the rule.
///
/// The read happens on a short transaction because the write transaction has to
/// be seeded with that user id before it opens. Each refusal carries the audit
/// detail with it, so the caller can record it on its own connection once this
/// read transaction is gone. Infrastructure failures stay `Err` and are not
/// recorded as denials.
///
/// The batch's action list must be the rule's own. Without that, naming any
/// authored rule would authorise any action under that author, which is the
/// "caller names the principal" contract this lane rejected, wearing a rule id.
async fn effects_principal(
    state: &AppState,
    org_id: Uuid,
    rule_id: Uuid,
    authority: EffectsAuthority,
    actions: &[core_domain::automations::AutomationAction],
) -> ApiResult<EffectsPreflight> {
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, org_id)
        .await
        .map_err(ApiError::from)?;
    let rule = match core_db::automations::get(&mut *tx, org_id, rule_id).await {
        Ok(rule) => rule,
        Err(core_db::DbError::NotFound) => {
            let _ = tx.rollback().await;
            return Ok(EffectsPreflight::Refused(EffectsGate::new(
                ApiError::NotFound,
                "rule_not_found",
            )));
        }
        Err(error) => {
            let _ = tx.rollback().await;
            return Err(ApiError::from(error));
        }
    };
    // A rule with no author is refused, never attributed: attributing it to an
    // owner would hand the rule more authority than it was created with, which
    // is the trade the executor already refuses for an unauthored document
    // (migration 0133). The remedy is an admin re-saving the rule.
    let Some(author) = rule.created_by else {
        let _ = tx.rollback().await;
        return Ok(EffectsPreflight::Refused(EffectsGate::new(
            ApiError::Forbidden(
                "the rule has no author, and a rule that acts for nobody is refused".into(),
            ),
            "no_author",
        )));
    };
    // The rule id is a handle to THIS rule's effects, not a stand-in for the
    // author's whole authority: a batch whose actions are not the stored ones
    // is refused rather than run. The worker sends the actions it matched, so
    // the only ways here are tampering or a rule edited after the job was
    // enqueued, and both should stop instead of writing something nobody
    // authored.
    let stored: Option<Vec<core_domain::automations::AutomationAction>> =
        serde_json::from_value(rule.actions.clone()).ok();
    if stored.as_deref() != Some(actions) {
        let _ = tx.rollback().await;
        let mut gate = EffectsGate::new(
            ApiError::Forbidden(
                "the batch's actions are not the rule's actions, and a rule id authorises only that rule's effects"
                    .into(),
            ),
            "actions_mismatch",
        );
        gate.author = Some(author);
        return Ok(EffectsPreflight::Refused(gate));
    }
    let principal = match seam_principal(&mut tx, org_id, author).await {
        Ok(principal) => principal,
        // `seam_principal` answers Unauthorized for "not a user of this org"
        // and Forbidden for "a user, but inactive". Both are refusals, and the
        // row says which.
        Err(ApiError::Unauthorized(reason)) => {
            let _ = tx.rollback().await;
            let mut gate = EffectsGate::new(ApiError::Forbidden(reason), "author_not_member");
            gate.author = Some(author);
            return Ok(EffectsPreflight::Refused(gate));
        }
        Err(ApiError::Forbidden(reason)) => {
            let _ = tx.rollback().await;
            let mut gate = EffectsGate::new(ApiError::Forbidden(reason), "author_inactive");
            gate.author = Some(author);
            return Ok(EffectsPreflight::Refused(gate));
        }
        Err(error) => {
            let _ = tx.rollback().await;
            return Err(error);
        }
    };
    let checks = [
        (
            authority.ticket_write,
            Permission::Matrix {
                module: Module::Tickets,
                action: Action::Edit,
            },
            "tickets:edit",
        ),
        (
            authority.notify,
            Permission::Matrix {
                module: Module::Admin,
                action: Action::Edit,
            },
            "admin:edit",
        ),
    ];
    for (needed, permission, key) in checks {
        if !needed {
            continue;
        }
        if let Err(error) = require_permission(&principal, permission) {
            let _ = tx.rollback().await;
            let mut gate = EffectsGate::new(error, "missing_grant");
            gate.required = Some(key);
            gate.author = Some(author);
            return Ok(EffectsPreflight::Refused(gate));
        }
    }
    tx.commit().await.map_err(ApiError::from)?;
    Ok(EffectsPreflight::Resolved { author, principal })
}

/// The facts an effects refusal row carries.
struct EffectsRefusal<'a> {
    org_id: Uuid,
    rule_id: Option<Uuid>,
    ticket_id: Option<Uuid>,
    author: Option<Uuid>,
    reason_code: &'static str,
    required: Option<&'static str>,
    board_scoped: bool,
    error: &'a ApiError,
}

/// Records a refusal on its own connection.
///
/// The write transaction has already rolled back when this runs, so the row
/// cannot ride it — and a denial that left no trace would be an invisible stop.
/// The reason word is the audit row's own, so the response and the record agree.
async fn audit_effects_refusal(state: &AppState, refusal: EffectsRefusal<'_>) {
    let reason = match refusal.error {
        ApiError::Forbidden(reason) | ApiError::Unauthorized(reason) => reason.clone(),
        ApiError::NotFound => "the rule is not visible in this org".to_string(),
        _ => return,
    };
    let event = AuditEvent {
        id: Uuid::now_v7(),
        org_id: refusal.org_id,
        // A call that names nobody has no human to attribute the refusal to, so
        // it is the machine seam's own row.
        actor: refusal.author.map_or(Actor::System, Actor::Human),
        action: "automation.effects_denied".into(),
        entity_type: Some("automation_rule".into()),
        entity_id: refusal.rule_id.map(|rule_id| rule_id.to_string()),
        detail: json!({
            "rule_id": refusal.rule_id,
            "ticket_id": refusal.ticket_id,
            "author_user_id": refusal.author,
            "reason_code": refusal.reason_code,
            "required": refusal.required,
            "board_scoped": refusal.board_scoped,
            "reason": reason,
        }),
        ip: None,
        occurred_at: chrono::Utc::now(),
    };
    let mut tx = match state.pool.begin().await {
        Ok(tx) => tx,
        Err(error) => {
            tracing::error!(%error, "effects refusal audit failed");
            return;
        }
    };
    if let Err(error) = core_db::set_org(&mut tx, refusal.org_id).await {
        tracing::error!(%error, "effects refusal audit failed");
        return;
    }
    if let Err(error) = core_db::audit::insert(&mut *tx, &event).await {
        tracing::error!(%error, "effects refusal audit failed");
        return;
    }
    if let Err(error) = tx.commit().await {
        tracing::error!(%error, "effects refusal audit failed");
    }
}

// --- webhook delivery ledger (stage2-webhooks lane) ---
//
// Purpose: the write seam for the worker's signed-webhook delivery loop.
// Each delivery attempt is POSTed here and inserted into the per-attempt
// ledger with a unique guard, so at-least-once workers can report the same
// attempt twice without ever double-logging. Auth + disable semantics are
// identical to the SLA/automation surface above (§4.1 single-writer).
// Deliberately NOT in OpenAPI/SDK.
//
// Non-purpose: no signing, no retry math (worker), no event emission —
// deliveries are bookkeeping, never domain mutations.

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct WebhookDeliveryRecord {
    pub webhook_id: Uuid,
    pub event_id: Uuid,
    pub event_type: String,
    pub attempt: i32,
    pub response_status: Option<i32>,
    pub next_retry_at: Option<chrono::DateTime<chrono::Utc>>,
    pub delivered_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_error: Option<String>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct WebhookDeliveriesRequest {
    pub org_id: Uuid,
    pub records: Vec<WebhookDeliveryRecord>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct WebhookDeliveriesResponse {
    pub applied: usize,
}

/// POST /api/internal/webhook/deliveries — idempotent attempt-log writes.
/// Cross-org batch runs as table owner; each record commits separately so
/// one bad row cannot roll back the batch.
#[utoipa::path(operation_id = "internal_webhook_deliveries", post, path = "/api/internal/webhook/deliveries", tag = "internal",
    request_body = WebhookDeliveriesRequest,
    responses((status = 200, body = WebhookDeliveriesResponse)))]
pub async fn webhook_deliveries(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WebhookDeliveriesRequest>,
) -> ApiResult<Json<WebhookDeliveriesResponse>> {
    require_internal_token(&state, &headers)?;
    let mut applied = 0_usize;
    for record in &req.records {
        if record.attempt < 1 {
            return Err(ApiError::Validation("attempt must be >= 1".into()));
        }
        let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
        // No set_org on purpose: the worker pool is the owner role and one
        // batch spans orgs (same posture as claim_outbound above).
        core_db::set_org(&mut tx, req.org_id).await?;
        let logged = core_db::webhooks::insert_delivery_attempt(
            &mut tx,
            req.org_id,
            &core_db::webhooks::NewDeliveryAttempt {
                webhook_id: record.webhook_id,
                event_id: record.event_id,
                event_type: record.event_type.clone(),
                attempt: record.attempt,
                response_status: record.response_status,
                next_retry_at: record.next_retry_at,
                delivered_at: record.delivered_at,
                last_error: record.last_error.clone(),
            },
        )
        .await?;
        if logged {
            // The destination's failure counter moves in the same transaction
            // as the attempt it counts (R3, migration 0144): a counter that
            // advanced while the attempt row rolled back would pause a
            // destination for a delivery the ledger cannot show. A duplicate
            // attempt (the replay the unique constraint rejected) does not
            // count again, which is what `logged` guards.
            //
            // The classification is the webhook policy's, derived from what the
            // ledger stores — delivered means the endpoint answered, a status
            // the policy would not retry means the endpoint refused on the
            // request's merits, anything else is the destination failing.
            let outcome = core_db::webhooks::DestinationOutcome::from_attempt(
                record.delivered_at.is_some(),
                record.response_status,
            );
            let paused = core_db::webhooks::record_destination_outcome(
                &mut tx,
                req.org_id,
                record.webhook_id,
                outcome,
                core_domain::webhooks::pause_after_failures(),
            )
            .await?;
            if let Some(paused_at) = paused {
                tracing::warn!(
                    webhook_id = %record.webhook_id,
                    paused_at = %paused_at,
                    "webhook destination paused after repeated delivery failures"
                );
            }
            applied += 1;
        }
        tx.commit().await.map_err(ApiError::from)?;
    }
    Ok(Json(WebhookDeliveriesResponse { applied }))
}

// --- Search index effect surface (stage2-search lane) ---
/// Constant-time equality over raw bytes; length differences still leak
/// only through the early return (lengths are not secret).
fn token_matches(expected: &str, provided: &str) -> bool {
    let a = expected.as_bytes();
    let b = provided.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    a.ct_eq(b).into()
}

/// Extracts and verifies the internal token; disabled when unset.
fn guard(state: &AppState, headers: &HeaderMap) -> ApiResult<()> {
    let Some(expected) = state.config.internal_token.as_deref() else {
        return Err(ApiError::Unavailable(
            "internal effect surface disabled: MARULA_INTERNAL_TOKEN not configured".into(),
        ));
    };
    let provided = headers
        .get("x-internal-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if !token_matches(expected, provided) {
        return Err(ApiError::Unauthorized("invalid internal token".into()));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct UpsertEntry {
    pub entity_kind: String,
    pub entity_id: Uuid,
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// The document's client scoping (0089): set ONLY for the `document`
    /// kind; every other kind indexes org-global. Absent in legacy
    /// callers — purely additive.
    #[serde(default)]
    pub client_scope: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct DeleteEntry {
    pub entity_kind: String,
    pub entity_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct IndexRequest<E> {
    /// Tenant the rows belong to; bound into the RLS transaction below.
    pub org_id: Uuid,
    pub entries: Vec<E>,
}

#[derive(Debug, serde::Serialize)]
pub struct IndexResult {
    pub applied: usize,
}

/// POST /internal/search/upsert — idempotent row upserts (replays safe).
/// When the org has an embedding-capable provider configured, the batch's
/// vectors are computed BEFORE the write transaction opens (no HTTP while
/// holding a DB tx) and stored alongside; any provider failure leaves the
/// vectors unset and the lexical legs unchanged — indexing never fails
/// because AI is down, and no wrong-width vector is ever stored.
pub async fn upsert(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<IndexRequest<UpsertEntry>>,
) -> ApiResult<Json<IndexResult>> {
    guard(&state, &headers)?;
    if req.entries.len() > 500 {
        return Err(ApiError::Validation("too many entries".into()));
    }
    let mut kinds = Vec::with_capacity(req.entries.len());
    for entry in &req.entries {
        kinds.push(
            SearchKind::parse(&entry.entity_kind)
                .ok_or_else(|| ApiError::Validation("unknown entity_kind".into()))?,
        );
    }
    // Vector leg: one resolution and one batch call for the whole request. A
    // dark leg names no space, so nothing is embedded and nothing is written —
    // the rows keep their lexical entry only.
    let (space, model, embeddings) = match crate::ai::resolve_vector_leg(&state, req.org_id).await {
        crate::ai::VectorLeg::Ready { provider, space } => {
            let texts: Vec<String> = req
                .entries
                .iter()
                .map(|entry| crate::ai::search_embed_text(&entry.title, &entry.body))
                .collect();
            let model = provider_model(&provider);
            let embeddings = crate::ai::embed_batch(&provider, texts).await;
            (Some(space), Some(model), embeddings)
        }
        crate::ai::VectorLeg::Dark { .. } => (None, None, None),
    };
    let applied = org_tx::with_org_tx(&state, req.org_id, req.org_id, |mut ctx| async move {
        let mut applied = 0_usize;
        for (index, (entry, kind)) in req.entries.iter().zip(kinds).enumerate() {
            core_db::search::upsert_row(
                &mut *ctx.tx,
                ctx.org_id,
                kind,
                entry.entity_id,
                entry.parent_id,
                &entry.title,
                &entry.body,
                entry.client_scope,
            )
            .await?;
            if let (Some(space), Some(model), Some(vectors)) = (&space, &model, &embeddings) {
                if let Some(vector) = vectors.get(index) {
                    core_db::search::upsert_embedding(
                        &mut *ctx.tx,
                        ctx.org_id,
                        kind,
                        entry.entity_id,
                        space,
                        model,
                        vector,
                    )
                    .await?;
                }
            }
            applied += 1;
        }
        Ok((ctx, applied))
    })
    .await?;
    Ok(Json(IndexResult { applied }))
}

/// Model name of the resolved provider (provenance for stored vectors).
fn provider_model(provider: &crate::ai::OrgCompletionProvider) -> String {
    match provider {
        crate::ai::OrgCompletionProvider::Embeddings(embeddings) => {
            embeddings.model_name().to_string()
        }
        crate::ai::OrgCompletionProvider::None(_) => String::new(),
    }
}

/// POST /internal/search/delete — removals when source entities vanish.
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<IndexRequest<DeleteEntry>>,
) -> ApiResult<Json<IndexResult>> {
    guard(&state, &headers)?;
    if req.entries.len() > 500 {
        return Err(ApiError::Validation("too many entries".into()));
    }
    let mut kinds = Vec::with_capacity(req.entries.len());
    for entry in &req.entries {
        kinds.push(
            SearchKind::parse(&entry.entity_kind)
                .ok_or_else(|| ApiError::Validation("unknown entity_kind".into()))?,
        );
    }
    let applied = org_tx::with_org_tx(&state, req.org_id, req.org_id, |mut ctx| async move {
        let mut applied = 0_usize;
        for (entry, kind) in req.entries.iter().zip(kinds) {
            core_db::search::delete_row(&mut *ctx.tx, ctx.org_id, kind, entry.entity_id).await?;
            // The vector side table keeps step with the FTS row it mirrors.
            core_db::search::delete_embedding(&mut *ctx.tx, ctx.org_id, kind, entry.entity_id)
                .await?;
            applied += 1;
        }
        Ok((ctx, applied))
    })
    .await?;
    Ok(Json(IndexResult { applied }))
}

// --- vector backfill (§4.5; Wave 12 vector-search lane) ----------------------

#[derive(Debug, Deserialize)]
pub struct SearchBackfillRequest {
    pub org_id: Uuid,
    /// Provider batches to process this call (each batch is
    /// `EMBEDDING_BATCH` rows); the endpoint is idempotent and re-runnable.
    #[serde(default)]
    pub max_batches: Option<i64>,
    /// The re-index run this pass advances (Wave 52 lane R14). The worker's
    /// sweep claims a run, then asks for one pass; the pass marks the run
    /// complete — and drops the org's previous-space rows — in the same
    /// transaction. Absent for an ad-hoc operator backfill.
    #[serde(default)]
    pub run_id: Option<Uuid>,
}

/// POST /internal/search/backfill — idempotent sweep embedding existing
/// `search_index` rows (migration 0062 backfill). Only rows with no fresh
/// vector in the instance's target space, or whose content hash moved on, are
/// embedded, so re-running is free. A dark leg reports its typed reason and
/// embeds nothing; the row counts come back either way, so the sweep's gauge
/// keeps reporting a backlog an operator can act on.
pub async fn search_backfill(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SearchBackfillRequest>,
) -> ApiResult<Json<crate::ai::BackfillReport>> {
    guard(&state, &headers)?;
    let max_batches = req.max_batches.unwrap_or(40).clamp(1, 200);
    let report =
        crate::ai::backfill_org_embeddings(&state, req.org_id, max_batches, req.run_id).await?;
    Ok(Json(report))
}

// --- async import-batch runner (the private build tracker D2 remainder) -----------------------

/// Job kind the generalized 2.7 queue carries for staged import batches.
/// The worker maps this to [`run_import_batch`] below; core-api stays the
/// ONLY database writer (§4.1).
pub const IMPORT_BATCH_JOB_KIND: &str = "import.batch.run";

/// Payload the enqueue endpoint seals into the job row.
#[derive(Debug, Deserialize)]
pub struct ImportBatchRunRequest {
    pub org_id: Uuid,
    pub batch_id: Uuid,
    #[serde(default)]
    pub job_id: Option<Uuid>,
}

/// POST /api/internal/imports/batch/run — replays an async batch's staged
/// ObjectStore chunks through the SAME plan→commit transaction the
/// synchronous chunk path uses, then closes the batch. Chunk commits are
/// individually atomic and idempotent (identical re-pushes skip), so a
/// retried delivery never double-applies. Missing staged data is a typed
/// 4xx (permanent rejection — dead-letter, operator inspects), while DB
/// failures propagate as 5xx so the worker retries with backoff.
pub async fn run_import_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ImportBatchRunRequest>,
) -> ApiResult<Response> {
    require_internal_token(&state, &headers)?;
    // RLS-scoped read (pool carries no app.org_id GUC); internal token
    // carries an org but no user principal, so only the org GUC is set.
    let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
    core_db::set_org(&mut tx, req.org_id).await?;
    let batch = core_db::imports::get_batch(&mut *tx, req.org_id, req.batch_id)
        .await
        .map_err(|_| ApiError::NotFound)?;
    tx.commit().await.map_err(ApiError::from)?;
    if batch.dry_run {
        return Err(ApiError::Validation(
            "dry-run probes are never executed".into(),
        ));
    }
    if batch.finished_at.is_some() {
        // Idempotent redelivery: the work already committed.
        return Ok((
            StatusCode::OK,
            Json(json!({ "applied": true, "skipped": "already finished" })),
        )
            .into_response());
    }
    if batch.queued_at.is_none() {
        return Err(ApiError::Conflict(
            "batch was never queued for async execution".into(),
        ));
    }
    let descriptor = format!(
        "worker:{}",
        req.job_id
            .map(|j| j.to_string())
            .unwrap_or_else(|| "unknown".into())
    );

    for index in 0..batch.staged_chunks {
        let key = core_db::imports::staged_chunk_key(req.org_id, req.batch_id, index);
        let obj = state.store.get(&key).await.map_err(|e| match e {
            core_store::StoreError::NotFound(_) => ApiError::Conflict(format!(
                "staged chunk {index} missing from the object store"
            )),
            other => crate::routes::attachments::store_error(other),
        })?;
        let bytes = axum::body::to_bytes(axum::body::Body::from_stream(obj.stream), usize::MAX)
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("chunk read: {e}")))?;
        let payload: crate::routes::imports::RowsPayload =
            serde_json::from_slice(&bytes).map_err(|e| {
                // Raw serde text stays server-side (Wave 13 lane 1).
                tracing::debug!(error = %e, "staged chunk failed to parse");
                ApiError::Conflict(format!("staged chunk {index} is not a valid chunk"))
            })?;
        let (raw_rows, byte_len) = payload.decode()?;
        core_domain::import_core::enforce_limits(raw_rows.len(), byte_len)?;
        // created_by drives the org_tx user GUC; the batch opener is the
        // documented driving identity for worker-replayed runs.
        crate::routes::imports::commit_chunk(crate::routes::imports::ChunkRun {
            state: &state,
            org_id: req.org_id,
            user_id: batch.created_by,
            batch_id: req.batch_id,
            descriptor: &descriptor,
            template_id: None,
            via_worker: true,
            raw_rows,
        })
        .await?;
    }

    let closed = org_tx::with_org_tx(&state, req.org_id, batch.created_by, |mut ctx| async move {
        let closed = core_db::imports::mark_batch_finished(&mut *ctx.tx, req.org_id, req.batch_id)
            .await
            .map_err(|_| ApiError::NotFound)?;
        ctx.emit(
            types::IMPORT_BATCH_FINISHED,
            "import_batch",
            Some(closed.id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::ImportBatchFinished {
                batch_id: closed.id,
                entity_kind: closed.entity_kind.clone(),
                rows_total: closed.rows_total,
                rows_created: closed.rows_created,
                rows_updated: closed.rows_updated,
                rows_skipped: closed.rows_skipped,
                rows_failed: closed.rows_failed,
            })
            .unwrap_or_else(|_| json!({})),
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id: req.org_id,
                actor: Actor::Import(descriptor.clone()),
                action: "import.batch_finished".into(),
                entity_type: Some("import_batch".into()),
                entity_id: Some(closed.id.to_string()),
                detail: json!({
                    "label": closed.label,
                    "entity_kind": closed.entity_kind,
                    "async": true,
                    "rows_total": closed.rows_total,
                    "rows_created": closed.rows_created,
                    "rows_updated": closed.rows_updated,
                    "rows_skipped": closed.rows_skipped,
                    "rows_failed": closed.rows_failed,
                }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;
        Ok((ctx, closed))
    })
    .await?;

    Ok((
        StatusCode::OK,
        Json(json!({
            "applied": true,
            "batch_id": closed.id,
            "rows_total": closed.rows_total,
            "rows_created": closed.rows_created,
            "rows_updated": closed.rows_updated,
            "rows_skipped": closed.rows_skipped,
            "rows_failed": closed.rows_failed,
        })),
    )
        .into_response())
}

// --- PM schedule generation (Wave 11 lane 9, migration 0056) ---------------------

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct PmGenerateRequest {
    pub org_id: Uuid,
    pub schedule_id: Uuid,
    /// The discharged slot (the schedule's next_run_at at claim time).
    pub slot_at: chrono::DateTime<chrono::Utc>,
}

/// POST /api/internal/pm/generate — generates the ticket instance for one
/// claimed PM schedule slot. Idempotent: the `pm_runs` ledger is unique
/// per (schedule, slot), so a retried job cannot double-generate; the
/// schedule's next occurrence was already advanced by the worker's claim
/// (§4.1: the worker touches only its own scheduling table; this is the
/// ONLY domain write). The machine actor is the org itself.
#[utoipa::path(operation_id = "internal_pm_generate", post, path = "/api/internal/pm/generate", tag = "automations",
    request_body = PmGenerateRequest,
    responses((status = 200, body = Object)))]
pub async fn pm_generate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<PmGenerateRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    require_internal_token(&state, &headers)?;

    let result = org_tx::with_org_tx(&state, req.org_id, req.org_id, |mut ctx| async move {
        // Ledger gate: inert when the slot already discharged (job retry).
        let run_id = Uuid::now_v7();
        let claimed = core_db::recurring::claim_run_slot(
            &mut *ctx.tx,
            run_id,
            req.org_id,
            req.schedule_id,
            req.slot_at,
        )
        .await?;
        if !claimed {
            return Ok((
                ctx,
                json!({ "generated": false, "reason": "slot_already_discharged" }),
            ));
        }
        let schedule =
            core_db::recurring::get_schedule(&mut *ctx.tx, req.org_id, req.schedule_id).await?;
        if !schedule.enabled {
            core_db::recurring::record_run_skipped(
                &mut *ctx.tx,
                run_id,
                req.org_id,
                "schedule_disabled",
            )
            .await?;
            return Ok((
                ctx,
                json!({ "generated": false, "reason": "schedule_disabled" }),
            ));
        }

        // The instance enters the world through the NORMAL creation path
        // (same helpers as POST /api/tickets): board default status,
        // org sequence number, SLA clocks, checklist instantiation, and
        // the ordinary `ticket.created` event — PM instances are first-
        // class tickets, not a parallel artifact kind.
        let status =
            core_db::boards::default_status_for_board(&mut *ctx.tx, schedule.board_id).await?;
        let (prefix, seq) = core_db::orgs::next_ticket_number(&mut *ctx.tx, req.org_id).await?;
        let number = format!("{prefix}-{seq}");
        let ticket = core_db::tickets::insert_ticket(
            &mut ctx.tx,
            core_db::tickets::NewTicket {
                id: Uuid::now_v7(),
                org_id: req.org_id,
                number: &number,
                board_id: schedule.board_id,
                status_id: status.id,
                title: schedule.title.as_str(),
                body: schedule.body.as_deref(),
                priority: schedule.priority,
                client_id: schedule.client_id,
                site_id: schedule.site_id,
                contact_id: None,
                assignee_id: schedule.assignee_id,
                requester_id: None,
                due_at: Some(req.slot_at),
            },
        )
        .await?;
        core_db::recurring::record_run_ticket(&mut *ctx.tx, run_id, req.org_id, ticket.id).await?;
        if let Some(policy) =
            crate::routes::sla_admin::default_policy_cached(&mut ctx.tx, req.org_id).await
        {
            let sla = core_domain::entities::TicketSlaState::init(
                req.org_id,
                ticket.id,
                &policy,
                ticket.priority,
                ticket.created_at,
            );
            core_db::sla::upsert_ticket_state(&mut *ctx.tx, &sla).await?;
        }
        core_db::checklists::instantiate_missing(
            &mut ctx.tx,
            req.org_id,
            schedule.board_id,
            ticket.id,
        )
        .await?;
        core_db::audit::insert(
            &mut *ctx.tx,
            &AuditEvent {
                id: Uuid::now_v7(),
                org_id: req.org_id,
                actor: Actor::System,
                action: "pm_schedule.generated_ticket".into(),
                entity_type: Some("ticket".into()),
                entity_id: Some(ticket.id.to_string()),
                detail: serde_json::json!({
                    "schedule_id": req.schedule_id,
                    "schedule_name": schedule.name,
                    "slot_at": req.slot_at.to_rfc3339(),
                }),
                ip: None,
                occurred_at: chrono::Utc::now(),
            },
        )
        .await?;
        ctx.emit(
            types::TICKET_CREATED,
            "ticket",
            Some(ticket.id.to_string().as_str()),
            &serde_json::to_value(core_domain::events::TicketCreated {
                ticket_id: ticket.id,
                number: ticket.number.0.clone(),
                board_id: ticket.board_id,
                title: ticket.title.clone(),
                priority: ticket.priority,
                client_id: ticket.client_id,
                assignee_id: ticket.assignee_id,
                created_at: ticket.created_at,
            })
            .unwrap_or_default(),
        )
        .await?;
        Ok((
            ctx,
            json!({
                "generated": true,
                "ticket_id": ticket.id,
                "ticket_number": ticket.number.0,
                "slot_at": req.slot_at.to_rfc3339(),
            }),
        ))
    })
    .await?;

    Ok(Json(result))
}

// --- Decision fan-out seam (Wave 23 lane 3) ------------------------------

/// The worker decision subsystem composes state from event envelopes and
/// dispatches ONE speculative fan-out per trigger through THIS seam. The
/// handler is a thin wrapper over the internal decision edge: admission,
/// provider dispatch, shadow store + ledger all live there; this route
/// carries no policy of its own.
#[derive(Debug, Deserialize)]
pub struct DecisionFanOutRequest {
    pub org_id: Uuid,
    pub user_id: Uuid,
    pub surface_key: String,
    pub entity_type: String,
    pub entity_id: Option<Uuid>,
    /// The consumer-composed state (per the surface's `state_template` —
    /// derived temporal fields pre-computed in code, ADR 0011 §4).
    pub state: Value,
    pub request_id: String,
    #[serde(default)]
    pub inventories: HashMap<String, Vec<String>>,
}

#[derive(Debug, Serialize)]
pub struct DecisionThreshold {
    pub act: f64,
    pub review: f64,
}

#[derive(Debug, Serialize)]
pub struct DecisionFanOutResponse {
    /// "ok" — typed answers recorded; "quiet" — degrade-never-5xx.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<Value>,
    /// Per-question act/review thresholds from the effective config —
    /// the consumer gates application against these (act above, pending
    /// between, ignore below; ADR 0010 §5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thresholds: Option<HashMap<String, DecisionThreshold>>,
}

/// POST /internal/decision/fan-out — the worker's only path into the
/// decision edge. Every quiet variant is reported as
/// `{"status":"quiet","reason":...}` with HTTP 200: a decision model that
/// is off, unconfigured, capped, or down must never read as an error to
/// the consumer (the surface acts exactly as it would without a model).
pub async fn decision_fan_out(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DecisionFanOutRequest>,
) -> ApiResult<Json<DecisionFanOutResponse>> {
    guard(&state, &headers)?;
    let ask = crate::routes::decision_edge::DecisionAsk {
        org_id: req.org_id,
        user_id: req.user_id,
        surface_key: &req.surface_key,
        entity_type: &req.entity_type,
        entity_id: req.entity_id,
        state: req.state,
        request_id: req.request_id,
        inventories: req.inventories.clone(),
    };
    match crate::routes::decision_edge::decide(&state, ask).await? {
        Ok(run) => {
            let answers = crate::routes::decision_edge::answers_to_json(
                &run.config,
                &run.response,
                &req.inventories,
            );
            let mut thresholds = HashMap::new();
            for question in &run.config.questions {
                thresholds.insert(
                    question.id.clone(),
                    DecisionThreshold {
                        act: question.thresholds.act,
                        review: question.thresholds.review,
                    },
                );
            }
            Ok(Json(DecisionFanOutResponse {
                status: "ok".into(),
                reason: None,
                mode: Some(run.mode),
                answers: Some(answers),
                thresholds: Some(thresholds),
            }))
        }
        Err(quiet) => Ok(Json(DecisionFanOutResponse {
            status: "quiet".into(),
            reason: Some(quiet.reason()),
            mode: None,
            answers: None,
            thresholds: None,
        })),
    }
}

#[derive(Debug, Deserialize)]
pub struct DecisionAlertAckRequest {
    pub org_id: Uuid,
    pub alert_id: Uuid,
    /// The worker's bot principal (ledger/audit provenance); None when
    /// the deploy runs no bot user — the ack still lands (decision-model
    /// provenance rides the decision_answers row + request id).
    pub actor_id: Option<Uuid>,
    pub request_id: String,
}

/// POST /internal/alerts/decision-ack — auto-ack above the alert-triage
/// thresholds (ADR 0010 #4: "auto-ack/ignore only above high thresholds;
/// else leaves the alert untouched"). Idempotent: an already-open-only
/// update replaying on the same alert is a benign no-op.
pub async fn alert_decision_ack(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DecisionAlertAckRequest>,
) -> ApiResult<Json<Value>> {
    guard(&state, &headers)?;
    let acked = org_tx::with_org_tx(&state, req.org_id, req.org_id, |mut ctx| async move {
        let row = core_db::alerting::decision_auto_ack_alert(
            &mut *ctx.tx,
            req.org_id,
            req.alert_id,
            req.actor_id,
        )
        .await?;
        Ok((ctx, row.is_some()))
    })
    .await?;
    tracing::info!(
        org = %req.org_id,
        alert = %req.alert_id,
        acked,
        request_id = %req.request_id,
        "decision auto-ack applied"
    );
    Ok(Json(json!({ "acked": acked })))
}

// --- secret rotation reminders (Wave 19 lane 3) -------------------------------

#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct SecretRotationRequest {
    pub org_id: Uuid,
    /// `secret_record` or `password`.
    pub subject_kind: String,
    pub subject_id: Uuid,
    pub title: String,
    /// The scheduled instant this reminder fired for (RFC 3339).
    pub rotate_at: String,
}

/// POST /api/internal/secrets/rotation — applies ONE claimed rotation
/// slot: the in-app `secret_rotation` notification (to the subject's
/// creator/last writer when present) + the `secret.rotation_due` domain
/// event on the single event stream (the automation/webhook hook).
/// Idempotent per slot by construction: the sweep's claim already
/// flipped `rotation_reminded_at`, so a retried job re-sends only the
/// deliverables, never re-claims. Payloads carry ids/titles only.
pub async fn rotation_notify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SecretRotationRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    require_internal_token(&state, &headers)?;
    // Machine actor: the org itself (same posture as pm_generate).
    org_tx::with_org_tx(&state, req.org_id, req.org_id, |mut ctx| async move {
        let who: Option<Uuid> = if req.subject_kind == "password" {
            core_db::passwords::get_password(&mut *ctx.tx, req.org_id, req.subject_id)
                .await
                .ok()
                .and_then(|e| e.created_by)
        } else {
            core_db::secret_vault::get_record(&mut ctx.tx, req.org_id, req.subject_id)
                .await
                .ok()
                .and_then(|r| r.created_by)
        };
        let kind = core_domain::entities::NotificationKind::SecretRotation;
        let title = match req.subject_kind.as_str() {
            "password" => "Password entry is due for rotation",
            _ => "Secret record is due for rotation",
        };
        if let Some(to) = who {
            core_db::notifications::insert(
                &mut *ctx.tx,
                Uuid::now_v7(),
                req.org_id,
                to,
                kind.as_str(),
                None,
                &format!("{title}: {t}", t = req.title),
                Some(
                    format!(
                        "Scheduled rotation came due {at} — rotate the credential and move its rotate_at forward.",
                        at = req.rotate_at
                    )
                    .as_str(),
                ),
            )
            .await?;
        }
        core_db::outbox::insert(
            &mut ctx.tx,
            Uuid::now_v7(),
            req.org_id,
            types::SECRET_ROTATION_DUE,
            "secret_record",
            Some(req.subject_id.to_string().as_str()),
            &json!({
                "subject_kind": req.subject_kind,
                "subject_id": req.subject_id,
                "title": req.title,
                "rotate_at": req.rotate_at,
            }),
        )
        .await?;
        Ok((ctx, ()))
    })
    .await?;
    Ok(Json(json!({ "reminded": true })))
}

// ---------------------------------------------------------------------------
// Workflow node execution (Wave 43 lane 15, `p43-workflow-executor`)
// ---------------------------------------------------------------------------
//
// The workflow executor runs in the WORKER and walks the document there, but
// every node that touches the domain crosses THIS seam so the write happens
// through the org-scoped service path as the run's AUTHOR — never as a
// system user with more power (spec item B). `actor_user_id` rides
// `with_org_tx`, so RLS and the permission model see the same principal a
// manual run would.
//
// The node id is the REGISTRY id (`ticket.update`, `notification.send`,
// `plugin.action`, …). A node the executor cannot yet apply is refused with a
// typed validation error (a 4xx, which the executor records as a permanent
// step failure) rather than silently skipped — the coverage boundary is
// explicit, and lane 19 (the first real multi-step consumer) grows it.
//
// # The seam enforces the matrix (Wave 56 lane `p56-workflow-seam`)
//
// RLS alone is org-level: it cannot tell a technician from an owner, and it
// knows nothing about board membership. So the seam used to apply ticket and
// notification writes for any request-supplied author, which meant a node the
// author could not run by hand would run through a workflow. The seam now
// resolves the author as a full `Principal` and applies [`node_authority`]
// before dispatch — the same `require_permission` and `authorize_board_op`
// primitives the user routes call. A node with no entry in that mapping is
// refused, so a new arm cannot run unchecked by being forgotten.

#[derive(Debug, serde::Deserialize, utoipa::ToSchema)]
pub struct WorkflowNodeRequest {
    pub org_id: Uuid,
    /// The author the run executes as (spec item B). A call that names nobody
    /// — absent, or the nil uuid — is refused by [`workflow_node`]: a node
    /// that acts for nobody has no principal to check, and an implicit pass
    /// is the hole this field closes. Optional in the wire shape so "nobody"
    /// is expressible and refusable rather than a sentinel the seam guesses
    /// at.
    #[serde(default)]
    pub actor_user_id: Option<Uuid>,
    /// The registry node id, e.g. `ticket.update`.
    pub node_id: String,
    #[serde(default)]
    pub params: Value,
    /// The run context: the triggering event and previous outputs. Load-bearing
    /// since lane 16 — a ticket-writing node with no explicit `ticketId`
    /// resolves the ticket from `context.event.ticket_id` (the envelope that
    /// fired the run).
    #[serde(default)]
    pub context: Value,
}

#[derive(Debug, serde::Serialize, utoipa::ToSchema)]
pub struct WorkflowNodeResponse {
    pub status: String,
    pub output: Value,
}

/// POST /api/internal/workflow/node — executes ONE workflow node org-scoped
/// as the run's author, under that author's own permissions.
///
/// Deliberately NOT registered in the OpenAPI paths list (no `#[utoipa::path]`
/// and no `openapi.rs` entry): internal machine-to-machine endpoints stay out
/// of the SDK pin, exactly as the module note says. The route is live; the
/// spec is not widened by it.
pub async fn workflow_node(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<WorkflowNodeRequest>,
) -> ApiResult<Json<WorkflowNodeResponse>> {
    require_internal_token(&state, &headers)?;
    let org_id = req.org_id;
    let node_id = req.node_id.clone();
    let params = req.params.clone();
    let context = req.context.clone();
    // A nil uuid is "nobody" as much as an absent field is: the run's author
    // is a real user or the node has no principal. Refused BEFORE any
    // transaction exists, with an audit row written by the refusal path.
    let Some(actor) = req.actor_user_id.filter(|id| *id != Uuid::nil()) else {
        let refusal = ApiError::Forbidden(format!(
            "workflow node {node_id:?}: the call names no principal, and a node that acts for nobody is refused"
        ));
        audit_node_refusal(&state, org_id, None, &node_id, &context, &refusal).await;
        return Err(refusal);
    };
    // A clone of the pool so the `ticket.transition` arm can call the shared
    // service (item E), which opens its own transaction.
    let pool = state.pool.clone();
    // The artifact store and the plugin pool are what the `plugin.action` arm
    // needs: the module is read from the store and run in the pool (ADR 0023).
    let store = state.store.clone();
    let plugin_pool = state.plugin_pool.clone();
    // The at-rest key the parent-side egress transport needs (W53-12): it is
    // cloned here, so it rides into the closure beside the handles.
    let secret_key = state.config.secret_key.clone();
    let effect_node = node_id.clone();
    let effect_params = params.clone();
    let effect_context = context.clone();
    let ai_state = state.clone();
    let result = org_tx::with_org_tx(&state, org_id, actor, move |mut ctx| async move {
        let output = execute_workflow_node(
            &mut ctx,
            &ai_state,
            &pool,
            &*store,
            &plugin_pool,
            secret_key,
            org_id,
            &effect_node,
            &effect_params,
            &effect_context,
        )
        .await?;
        Ok((ctx, output))
    })
    .await;
    let output = match result {
        Ok(output) => output,
        Err(error) => {
            // The effect transaction is gone by now, so a denial's record is
            // written on its own connection. Nothing the node tried to write
            // survives; the refusal does.
            audit_node_refusal(&state, org_id, Some(actor), &node_id, &context, &error).await;
            return Err(error);
        }
    };
    Ok(Json(WorkflowNodeResponse {
        status: "applied".to_string(),
        output,
    }))
}

/// What one seam node needs before its effect may run.
///
/// This is a MAPPING onto the one matrix in `core_domain::policy`, never a
/// second matrix: every variant below resolves to a `Permission` the same
/// routes check, through the same primitives (`require_permission`,
/// `authorize_board_op`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeAuthority {
    /// The author's own grant, plus the board operation a direct ticket route
    /// applies on the ticket the node names. `board_op` is `None` for a node
    /// whose subject is not a board-scoped ticket.
    Matrix {
        permission: Permission,
        board_op: Option<BoardOp>,
    },
    /// The org's grant to the AUTOMATION, not to a user. `plugin.action` runs
    /// under the install's granted capabilities (ADR 0023 Decisions 3 and 7):
    /// the install row is the org's consent, and `authorize_invocation`
    /// re-checks it against the live install at execution time, so a revoked
    /// or narrowed install refuses before the module runs. Named explicitly
    /// so this posture is enumerable rather than an implicit pass, and the
    /// author still has to be a real, active member of the org.
    InstallGrant,
}

/// Every node id the seam can apply. Kept beside [`node_authority`] so a unit
/// test can prove the mapping covers the whole surface: an arm with no
/// authority is refused at dispatch, which is the fail-closed direction.
const SEAM_NODE_IDS: [&str; 30] = [
    "ticket.transition",
    "ticket.assign",
    "ticket.setPriority",
    "ticket.update",
    "ticket.comment",
    "ticket.internalNote",
    "ticket.setTags",
    "ticket.moveToBoard",
    "ticket.applySla",
    "ticket.verifyFirstResponse",
    "notification.send",
    "plugin.action",
    "decision.ask",
    "ai.completion",
    "ai.transcription",
    "client.create",
    "contact.create",
    "site.create",
    "email.send",
    "project.create",
    "projectTask.create",
    "projectTask.assign",
    "user.disable",
    "portalUser.disable",
    "apiKey.revokeOwned",
    "user.offboardingInventory",
    "user.reassignOpenWork",
    "secret.revokeOwnedShares",
    "backupVerification.open",
    "backupVerification.record",
];

/// The authority one node requires. `None` means the seam does not know the
/// node, and the caller refuses it — the deny-by-default direction.
///
/// The ticket nodes map onto `tickets:edit` because that is exactly what
/// `PATCH /api/tickets/{id}` and `POST /api/tickets/{id}/comments` demand
/// (`routes/tickets.rs`), and onto `BoardOp::WorkTicket` because both routes
/// then call `authorize_board_op` for the ticket's board. `ticket.transition`
/// also maps onto `WorkTicket` here as the floor; the shared transition
/// service re-derives the EXACT operation (`CloseTicket` for a close-category
/// target) inside its own body, so a close keeps the stricter gate.
///
/// `notification.send` maps onto `admin:edit`: no user route sends an in-app
/// notification on someone else's behalf, and the only org surface that
/// governs notification fan-out is the admin matrix
/// (`PUT /api/notification-org-defaults`). A run that can put arbitrary text
/// in any org member's inbox is an org-wide capability, not a ticket one.
///
/// `plugin.action` takes [`NodeAuthority::InstallGrant`]; see its note.
fn node_authority(node_id: &str) -> Option<NodeAuthority> {
    // The list is the seam's surface, and it is checked first: an id the
    // constant does not name is refused even if a match arm below learned to
    // handle it, so a new arm cannot slip in without being listed here.
    if !SEAM_NODE_IDS.contains(&node_id) {
        return None;
    }
    let tickets_edit = Permission::Matrix {
        module: Module::Tickets,
        action: Action::Edit,
    };
    Some(match node_id {
        "ticket.transition"
        | "ticket.assign"
        | "ticket.setPriority"
        | "ticket.update"
        | "ticket.comment"
        | "ticket.internalNote"
        | "ticket.setTags"
        | "ticket.moveToBoard"
        | "ticket.applySla"
        | "ticket.verifyFirstResponse" => NodeAuthority::Matrix {
            permission: tickets_edit,
            board_op: Some(BoardOp::WorkTicket),
        },
        "client.create" | "contact.create" | "site.create" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Clients,
                action: Action::Create,
            },
            board_op: None,
        },
        "project.create" | "projectTask.create" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Projects,
                action: Action::Create,
            },
            board_op: None,
        },
        "projectTask.assign" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Projects,
                action: Action::Edit,
            },
            board_op: None,
        },
        "user.disable" => NodeAuthority::Matrix {
            permission: Permission::ManageUsers,
            board_op: None,
        },
        "portalUser.disable" => NodeAuthority::Matrix {
            permission: Permission::PortalAdmin,
            board_op: None,
        },
        "apiKey.revokeOwned" => NodeAuthority::Matrix {
            permission: Permission::ManageApiKeys,
            board_op: None,
        },
        "secret.revokeOwnedShares" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Secrets,
                action: Action::Edit,
            },
            board_op: None,
        },
        "user.reassignOpenWork" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Admin,
                action: Action::Edit,
            },
            board_op: None,
        },
        "backupVerification.open" | "backupVerification.record" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Admin,
                action: Action::Edit,
            },
            board_op: None,
        },
        "notification.send" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Admin,
                action: Action::Edit,
            },
            board_op: None,
        },
        "email.send" | "user.offboardingInventory" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Admin,
                action: Action::Edit,
            },
            board_op: None,
        },
        "plugin.action" => NodeAuthority::InstallGrant,
        "decision.ask" | "ai.completion" | "ai.transcription" => NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Admin,
                action: Action::Edit,
            },
            board_op: None,
        },
        _ => return None,
    })
}

/// Applies one node's authority inside the effect transaction, before the
/// dispatch can write anything.
async fn apply_node_authority(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    principal: &Principal,
    authority: NodeAuthority,
    params: &Value,
    context: &Value,
) -> ApiResult<()> {
    match authority {
        NodeAuthority::InstallGrant => Ok(()),
        NodeAuthority::Matrix {
            permission,
            board_op,
        } => {
            require_permission(principal, permission)?;
            if let Some(op) = board_op {
                let ticket = workflow_ticket(conn, org_id, principal, params, context).await?;
                authorize_board_op(conn, principal, ticket.board_id, op).await?;
            }
            Ok(())
        }
    }
}

/// Records a refusal a permission gate produced, on its own connection.
///
/// The effect transaction has already rolled back when this runs, so the row
/// cannot ride it — and a denial that left no trace would be an invisible
/// stop. Only the two authorization variants are recorded here: an
/// unsupported node, a missing ticket or a plugin fault are different
/// answers with their own typed codes, not permission denials.
async fn audit_node_refusal(
    state: &AppState,
    org_id: Uuid,
    actor: Option<Uuid>,
    node_id: &str,
    context: &Value,
    error: &ApiError,
) {
    let reason = match error {
        ApiError::Forbidden(reason) | ApiError::Unauthorized(reason) => reason,
        _ => return,
    };
    let (required, board_scoped) = node_authority(node_id)
        .map(|authority| match authority {
            NodeAuthority::Matrix {
                permission,
                board_op,
            } => (Some(permission.key()), board_op.is_some()),
            NodeAuthority::InstallGrant => (None, false),
        })
        .unwrap_or((None, false));
    let event = AuditEvent {
        id: Uuid::now_v7(),
        org_id,
        // A call that named nobody has no human to attribute the refusal to,
        // so it is the machine seam's own row.
        actor: actor.map_or(Actor::System, Actor::Human),
        action: "workflow.node_denied".into(),
        entity_type: Some("workflow_node".into()),
        entity_id: Some(node_id.to_string()),
        detail: json!({
            "node_id": node_id,
            "run_id": context.get("run_id").cloned().unwrap_or(Value::Null),
            "required": required,
            "board_scoped": board_scoped,
            "reason": reason,
        }),
        ip: None,
        occurred_at: chrono::Utc::now(),
    };
    let mut tx = match state.pool.begin().await {
        Ok(tx) => tx,
        Err(error) => {
            tracing::error!(%error, %node_id, "workflow node refusal audit failed");
            return;
        }
    };
    if let Err(error) = core_db::set_org(&mut tx, org_id).await {
        tracing::error!(%error, %node_id, "workflow node refusal audit failed");
        return;
    }
    if let Err(error) = core_db::audit::insert(&mut *tx, &event).await {
        tracing::error!(%error, %node_id, "workflow node refusal audit failed");
        return;
    }
    if let Err(error) = tx.commit().await {
        tracing::error!(%error, %node_id, "workflow node refusal audit failed");
    }
}

/// Applies one workflow node's operation inside the org-scoped transaction.
/// A node this build cannot apply is refused, never skipped.
#[allow(clippy::too_many_arguments)]
async fn execute_workflow_node(
    ctx: &mut org_tx::OrgTx<'_>,
    state: &AppState,
    pool: &sqlx::PgPool,
    store: &dyn core_store::ObjectStore,
    plugins: &plugin_exec::PoolSlot,
    secret_key: crate::config::SecretKey,
    org_id: Uuid,
    node_id: &str,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    // The run acts as its author. Resolving the principal first means every
    // arm below shares ONE answer, and an author who has left the org, been
    // deactivated, or holds no grants is refused before any arm can write.
    let principal = seam_principal(&mut ctx.tx, org_id, ctx.user_id).await?;
    let Some(authority) = node_authority(node_id) else {
        return Err(ApiError::Validation(format!(
            "unsupported workflow operation {node_id:?}: the executor has no org-scoped path for this node yet"
        )));
    };
    apply_node_authority(&mut ctx.tx, org_id, &principal, authority, params, context).await?;
    let marker = serde_json::json!({ core_domain::automations::VIA_AUTOMATION_KEY: true });
    match node_id {
        "ticket.transition" => {
            // This node CANNOT be a thin wrapper (item E): the legal path
            // carries WIP caps, the checklist gate, board RBAC, the
            // instant-first replay and the audit row. It rides the shared
            // service so the gate a workflow must pass is the gate the
            // ticket surface passes.
            let ticket = workflow_ticket(&mut ctx.tx, org_id, &principal, params, context).await?;
            let status_name = params
                .get("status")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiError::Validation("ticket.transition: status is required".into())
                })?;
            // The registry param is a status NAME; the transition API takes
            // the board's status id, so resolve it against this ticket's board.
            let statuses = core_db::boards::list_statuses(&mut *ctx.tx, ticket.board_id).await?;
            let status_id = statuses
                .iter()
                .find(|s| s.name == status_name)
                .map(|s| s.id)
                .ok_or_else(|| {
                    ApiError::Validation(format!(
                        "ticket.transition: board has no status named {status_name:?}"
                    ))
                })?;
            // The run acts as its AUTHOR: hand the shared service the same
            // principal this seam checked, so it re-derives permission and
            // board RBAC exactly as a session request would — including the
            // EXACT transition operation, which knows a close from a move.
            crate::services::tickets::transition_status_with_pool(
                pool,
                &principal,
                ticket.id,
                crate::routes::tickets::ChangeStatusRequest {
                    status_id,
                    instant: Default::default(),
                },
            )
            .await?;
            Ok(json!({ "ticketId": ticket.id, "status": status_name }))
        }
        "ticket.assign" => {
            let ticket = workflow_ticket(&mut ctx.tx, org_id, &principal, params, context).await?;
            let assignee = params
                .get("userId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            if let Some(user_id) = assignee {
                // An unknown or inactive target is a typed refusal, not a
                // silent no-op — the ledger shows why the step failed.
                match core_db::users::get_user(&mut *ctx.tx, org_id, user_id).await {
                    Ok(u) if u.is_active => {}
                    _ => {
                        return Err(ApiError::Validation(
                            "ticket.assign: the target user is unknown or inactive".into(),
                        ))
                    }
                }
            }
            core_db::tickets::update_ticket(
                &mut *ctx.tx,
                org_id,
                ticket.id,
                core_db::tickets::TicketPatch {
                    title: None,
                    body: None,
                    priority: None,
                    assignee_id: Some(assignee),
                    client_id: None,
                    site_id: None,
                    contact_id: None,
                    due_at: None,
                    type_id: None,
                    category_id: None,
                },
            )
            .await?;
            let mut payload = serde_json::to_value(core_domain::events::TicketAssigned {
                ticket_id: ticket.id,
                board_id: ticket.board_id,
                assignee_id: assignee,
                assigned_by: None,
            })
            .unwrap_or_default();
            payload["via_automation"] = marker["via_automation"].clone();
            ctx.emit(
                types::TICKET_ASSIGNED,
                "ticket",
                Some(ticket.id.to_string().as_str()),
                &payload,
            )
            .await?;
            Ok(json!({ "ticketId": ticket.id, "assigneeId": assignee }))
        }
        "ticket.setPriority" => {
            let ticket = workflow_ticket(&mut ctx.tx, org_id, &principal, params, context).await?;
            let priority = params
                .get("priority")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiError::Validation("ticket.setPriority: priority is required".into())
                })?;
            let priority = core_db::tickets::parse_priority_or_err(priority)
                .await
                .map_err(|_| ApiError::Validation("ticket.setPriority: unknown priority".into()))?;
            core_db::tickets::update_ticket(
                &mut *ctx.tx,
                org_id,
                ticket.id,
                core_db::tickets::TicketPatch {
                    title: None,
                    body: None,
                    priority: Some(priority),
                    assignee_id: None,
                    client_id: None,
                    site_id: None,
                    contact_id: None,
                    due_at: None,
                    type_id: None,
                    category_id: None,
                },
            )
            .await?;
            let mut payload = marker.clone();
            payload["ticket_id"] = json!(ticket.id);
            ctx.emit(
                types::TICKET_UPDATED,
                "ticket",
                Some(ticket.id.to_string().as_str()),
                &payload,
            )
            .await?;
            Ok(json!({ "ticketId": ticket.id, "priority": priority.as_str() }))
        }
        "ticket.update" => {
            let ticket = workflow_ticket(&mut ctx.tx, org_id, &principal, params, context).await?;
            let fields = params.get("fields").and_then(Value::as_object);
            let field = |key: &str| fields.and_then(|f| f.get(key));
            let title = field("title").and_then(Value::as_str);
            let body = field("body").and_then(Value::as_str);
            let priority =
                match field("priority").and_then(Value::as_str) {
                    Some(p) => Some(core_db::tickets::parse_priority_or_err(p).await.map_err(
                        |_| ApiError::Validation("ticket.update: unknown priority".into()),
                    )?),
                    None => None,
                };
            let tri_uuid = |key: &str| -> ApiResult<Option<Option<Uuid>>> {
                match field(key) {
                    None => Ok(None),
                    Some(Value::Null) => Ok(Some(None)),
                    Some(Value::String(raw)) => {
                        Uuid::parse_str(raw).map(|id| Some(Some(id))).map_err(|_| {
                            ApiError::Validation(format!("ticket.update: {key} is not a UUID"))
                        })
                    }
                    Some(_) => Err(ApiError::Validation(format!(
                        "ticket.update: {key} must be a UUID or null"
                    ))),
                }
            };
            let pick = |a: Option<Option<Uuid>>, b: Option<Option<Uuid>>| {
                if a.is_some() {
                    a
                } else {
                    b
                }
            };
            let type_id = pick(tri_uuid("typeId")?, tri_uuid("type_id")?);
            let category_id = pick(tri_uuid("categoryId")?, tri_uuid("category_id")?);
            let assignee_id = pick(tri_uuid("assigneeId")?, tri_uuid("assignee_id")?);
            let client_id = pick(tri_uuid("clientId")?, tri_uuid("client_id")?);
            let site_id = pick(tri_uuid("siteId")?, tri_uuid("site_id")?);
            let contact_id = pick(tri_uuid("contactId")?, tri_uuid("contact_id")?);
            let due_at = match field("dueAt").or_else(|| field("due_at")) {
                None => None,
                Some(Value::Null) => Some(None),
                Some(Value::String(raw)) => Some(Some(
                    chrono::DateTime::parse_from_rfc3339(raw)
                        .map_err(|_| {
                            ApiError::Validation("ticket.update: dueAt is not RFC 3339".into())
                        })?
                        .with_timezone(&chrono::Utc),
                )),
                Some(_) => {
                    return Err(ApiError::Validation(
                        "ticket.update: dueAt must be an RFC 3339 string or null".into(),
                    ))
                }
            };
            if let Some(Some(node_id)) = type_id {
                let node = core_db::taxonomy::get_node(
                    &mut ctx.tx,
                    org_id,
                    core_db::taxonomy::TaxonomyTable::Type,
                    node_id,
                )
                .await
                .map_err(|_| ApiError::Validation("ticket.update: unknown typeId".into()))?;
                if node.is_retired {
                    return Err(ApiError::Validation(
                        "ticket.update: typeId refers to a retired taxonomy node".into(),
                    ));
                }
            }
            if let Some(Some(node_id)) = category_id {
                let node = core_db::taxonomy::get_node(
                    &mut ctx.tx,
                    org_id,
                    core_db::taxonomy::TaxonomyTable::Category,
                    node_id,
                )
                .await
                .map_err(|_| ApiError::Validation("ticket.update: unknown categoryId".into()))?;
                if node.is_retired {
                    return Err(ApiError::Validation(
                        "ticket.update: categoryId refers to a retired taxonomy node".into(),
                    ));
                }
            }
            if let Some(Some(user_id)) = assignee_id {
                match core_db::users::get_user(&mut *ctx.tx, org_id, user_id).await {
                    Ok(u) if u.is_active => {}
                    _ => {
                        return Err(ApiError::Validation(
                            "ticket.update: the assignee is unknown or inactive".into(),
                        ))
                    }
                }
            }
            if let Some(Some(client_id)) = client_id {
                crate::routes::clients::require_client_visible(
                    &mut ctx.tx,
                    org_id,
                    client_id,
                    &principal,
                )
                .await?;
            }
            if let Some(Some(site_id)) = site_id {
                core_db::clients::get_site(&mut *ctx.tx, org_id, site_id)
                    .await
                    .map_err(|_| ApiError::Validation("ticket.update: unknown siteId".into()))?;
            }
            if let Some(Some(contact_id)) = contact_id {
                core_db::clients::get_contact(&mut *ctx.tx, org_id, contact_id)
                    .await
                    .map_err(|_| ApiError::Validation("ticket.update: unknown contactId".into()))?;
            }
            let changed = [
                title.is_some().then_some("title"),
                body.is_some().then_some("body"),
                priority.is_some().then_some("priority"),
                type_id.is_some().then_some("type_id"),
                category_id.is_some().then_some("category_id"),
                assignee_id.is_some().then_some("assignee_id"),
                client_id.is_some().then_some("client_id"),
                site_id.is_some().then_some("site_id"),
                contact_id.is_some().then_some("contact_id"),
                due_at.is_some().then_some("due_at"),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
            if changed.is_empty() {
                return Err(ApiError::Validation(
                    "ticket.update: fields must carry at least one supported field".into(),
                ));
            }
            let previous_assignee = ticket.assignee_id;
            let next_assignee = match assignee_id {
                Some(value) => value,
                None => previous_assignee,
            };
            core_db::tickets::update_ticket(
                &mut *ctx.tx,
                org_id,
                ticket.id,
                core_db::tickets::TicketPatch {
                    title,
                    body: body.map(Some),
                    priority,
                    assignee_id,
                    client_id,
                    site_id,
                    contact_id,
                    due_at,
                    type_id,
                    category_id,
                },
            )
            .await?;
            if previous_assignee != next_assignee {
                let mut assigned = serde_json::to_value(core_domain::events::TicketAssigned {
                    ticket_id: ticket.id,
                    board_id: ticket.board_id,
                    assignee_id: next_assignee,
                    assigned_by: Some(principal.user.id),
                })
                .unwrap_or_default();
                assigned["via_automation"] = marker["via_automation"].clone();
                ctx.emit(
                    types::TICKET_ASSIGNED,
                    "ticket",
                    Some(ticket.id.to_string().as_str()),
                    &assigned,
                )
                .await?;
            }
            let mut payload = marker.clone();
            payload["ticket_id"] = json!(ticket.id);
            payload["board_id"] = json!(ticket.board_id);
            payload["changed"] = json!(changed);
            ctx.emit(
                types::TICKET_UPDATED,
                "ticket",
                Some(ticket.id.to_string().as_str()),
                &payload,
            )
            .await?;
            core_db::audit::insert(
                &mut *ctx.tx,
                &core_domain::entities::AuditEvent {
                    id: Uuid::now_v7(),
                    org_id,
                    actor: core_domain::entities::Actor::Human(principal.user.id),
                    action: "ticket.updated".into(),
                    entity_type: Some("ticket".into()),
                    entity_id: Some(ticket.id.to_string()),
                    detail: json!({ "changed": changed, "via_workflow": true }),
                    ip: None,
                    occurred_at: chrono::Utc::now(),
                },
            )
            .await?;
            Ok(json!({ "ticketId": ticket.id, "changed": changed }))
        }
        "ticket.comment" | "ticket.internalNote" => {
            let ticket = workflow_ticket(&mut ctx.tx, org_id, &principal, params, context).await?;
            let body = params
                .get("body")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::Validation("ticket comment: body is required".into()))?;
            let kind = if node_id == "ticket.internalNote" {
                core_domain::status::NoteKind::Internal
            } else {
                core_domain::status::NoteKind::ClientVisible
            };
            let comment = core_db::tickets::insert_comment(
                &mut *ctx.tx,
                core_db::tickets::NewTicketComment {
                    id: Uuid::now_v7(),
                    org_id,
                    ticket_id: ticket.id,
                    author_id: None,
                    kind,
                    body: body.trim(),
                    workflow_meta: None,
                },
            )
            .await?;
            let mut payload = serde_json::to_value(core_domain::events::TicketCommentAdded {
                comment: comment.clone(),
                mentioned_user_ids: vec![],
            })
            .unwrap_or_default();
            payload["via_automation"] = marker["via_automation"].clone();
            ctx.emit(
                types::TICKET_COMMENT_ADDED,
                "ticket_comment",
                Some(comment.id.to_string().as_str()),
                &payload,
            )
            .await?;
            Ok(json!({ "ticketId": ticket.id, "commentId": comment.id }))
        }
        "notification.send" => {
            let ticket_id = params
                .get("ticketId")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            let kind = params
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("ticket_update");
            let title = params.get("title").and_then(Value::as_str).ok_or_else(|| {
                ApiError::Validation("notification.send: title is required".into())
            })?;
            let body = params.get("body").and_then(Value::as_str);
            let user_ids: Vec<Uuid> = params
                .get("userIds")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .filter_map(|s| Uuid::parse_str(s).ok())
                        .collect()
                })
                .unwrap_or_default();
            if user_ids.is_empty() {
                return Err(ApiError::Validation(
                    "notification.send: userIds must name at least one user".into(),
                ));
            }
            let mut sent = 0_i64;
            let mut suppressed = 0_i64;
            for user_id in &user_ids {
                let pref = core_db::notifications::effective_preference(
                    &mut *ctx.tx,
                    org_id,
                    *user_id,
                    kind,
                )
                .await?;
                if !pref.in_app {
                    suppressed += 1;
                    continue;
                }
                let notification = core_db::notifications::insert(
                    &mut *ctx.tx,
                    Uuid::now_v7(),
                    org_id,
                    *user_id,
                    kind,
                    ticket_id,
                    title.trim(),
                    body,
                )
                .await?;
                let mut payload = serde_json::to_value(core_domain::events::NotificationCreated {
                    user_id: *user_id,
                    kind: kind.to_string(),
                    ticket_id,
                    title: notification.title.clone(),
                })
                .unwrap_or_default();
                payload["via_automation"] = marker["via_automation"].clone();
                ctx.emit(
                    types::NOTIFICATION_CREATED,
                    "notification",
                    Some(notification.id.to_string().as_str()),
                    &payload,
                )
                .await?;
                sent += 1;
            }
            Ok(json!({ "sent": sent, "suppressed": suppressed }))
        }
        "plugin.action" => {
            let ticket = workflow_ticket(&mut ctx.tx, org_id, &principal, params, context).await?;
            let entry_key = params
                .get("entryKey")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ApiError::Validation("plugin.action: entryKey is required".into())
                })?;
            let node_params = params.get("params").cloned().unwrap_or(json!({}));
            // The invocation path owns every gate: the registry row, the
            // install, the pinned manifest, `authorize_invocation`, the module
            // and the audit row (ADR 0023 Decisions 3 and 7). This arm names
            // the entry and the ticket; it decides no authority.
            let mut egress = crate::plugin_http::ParentEgress::new(secret_key.clone());
            let outcome = plugin_exec::invoke_surface_with(
                &mut ctx.tx,
                pool,
                store,
                plugins,
                &mut egress,
                &plugin_exec::SurfaceCall {
                    org_id,
                    entry_key,
                    surface: SurfaceKind::Action,
                    params: &node_params,
                    ticket_id: Some(ticket.id),
                },
            )
            .await?;
            // A FAULT fails the node; a refusal is a typed skip. The engine's
            // own classification does the rest: 5xx is transient
            // (`core_domain::retry::classify_http`), so the step fails with
            // `node_unreachable` and the run stops `Failed`, which is the
            // retryable state `retry_run` accepts. A skip here would let the
            // run continue past a node whose effect never happened.
            if outcome.is_fault() {
                return Err(plugin_fault(&outcome));
            }
            // A refused attempt is a typed skip, exactly as this arm behaved
            // before the executor existed — and now it is audited rather than
            // silently dropped. The reason is the static code the audit row
            // carries.
            let Some(comment) = outcome.comment else {
                return Ok(json!({
                    "entryKey": entry_key,
                    "skipped": true,
                    "reason": outcome.skip_reason(),
                }));
            };
            let mut payload = serde_json::to_value(core_domain::events::TicketCommentAdded {
                comment: comment.clone(),
                mentioned_user_ids: vec![],
            })
            .unwrap_or_default();
            payload["via_automation"] = marker["via_automation"].clone();
            payload["plugin_action"] = json!(entry_key);
            ctx.emit(
                types::TICKET_COMMENT_ADDED,
                "ticket_comment",
                Some(comment.id.to_string().as_str()),
                &payload,
            )
            .await?;
            Ok(json!({ "entryKey": entry_key, "commentId": comment.id }))
        }
        "decision.ask" => ai_decision_ask(state, ctx, org_id, params, context).await,
        "ai.completion" => ai_completion(state, ctx, org_id, params, context).await,
        "ai.transcription" => ai_transcription(state, ctx, store, org_id, params, context).await,
        other => {
            if let Some(declared) = core_domain::node_registry::get(other) {
                if let core_domain::node_registry::ExecutorPath::DomainWrapper(op) =
                    declared.executor
                {
                    return crate::services::workflow_actions::execute(
                        ctx, state, org_id, &principal, op, params, context,
                    )
                    .await;
                }
            }
            Err(ApiError::Validation(format!(
                "unsupported workflow operation {other:?}: the executor has no org-scoped path for this node yet"
            )))
        }
    }
}

/// Typed refusal for a decision/AI edge that went quiet or was refused.
fn ai_quiet_refusal(
    surface: &str,
    quiet: &crate::routes::decision_edge::DecisionQuiet,
) -> ApiError {
    use crate::routes::decision_edge::DecisionQuiet;
    let (reason, message) = match quiet {
        DecisionQuiet::FeaturesDisabled => (
            "ai_features_disabled",
            "AI features are switched off for this organization".to_string(),
        ),
        DecisionQuiet::Unconfigured => (
            "ai_decision_unconfigured",
            format!("the '{surface}' decision surface is not configured or enabled"),
        ),
        DecisionQuiet::NotGranted => (
            "ai_surface_not_granted",
            format!("no admin grant covers this run's owner on '{surface}'"),
        ),
        DecisionQuiet::Admission(r) => (ai_static_reason(r), quiet.reason()),
        DecisionQuiet::StateBudgetExceeded { .. } => (
            "ai_state_budget_exceeded",
            "the composed decision state exceeded the budget".to_string(),
        ),
        DecisionQuiet::ProviderDown(_) => (
            "ai_decision_provider_down",
            "the decision provider failed or was unreachable".to_string(),
        ),
        DecisionQuiet::ConfigRefused(r, detail) => (ai_static_reason(r), detail.clone()),
    };
    ApiError::AiCallRefused {
        reason,
        message,
        surface: surface.to_string(),
    }
}

fn ai_static_reason(reason: &str) -> &'static str {
    match reason {
        "ai_features_disabled" => "ai_features_disabled",
        "ai_surface_disabled" => "ai_surface_disabled",
        "ai_surface_not_granted" => "ai_surface_not_granted",
        "ai_surface_internal" => "ai_surface_internal",
        "ai_model_not_allowed" => "ai_model_not_allowed",
        "ai_model_not_capable" => "ai_model_not_capable",
        "ai_no_models_configured" => "ai_no_models_configured",
        "ai_hard_cap_reached" => "ai_hard_cap_reached",
        "ai_no_credential" => "ai_no_credential",
        "ai_decision_unconfigured" => "ai_decision_unconfigured",
        "ai_state_budget_exceeded" => "ai_state_budget_exceeded",
        "ai_decision_provider_down" => "ai_decision_provider_down",
        "state_budget_exceeded" => "ai_state_budget_exceeded",
        "invalid_config" | "invalid_thresholds" | "empty_question_set" => {
            "ai_decision_config_refused"
        }
        _ => "ai_admission_refused",
    }
}

/// The owning run's id from the worker context. Required to tie durable AI
/// results to the run-retention cleanup via the `workflow_ai_results` FK.
fn ai_run_id(context: &Value) -> ApiResult<Uuid> {
    context
        .get("run_id")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| ApiError::Validation("workflow AI node requires context.run_id".into()))
}

fn ai_request_id(context: &Value, suffix: &str) -> String {
    // The worker's queue job id is stable across a replay of the same job;
    // fall back to the run id for callers that only carry a run context.
    let scope = context
        .get("call_scope")
        .and_then(Value::as_str)
        .or_else(|| context.get("run_id").and_then(Value::as_str))
        .unwrap_or("unknown");
    let node_key = context
        .get("node_key")
        .or_else(|| context.get("node_id"))
        .and_then(Value::as_str)
        .unwrap_or(suffix);
    format!("workflow:{scope}:{node_key}")
}

/// The user-facing decision surfaces a workflow node may name. The enum in
/// the catalogue is the author-time half; this list is the runtime half so a
/// hand-edited document can never reach an internal surface through this arm.
const WORKFLOW_DECISION_SURFACES: [&str; 6] = [
    "decision_ticket_triage",
    "decision_alert_triage",
    "decision_dispatch",
    "decision_billing_audit",
    "decision_contract_scope",
    "decision_record_dedupe",
];

fn decision_verdicts(run: &crate::routes::decision_edge::DecisionRun) -> Value {
    use core_decision::provider::Answer;
    let mut out = serde_json::Map::new();
    for question in &run.config.questions {
        let Some(answer) = run
            .response
            .answers
            .iter()
            .find(|a| a.id() == question.id.as_str())
        else {
            continue;
        };
        let value = match answer {
            Answer::Choice { confidence, .. } => *confidence,
            Answer::Score { level, .. } => *level as f64,
            Answer::Noul { probability, .. } => *probability,
        };
        let verdict = if value >= question.thresholds.act {
            "act"
        } else if value >= question.thresholds.review {
            "review"
        } else {
            "ignore"
        };
        out.insert(
            question.id.clone(),
            json!({
                "verdict": verdict,
                "confidence": value,
                "thresholdAct": question.thresholds.act,
                "thresholdReview": question.thresholds.review,
            }),
        );
    }
    Value::Object(out)
}

async fn ai_decision_ask(
    state: &AppState,
    ctx: &mut org_tx::OrgTx<'_>,
    org_id: Uuid,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let surface = params
        .get("surface")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::Validation("decision.ask: surface is required".into()))?;
    if !WORKFLOW_DECISION_SURFACES.contains(&surface) {
        return Err(ApiError::AiCallRefused {
            reason: "ai_surface_internal",
            message: format!(
                "decision.ask may only name a user-facing decision surface; '{surface}' is not one"
            ),
            surface: surface.to_string(),
        });
    }
    let entity_type = params
        .get("subject")
        .and_then(|s| s.get("entityType"))
        .and_then(Value::as_str)
        .or_else(|| context.get("subject_kind").and_then(Value::as_str))
        .unwrap_or("ticket");
    let entity_id = params
        .get("subject")
        .and_then(|s| s.get("entityId"))
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .or_else(|| {
            context
                .get("subject_id")
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
        });
    let composed_state = params
        .get("context")
        .cloned()
        .filter(|v| !v.is_null())
        .unwrap_or_else(|| {
            json!({
                "event": context.get("event").cloned().unwrap_or(Value::Null),
                "subject": context.get("subject").cloned().unwrap_or(Value::Null),
                "inputs": context.get("inputs").cloned().unwrap_or_else(|| json!({})),
            })
        });
    let request_id = ai_request_id(context, "decision.ask");
    let run_id = ai_run_id(context)?;
    core_db::ai_policy::lock_workflow_ai_request(&mut ctx.tx, org_id, &request_id).await?;
    if let Some(cached) =
        core_db::ai_policy::workflow_ai_result(&mut ctx.tx, org_id, &request_id).await?
    {
        return Ok(cached);
    }
    let inventories = crate::routes::decision_config::org_inventories(&mut ctx.tx, org_id).await;
    let run = crate::routes::decision_edge::decide(
        state,
        crate::routes::decision_edge::DecisionAsk {
            org_id,
            user_id: ctx.user_id,
            surface_key: surface,
            entity_type,
            entity_id,
            state: composed_state,
            request_id: request_id.clone(),
            inventories: inventories.clone(),
        },
    )
    .await?;
    let run = match run {
        Ok(run) => run,
        Err(quiet) => return Err(ai_quiet_refusal(surface, &quiet)),
    };
    let answers =
        crate::routes::decision_edge::answers_to_json(&run.config, &run.response, &inventories);
    let verdicts = decision_verdicts(&run);
    let question_ids: Vec<String> = run.config.questions.iter().map(|q| q.id.clone()).collect();
    let ai_meta = json!({
        "nodeType": "decision.ask",
        "surface": surface,
        "provider": run.provider,
        "model": run.model,
        "mode": run.mode,
        "promptTokens": run.response.usage.prompt_tokens,
        "completionTokens": run.response.usage.completion_tokens,
        "costWeight": 1,
        "requestId": request_id,
        "answers": answers,
        "verdicts": verdicts,
    });
    let output = json!({
        "answers": answers,
        "questionIds": question_ids,
        "verdicts": verdicts,
        "cost": 1,
        "available": true,
        "ai": ai_meta,
    });
    core_db::ai_policy::store_workflow_ai_result(
        &mut ctx.tx,
        org_id,
        run_id,
        &request_id,
        "decision.ask",
        &output,
    )
    .await?;
    Ok(output)
}

fn ai_completion_messages(params: &Value) -> Vec<crate::routes::chat_runner::LoopMessage> {
    use crate::routes::chat_runner::LoopMessage;
    let mut messages = vec![LoopMessage {
        role: "system".into(),
        content: "You are a workflow action in Marula. Follow the user's instruction exactly and return only the requested text.".into(),
        tool_calls: None,
        tool_call_id: None,
    }];
    if let Some(context) = params.get("context").filter(|v| !v.is_null()) {
        messages.push(LoopMessage {
            role: "user".into(),
            content: format!(
                "Context (JSON):\n{}\n\nInstruction:\n{}",
                serde_json::to_string(context).unwrap_or_else(|_| "{}".into()),
                params.get("prompt").and_then(Value::as_str).unwrap_or("")
            ),
            tool_calls: None,
            tool_call_id: None,
        });
    } else {
        messages.push(LoopMessage {
            role: "user".into(),
            content: params
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            tool_calls: None,
            tool_call_id: None,
        });
    }
    messages
}

async fn ai_completion(
    state: &AppState,
    ctx: &mut org_tx::OrgTx<'_>,
    org_id: Uuid,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let surface = params
        .get("surface")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("general_chat")
        .to_string();
    let prompt = params
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::Validation("ai.completion: prompt is required".into()))?;
    let mut prompt_params = params.clone();
    prompt_params["prompt"] = json!(prompt);
    let request_id = ai_request_id(context, "ai.completion");
    let run_id = ai_run_id(context)?;
    core_db::ai_policy::lock_workflow_ai_request(&mut ctx.tx, org_id, &request_id).await?;
    if let Some(cached) =
        core_db::ai_policy::workflow_ai_result(&mut ctx.tx, org_id, &request_id).await?
    {
        return Ok(cached);
    }
    let call = crate::routes::ai_policy::authorize_surface_call(
        state,
        &mut ctx.tx,
        crate::routes::ai_policy::AiAdmissionAsk {
            org_id,
            user_id: ctx.user_id,
            surface_key: &surface,
            provider_ask: None,
            model_ask: None,
            required_capabilities: &[crate::routes::ai_policy::AiEdge::Completion],
            internal_core_call: false,
        },
    )
    .await?;
    let transport = crate::routes::chat_runner::resolve_transport(org_id, &call);
    let request = crate::routes::chat_runner::ModelCallRequest {
        model: Some(call.model.clone()),
        messages: ai_completion_messages(&prompt_params),
        tools: Vec::new(),
        response_format: None,
    };
    let turn = transport
        .call(&request)
        .await
        .map_err(|error| ApiError::AiCallRefused {
            reason: "ai_provider_error",
            message: error.to_string(),
            surface: surface.clone(),
        })?;
    crate::routes::ai_policy::record_workflow_usage(
        &mut ctx.tx,
        org_id,
        ctx.user_id,
        &call,
        &surface,
        turn.prompt_tokens as i32,
        turn.completion_tokens as i32,
        &request_id,
    )
    .await?;
    let ai_meta = json!({
        "nodeType": "ai.completion",
        "surface": surface,
        "provider": call.provider,
        "model": call.model,
        "promptTokens": turn.prompt_tokens,
        "completionTokens": turn.completion_tokens,
        "costWeight": call.cost_weight,
        "requestId": request_id,
        "available": true,
    });
    let output = json!({
        "text": turn.content,
        "finishReason": "stop",
        "cost": call.cost_weight,
        "provider": call.provider,
        "model": call.model,
        "supportedSurface": surface,
        "available": true,
        "ai": ai_meta,
    });
    core_db::ai_policy::store_workflow_ai_result(
        &mut ctx.tx,
        org_id,
        run_id,
        &request_id,
        "ai.completion",
        &output,
    )
    .await?;
    Ok(output)
}

async fn ai_transcription(
    state: &AppState,
    ctx: &mut org_tx::OrgTx<'_>,
    store: &dyn core_store::ObjectStore,
    org_id: Uuid,
    params: &Value,
    context: &Value,
) -> ApiResult<Value> {
    let attachment_id = params
        .get("attachmentId")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(|| ApiError::Validation("ai.transcription: attachmentId is required".into()))?;
    let principal = seam_principal(&mut ctx.tx, org_id, ctx.user_id).await?;
    // Match the direct transcription route's tickets:view matrix permission
    // before reading the attachment.
    require_permission(
        &principal,
        crate::routes::attachments::tickets(Action::View),
    )?;
    let attachment = core_db::attachments::get(&mut *ctx.tx, org_id, attachment_id).await?;
    if let Some(ticket_id) = attachment.ticket_id {
        let ticket = core_db::tickets::get_ticket(&mut *ctx.tx, org_id, ticket_id).await?;
        crate::routes::board_access::authorize_board_op(
            &mut ctx.tx,
            &principal,
            ticket.board_id,
            core_domain::policy::BoardOp::View,
        )
        .await?;
    } else if !principal.is_owner_or_admin() && attachment.email_message_id.is_none() {
        return Err(ApiError::Forbidden(
            "ai.transcription requires owner or admin for an unowned attachment".into(),
        ));
    }
    if !crate::routes::transcription::is_transcribable(&attachment.content_type) {
        return Err(ApiError::Validation(format!(
            "attachment is not transcribable audio ({})",
            attachment.content_type
        )));
    }
    let request_id = ai_request_id(context, "ai.transcription");
    let run_id = ai_run_id(context)?;
    core_db::ai_policy::lock_workflow_ai_request(&mut ctx.tx, org_id, &request_id).await?;
    if let Some(cached) =
        core_db::ai_policy::workflow_ai_result(&mut ctx.tx, org_id, &request_id).await?
    {
        return Ok(cached);
    }
    let call = crate::routes::ai_policy::authorize_surface_call(
        state,
        &mut ctx.tx,
        crate::routes::ai_policy::AiAdmissionAsk {
            org_id,
            user_id: ctx.user_id,
            surface_key: "transcription",
            provider_ask: None,
            model_ask: None,
            required_capabilities: &[crate::routes::ai_policy::AiEdge::Completion],
            internal_core_call: false,
        },
    )
    .await?;
    let obj = store
        .get(&attachment.storage_key)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    let owned_bytes =
        axum::body::to_bytes(axum::body::Body::from_stream(obj.stream), 25 * 1024 * 1024)
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!(e.to_string())))?;
    let bytes = owned_bytes.to_vec();
    let transcript = crate::routes::transcription::call_transcription_provider(
        &call.provider,
        &call.model,
        &String::from_utf8_lossy(&call.plaintext_secret),
        &attachment.content_type,
        &bytes,
    )
    .await?;
    let metered = crate::routes::transcription::metered_tokens(
        transcript.usage,
        transcript.duration,
        bytes.len(),
        &transcript.text,
    );
    crate::routes::ai_policy::record_workflow_usage(
        &mut ctx.tx,
        org_id,
        ctx.user_id,
        &call,
        "transcription",
        metered.prompt,
        metered.completion,
        &request_id,
    )
    .await?;
    let ai_meta = json!({
        "nodeType": "ai.transcription",
        "surface": "transcription",
        "provider": call.provider,
        "model": call.model,
        "promptTokens": metered.prompt,
        "completionTokens": metered.completion,
        "costWeight": call.cost_weight,
        "requestId": request_id,
        "available": true,
    });
    let output = json!({
        "text": transcript.text,
        "durationSeconds": transcript.duration,
        "language": params.get("language").cloned().unwrap_or(Value::Null),
        "cost": call.cost_weight,
        "provider": call.provider,
        "model": call.model,
        "available": true,
        "ai": ai_meta,
    });
    core_db::ai_policy::store_workflow_ai_result(
        &mut ctx.tx,
        org_id,
        run_id,
        &request_id,
        "ai.transcription",
        &output,
    )
    .await?;
    Ok(output)
}

/// Resolves the ticket a node acts on. An explicit `params.ticketId` wins;
/// otherwise the ticket is read from the run's triggering envelope
/// (`context.event.ticket_id`, or a top-level `context.ticket_id`), so a
/// ticket-writing node in a rule-triggered workflow acts on the ticket that
/// fired the run without the author hand-copying an id. A run with neither is
/// refused (the node genuinely names no ticket).
async fn workflow_ticket(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    principal: &Principal,
    params: &Value,
    context: &Value,
) -> ApiResult<core_domain::entities::Ticket> {
    let ticket_id = params
        .get("ticketId")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .or_else(|| trigger_ticket_id(context))
        .ok_or_else(|| {
            ApiError::Validation(
                "node names no ticketId and the triggering event carried no ticket".into(),
            )
        })?;
    let ticket = core_db::tickets::get_ticket(&mut *conn, org_id, ticket_id)
        .await
        .map_err(|_| ApiError::NotFound)?;
    crate::routes::tickets::require_ticket_visible(&mut *conn, org_id, &ticket, principal).await?;
    Ok(ticket)
}

/// Materialises a machine seam's acting principal.
///
/// Both seams that run as a named user — the workflow node endpoint and the
/// automation effects endpoint — open their write transaction with that user id,
/// but the permission matrix and board RBAC need a full `Principal` (user, roles
/// and permissions), the same shape a session builds. Reusing it means a batch
/// authored by a technician refuses on the matrix exactly as their own session
/// would.
///
/// The roles come from the same union read the session uses
/// (`users::effective_roles_for_user`), so a principal whose authority comes
/// from a directory group is evaluated identically to that person clicking the
/// same button.
async fn seam_principal(
    conn: &mut sqlx::PgConnection,
    org_id: Uuid,
    actor: Uuid,
) -> ApiResult<core_domain::entities::Principal> {
    let user = core_db::users::get_user(&mut *conn, org_id, actor)
        .await
        .map_err(|_| ApiError::Unauthorized("the acting principal is not a valid user".into()))?;
    if !user.is_active {
        return Err(ApiError::Forbidden(
            "the acting principal is no longer active".into(),
        ));
    }
    let roles = core_db::users::effective_roles_for_user(&mut *conn, actor, org_id).await?;
    Ok(crate::auth::middleware::principal_for(user, roles))
}

/// The ticket id from the run context: `event.ticket_id` (the triggering
/// envelope's payload, as the executor sends it), then a top-level
/// `ticket_id`. `subject.ticket_id` covers an envelope that nests the ticket.
fn trigger_ticket_id(context: &Value) -> Option<Uuid> {
    if context.get("subject_kind").and_then(Value::as_str) == Some("ticket") {
        if let Some(id) = context
            .get("subject_id")
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
        {
            return Some(id);
        }
    }
    ["event.ticket_id", "ticket_id", "event.subject.ticket_id"]
        .iter()
        .find_map(|path| {
            path.split('.')
                .try_fold(context, |cur, key| cur.get(key))
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok())
        })
}

#[cfg(test)]
mod workflow_ticket_tests {
    use super::trigger_ticket_id;
    use serde_json::json;

    #[test]
    fn resolves_the_triggering_ticket_from_the_run_context() {
        let id = "00000000-0000-0000-0000-000000000001";
        // The executor sends the triggering envelope's payload as `event`.
        assert_eq!(
            trigger_ticket_id(&json!({ "event": { "ticket_id": id }, "run_id": null })),
            uuid::Uuid::parse_str(id).ok()
        );
        // A top-level ticket_id and a nested subject are also honoured.
        assert_eq!(
            trigger_ticket_id(&json!({ "ticket_id": id })),
            uuid::Uuid::parse_str(id).ok()
        );
        assert_eq!(
            trigger_ticket_id(&json!({ "event": { "subject": { "ticket_id": id } } })),
            uuid::Uuid::parse_str(id).ok()
        );
        // A resumed run after a human-task wake has no event; its persisted
        // ticket subject still names the ticket the node acts on.
        assert_eq!(
            trigger_ticket_id(&json!({
                "subject_kind": "ticket",
                "subject_id": id,
                "event": null
            })),
            uuid::Uuid::parse_str(id).ok()
        );
    }

    #[test]
    fn no_ticket_in_context_is_none_not_an_error() {
        assert!(trigger_ticket_id(&json!({ "event": { "board_id": "x" } })).is_none());
        assert!(trigger_ticket_id(&json!({})).is_none());
        // A malformed id is not silently accepted.
        assert!(trigger_ticket_id(&json!({ "event": { "ticket_id": "not-a-uuid" } })).is_none());
    }
}

#[cfg(test)]
mod seam_authority_tests {
    use super::{node_authority, NodeAuthority, SEAM_NODE_IDS};
    use core_domain::policy::{Action, BoardOp, Module, Permission};

    /// The mapping must answer for every node the seam can apply. A missing
    /// answer is a refusal at dispatch, and this pins that the shipped arms
    /// are not refused by their own seam.
    #[test]
    fn every_seam_node_declares_an_authority() {
        for node_id in SEAM_NODE_IDS {
            assert!(
                node_authority(node_id).is_some(),
                "{node_id} has no declared authority"
            );
        }
    }

    /// Deny by default: a node outside the list has no authority, and the
    /// dispatcher refuses it rather than running it unchecked.
    #[test]
    fn an_unknown_node_has_no_authority() {
        assert!(node_authority("ticket.delete").is_none());
        assert!(node_authority("").is_none());
    }

    #[test]
    fn ticket_nodes_require_tickets_edit_and_the_board_work_op() {
        let expected = NodeAuthority::Matrix {
            permission: Permission::Matrix {
                module: Module::Tickets,
                action: Action::Edit,
            },
            board_op: Some(BoardOp::WorkTicket),
        };
        for node_id in [
            "ticket.transition",
            "ticket.assign",
            "ticket.setPriority",
            "ticket.update",
            "ticket.comment",
            "ticket.internalNote",
        ] {
            assert_eq!(node_authority(node_id), Some(expected), "{node_id}");
        }
    }

    /// A notification can name any member and carry any text, so it is gated
    /// at the admin matrix rather than the ticket one — and it is not board
    /// scoped, because it need not name a ticket at all.
    #[test]
    fn notification_send_requires_the_admin_edit_grant() {
        assert_eq!(
            node_authority("notification.send"),
            Some(NodeAuthority::Matrix {
                permission: Permission::Matrix {
                    module: Module::Admin,
                    action: Action::Edit,
                },
                board_op: None,
            })
        );
    }

    /// The single non-matrix posture is enumerable and named: a plugin action
    /// runs under the install's own capability grant, and nothing else does.
    #[test]
    fn plugin_action_is_the_only_install_grant_posture() {
        let install_granted: Vec<&str> = SEAM_NODE_IDS
            .into_iter()
            .filter(|id| node_authority(id) == Some(NodeAuthority::InstallGrant))
            .collect();
        assert_eq!(install_granted, vec!["plugin.action"]);
    }
}

#[cfg(test)]
mod effects_authority_tests {
    use super::{effects_authority, EffectsAuthority};
    use core_domain::automations::AutomationAction;
    use core_domain::entities::NotificationKind;
    use core_domain::status::Priority;
    use serde_json::json;
    use uuid::Uuid;

    fn authority(actions: Vec<AutomationAction>) -> EffectsAuthority {
        effects_authority(&actions)
    }

    /// Every action that writes to a ticket maps onto the matrix grant the
    /// manual routes demand, and onto the board op the caller applies with it.
    #[test]
    fn ticket_writing_actions_need_the_ticket_grant() {
        let expected = EffectsAuthority {
            ticket_write: true,
            notify: false,
        };
        for action in [
            AutomationAction::AssignUser {
                user_id: Uuid::now_v7(),
            },
            AutomationAction::SetPriority {
                priority: Priority::P1,
            },
            AutomationAction::AddInternalComment {
                body: "queued for triage".into(),
            },
        ] {
            assert_eq!(authority(vec![action]), expected);
        }
    }

    /// A notification is org-wide text in a member's inbox: the admin matrix,
    /// never the ticket one.
    #[test]
    fn a_notification_needs_the_admin_grant_not_the_ticket_one() {
        assert_eq!(
            authority(vec![AutomationAction::NotifyUsers {
                user_ids: vec![Uuid::now_v7()],
                kind: NotificationKind::TicketUpdate,
                title: "Rule fired".into(),
            }]),
            EffectsAuthority {
                ticket_write: false,
                notify: true,
            }
        );
    }

    /// The one posture this mapping does not put on the author's matrix: a
    /// plugin action runs under the install's granted capabilities, which
    /// `authorize_invocation` re-checks at execution (ADR 0023). Same answer
    /// the workflow seam gives `plugin.action`.
    #[test]
    fn a_plugin_action_is_left_to_the_install_grant() {
        assert_eq!(
            authority(vec![AutomationAction::PluginAction {
                entry_key: "plugin.triage-note-action.triage_note".into(),
                params: json!({}),
            }]),
            EffectsAuthority::default()
        );
    }

    /// A batch asking for both is checked for both: the weaker grant cannot
    /// carry the stronger action.
    #[test]
    fn a_mixed_batch_needs_both_grants() {
        assert_eq!(
            authority(vec![
                AutomationAction::SetPriority {
                    priority: Priority::P2,
                },
                AutomationAction::NotifyUsers {
                    user_ids: vec![Uuid::now_v7()],
                    kind: NotificationKind::TicketUpdate,
                    title: "Rule fired".into(),
                },
            ]),
            EffectsAuthority {
                ticket_write: true,
                notify: true,
            }
        );
    }
}

#[cfg(test)]
mod plugin_fault_tests {
    use super::*;
    use plugin_host::abi::InvocationOutcome;

    fn outcome(
        outcome: InvocationOutcome,
        reason: Option<&'static str>,
    ) -> plugin_exec::SurfaceOutcome {
        plugin_exec::SurfaceOutcome {
            entry_key: "plugin.triage-note-action.triage_note".into(),
            outcome,
            reason,
            comment: None,
            output: None,
        }
    }

    #[test]
    fn a_fault_is_a_503_and_a_refusal_is_not() {
        // The classification the callers act on: a fault answers 503, which
        // `core_domain::retry` reads as transient, so a workflow step fails as
        // `node_unreachable` and an automation batch is retried. A refusal must
        // never reach this helper, but if it did it would be a 503 too — so the
        // predicate is what guards it, and the test pins both halves.
        let fault = outcome(
            InvocationOutcome::WorkerFailed,
            Some("plugin_worker_failed"),
        );
        assert!(fault.is_fault());
        let response = plugin_fault(&fault).into_response();
        assert_eq!(
            response.status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            core_domain::retry::classify_http(503),
            core_domain::retry::ErrorClass::Transient,
            "the engine's own classification is what makes this retryable"
        );

        let refusal = outcome(InvocationOutcome::Refused, Some("plugin_entry_unavailable"));
        assert!(!refusal.is_fault(), "a refusal is an answer, not a fault");
        let ok = outcome(InvocationOutcome::Ok, None);
        assert!(!ok.is_fault());
    }
}

// --- e-signature worker seams (issue #406) ------------------------------------

#[derive(Debug, serde::Deserialize)]
pub struct EsignSendJobRequest {
    pub org_id: Uuid,
    pub request_id: Uuid,
}

/// POST /api/internal/esign/send — process one queued signature request send.
/// The request is claimed with a conditional UPDATE and the transaction commits
/// before any provider call, so no row lock is held across the network.
pub async fn esign_send(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EsignSendJobRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    require_internal_token(&state, &headers)?;
    match crate::routes::esign::process_send_job(&state, req.org_id, req.request_id).await? {
        crate::routes::esign::SendJobOutcome::Done => {
            Ok(Json(serde_json::json!({ "applied": true })))
        }
        // Retryable, non-ambiguous provider failure: 503 classifies transient
        // in the worker effects policy and the queue retries the same
        // idempotency key with backoff.
        crate::routes::esign::SendJobOutcome::Retry => Err(ApiError::Unavailable(
            "e-signature provider is temporarily unavailable".into(),
        )),
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct EsignReconcileRequest {
    pub org_id: Uuid,
    #[serde(default)]
    pub request_ids: Vec<Uuid>,
    #[serde(default)]
    pub limit: Option<i64>,
}

/// POST /api/internal/esign/reconcile — poll provider status for one org's
/// unsettled requests (or the listed ones) and apply it monotonically. Each
/// status application is audited by the shared e-sign transition path.
pub async fn esign_reconcile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EsignReconcileRequest>,
) -> ApiResult<Json<serde_json::Value>> {
    require_internal_token(&state, &headers)?;
    let ids: Vec<Uuid> = if !req.request_ids.is_empty() {
        req.request_ids.into_iter().take(200).collect()
    } else {
        let mut tx = state.pool.begin().await.map_err(ApiError::from)?;
        core_db::set_org(&mut tx, req.org_id)
            .await
            .map_err(ApiError::from)?;
        let rows =
            core_db::esign::requests_for_reconcile(&mut tx, req.org_id, req.limit.unwrap_or(50))
                .await?;
        tx.commit().await.map_err(ApiError::from)?;
        rows.into_iter().map(|row| row.id).collect()
    };
    let mut checked = 0usize;
    let mut failed = 0usize;
    for request_id in ids {
        match crate::routes::esign::process_reconcile_request(&state, req.org_id, request_id).await
        {
            Ok(true) => checked += 1,
            Ok(false) => {}
            Err(error) => {
                failed += 1;
                tracing::warn!(%error, %request_id, org = %req.org_id, "esign reconcile failed for request");
            }
        }
    }
    if failed > 0 && checked == 0 {
        return Err(ApiError::Unavailable(
            "e-signature reconciliation could not complete; next sweep retries".into(),
        ));
    }
    Ok(Json(
        serde_json::json!({ "applied": true, "checked": checked, "failed": failed }),
    ))
}

/// POST /api/internal/esign/cleanup — delete expired temporary PDF uploads.
pub async fn esign_cleanup(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<serde_json::Value>> {
    require_internal_token(&state, &headers)?;
    let removed = crate::routes::esign::process_temp_cleanup(&state).await?;
    Ok(Json(
        serde_json::json!({ "applied": true, "removed": removed }),
    ))
}
