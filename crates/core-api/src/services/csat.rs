//! CSAT survey policy and delivery shared by the `csat.request` workflow node
//! and the internal mail endpoint.
//!
//! Purpose: replace the dedicated worker consumer's ticket.closed policy with
//! one code-backed service the editable default workflow calls. Core keeps the
//! survey ledger, single-use token, per-client interval, quiet-hours deferral
//! and outbound mail mechanics; the workflow owns whether a survey is sent
//! and the policy parameters.

use crate::error::{ApiError, ApiResult};
use crate::org_tx::OrgTx;
use crate::state::AppState;
use chrono::{Duration, Utc};
use core_domain::notifications::QuietHours;
use core_domain::settings as registry;
use core_mail::internal::EnqueueEmailResponse;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Queue and (when due now) send the ticket's satisfaction survey. Returns
/// the node output payload; the workflow node wraps this in its result.
pub async fn request_survey(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    org_id: Uuid,
    ticket_id: Uuid,
    params: &Value,
) -> ApiResult<Value> {
    // None-mode honesty: no transport means no survey row and no fake queue.
    if mail_transport_unavailable(&mut ctx.tx, org_id).await? {
        return Ok(json!({
            "ticketId": ticket_id,
            "surveyId": Value::Null,
            "status": "transport_not_configured",
            "scheduledFor": Value::Null,
        }));
    }
    let Some((client_id, contact_email)) =
        core_db::csat::survey_recipient_for_ticket(&mut *ctx.tx, org_id, ticket_id)
            .await
            .map_err(ApiError::from)?
    else {
        return Ok(json!({
            "ticketId": ticket_id,
            "surveyId": Value::Null,
            "status": "no_recipient",
            "scheduledFor": Value::Null,
        }));
    };

    let min_interval_hours = match params.get("minIntervalHours").and_then(Value::as_i64) {
        Some(value) => value,
        None => org_i64(&mut ctx.tx, org_id, registry::CSAT_MIN_INTERVAL_HOURS, 168).await?,
    }
    .clamp(0, 8_760);
    let ttl_days = match params.get("tokenTtlDays").and_then(Value::as_i64) {
        Some(value) => value,
        None => org_i64(&mut ctx.tx, org_id, registry::CSAT_TOKEN_TTL_DAYS, 14).await?,
    }
    .clamp(1, 90);
    let quiet_from = match params.get("quietFrom").and_then(Value::as_str) {
        Some(value) => value.trim().to_string(),
        None => org_text(&mut ctx.tx, org_id, registry::CSAT_QUIET_FROM, "").await?,
    };
    let quiet_until = match params.get("quietUntil").and_then(Value::as_str) {
        Some(value) => value.trim().to_string(),
        None => org_text(&mut ctx.tx, org_id, registry::CSAT_QUIET_UNTIL, "").await?,
    };
    let delay_secs = parse_delay(params.get("delay").and_then(Value::as_str))?;

    let now = Utc::now();
    // Per-client minimum interval: a recent survey suppresses this one and
    // the skip is LEDGERED so operators see the policy working.
    if min_interval_hours > 0 {
        if let Some(client_id) = client_id {
            if let Some(last) =
                core_db::csat::last_sent_for_client_on(&mut *ctx.tx, org_id, client_id)
                    .await
                    .map_err(ApiError::from)?
            {
                let cutoff = now - Duration::hours(min_interval_hours);
                if last > cutoff {
                    let (_, hash) = new_token()?;
                    let (survey_id, inserted) = core_db::csat::queue_on_returning(
                        &mut *ctx.tx,
                        org_id,
                        ticket_id,
                        Some(client_id),
                        &contact_email,
                        &hash,
                        now + Duration::days(ttl_days),
                        now,
                    )
                    .await
                    .map_err(ApiError::from)?;
                    if !inserted {
                        return Ok(existing_survey(ticket_id, survey_id));
                    }
                    core_db::csat::mark_skipped_on(&mut *ctx.tx, org_id, survey_id, "min_interval")
                        .await
                        .map_err(ApiError::from)?;
                    return Ok(json!({
                        "ticketId": ticket_id,
                        "surveyId": survey_id,
                        "status": "skipped_min_interval",
                        "scheduledFor": now,
                    }));
                }
            }
        }
    }

    let (raw, hash) = new_token()?;
    let tz = org_text(
        &mut ctx.tx,
        org_id,
        registry::GENERAL_DEFAULT_TIMEZONE,
        "UTC",
    )
    .await?;
    let quiet = parse_quiet(&quiet_from, &quiet_until, &tz)?;
    let target = now + Duration::seconds(delay_secs);
    let scheduled_for = match &quiet {
        Some(window) if window.is_quiet(target) => window.next_window_end(target),
        _ => target,
    };
    // The link validity window starts when the survey is actually delivered,
    // not when the workflow queued it: a delay longer than the TTL would
    // otherwise expire every delayed survey before it is sent.
    let token_expires_at = scheduled_for + Duration::days(ttl_days);
    let (survey_id, inserted) = core_db::csat::queue_on_returning(
        &mut *ctx.tx,
        org_id,
        ticket_id,
        client_id,
        &contact_email,
        &hash,
        token_expires_at,
        scheduled_for,
    )
    .await
    .map_err(ApiError::from)?;
    if !inserted {
        return Ok(existing_survey(ticket_id, survey_id));
    }
    if scheduled_for <= now {
        let response = send_queued_survey(
            ctx,
            state,
            org_id,
            survey_id,
            ticket_id,
            &raw,
            &contact_email,
        )
        .await?;
        let status = match response.outcome.as_str() {
            "queued" => "queued",
            "skipped_already_sent" => "skipped_already_sent",
            other => other,
        };
        return Ok(json!({
            "ticketId": ticket_id,
            "surveyId": survey_id,
            "status": status,
            "scheduledFor": scheduled_for,
        }));
    }
    Ok(json!({
        "ticketId": ticket_id,
        "surveyId": survey_id,
        "status": "scheduled",
        "scheduledFor": scheduled_for,
    }))
}

fn existing_survey(ticket_id: Uuid, survey_id: Uuid) -> Value {
    json!({
        "ticketId": ticket_id,
        "surveyId": survey_id,
        "status": "skipped_already_exists",
        "scheduledFor": Value::Null,
    })
}

/// Render and enqueue one pending survey in the caller's transaction. Flips
/// the survey row to `sent` only when this call wins the pending→sent
/// transition, so retries stay inert and row/ledger state never diverge.
pub async fn send_queued_survey(
    ctx: &mut OrgTx<'_>,
    state: &AppState,
    org_id: Uuid,
    survey_id: Uuid,
    ticket_id: Uuid,
    raw_token: &str,
    contact_email: &str,
) -> ApiResult<EnqueueEmailResponse> {
    let won = core_db::csat::mark_sent(&mut *ctx.tx, org_id, survey_id, Utc::now())
        .await
        .map_err(ApiError::from)?;
    if won.is_none() {
        return Ok(EnqueueEmailResponse::skipped("skipped_already_sent"));
    }
    let brand = crate::email::resolve_brand(&mut ctx.tx, org_id).await?;
    // The survey is the PRODUCT writing to a client about a resolved ticket,
    // so the signer is the system: the personal rungs are skipped and the
    // board's signature (then the org's) applies.
    let envelope = crate::email::resolve_envelope(
        &mut ctx.tx,
        org_id,
        Some(ticket_id),
        None,
        &crate::email::EnvelopeOverrides::default(),
    )
    .await?;
    let link_base = state.config.web_base_url.trim_end_matches('/').to_string();
    let link = format!("{link_base}/portal/csat?token={raw_token}");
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
        &state.mail,
        org_id,
        contact_email,
        &rendered.subject,
        &rendered.text_body,
        Some(ticket_id),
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
    let client_id = core_db::csat::get(&mut *ctx.tx, org_id, survey_id)
        .await
        .map_err(ApiError::from)?
        .and_then(|s| s.client_id);
    ctx.emit(
        core_domain::events::types::CSAT_SURVEY_SENT,
        "csat_survey",
        Some(survey_id.to_string().as_str()),
        &serde_json::to_value(core_domain::events::CsatSurveyQueued {
            ticket_id,
            client_id,
            status: "sent".to_string(),
            skip_reason: None,
            occurred_at: Utc::now(),
        })
        .unwrap_or_default(),
    )
    .await?;
    Ok(EnqueueEmailResponse {
        outcome: "queued".into(),
        message_id: Some(message_id),
    })
}

async fn mail_transport_unavailable(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org_id: Uuid,
) -> ApiResult<bool> {
    let value = core_db::settings::get_org_value(&mut **tx, org_id, registry::EMAIL_TRANSPORT)
        .await
        .map_err(ApiError::from)?;
    Ok(value
        .and_then(|v| v.as_str().map(str::to_string))
        .as_deref()
        == Some("none"))
}

async fn org_i64(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org_id: Uuid,
    key: &str,
    default: i64,
) -> ApiResult<i64> {
    let value = core_db::settings::get_org_value(&mut **tx, org_id, key)
        .await
        .map_err(ApiError::from)?;
    Ok(value.and_then(|v| v.as_i64()).unwrap_or(default))
}

async fn org_text(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org_id: Uuid,
    key: &str,
    default: &str,
) -> ApiResult<String> {
    let value = core_db::settings::get_org_value(&mut **tx, org_id, key)
        .await
        .map_err(ApiError::from)?;
    Ok(value
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| default.to_string()))
}

fn parse_quiet(from: &str, until: &str, tz: &str) -> ApiResult<Option<QuietHours>> {
    if from.is_empty() && until.is_empty() {
        return Ok(None);
    }
    QuietHours::parse(Some(from), Some(until), tz)
        .map_err(|e| ApiError::Validation(format!("csat.request: quiet hours: {e}")))
}

/// Longest survey delay a workflow may schedule (one year).
const MAX_DELAY_SECS: i64 = 365 * 86_400;

fn delay_result(seconds: i64) -> ApiResult<i64> {
    if seconds < 0 {
        return Err(ApiError::Validation(
            "csat.request: delay must not be negative".into(),
        ));
    }
    if seconds > MAX_DELAY_SECS {
        return Err(ApiError::Validation(
            "csat.request: delay may be at most 365 days".into(),
        ));
    }
    Ok(seconds)
}

fn parse_delay(raw: Option<&str>) -> ApiResult<i64> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    if let Ok(seconds) = raw.parse::<i64>() {
        return delay_result(seconds);
    }
    if raw.len() < 2 || !raw.is_ascii() {
        return Err(ApiError::Validation(format!(
            "csat.request: invalid delay {raw:?}; use s, m, h or d"
        )));
    }
    let (digits, unit) = raw.split_at(raw.len() - 1);
    let value: i64 = digits.parse().map_err(|_| {
        ApiError::Validation(format!(
            "csat.request: invalid delay {raw:?}; use s, m, h or d"
        ))
    })?;
    if value < 0 {
        return Err(ApiError::Validation(
            "csat.request: delay must not be negative".into(),
        ));
    }
    let multiplier = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        other => {
            return Err(ApiError::Validation(format!(
                "csat.request: invalid delay unit {other:?}; use s, m, h or d"
            )));
        }
    };
    let seconds = value
        .checked_mul(multiplier)
        .ok_or_else(|| ApiError::Validation("csat.request: delay is too large".into()))?;
    delay_result(seconds)
}

/// 32 random bytes, hex; stored as SHA-256 hex (64 chars).
fn new_token() -> ApiResult<(String, String)> {
    use rand::TryRng;
    let mut bytes = [0_u8; 32];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|error| ApiError::Internal(anyhow::anyhow!("OS CSPRNG unavailable: {error}")))?;
    let raw = hex::encode(bytes);
    let hash = hex::encode(Sha256::digest(raw.as_bytes()));
    Ok((raw, hash))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_parser_accepts_units_and_rejects_overflow_or_future_past_a_year() {
        assert_eq!(parse_delay(None).unwrap(), 0);
        assert_eq!(parse_delay(Some("")).unwrap(), 0);
        assert_eq!(parse_delay(Some("90")).unwrap(), 90);
        assert_eq!(parse_delay(Some("30m")).unwrap(), 1_800);
        assert_eq!(parse_delay(Some("2h")).unwrap(), 7_200);
        assert_eq!(parse_delay(Some("1d")).unwrap(), 86_400);
        assert!(parse_delay(Some("-1h")).is_err());
        assert!(parse_delay(Some("1w")).is_err());
        assert!(parse_delay(Some("999999999999999999999d")).is_err());
        assert!(parse_delay(Some("400d")).is_err());
        assert_eq!(parse_delay(Some("365d")).unwrap(), MAX_DELAY_SECS);
    }
}
