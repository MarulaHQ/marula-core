//! worker/csat — deferred CSAT survey delivery sweep.
//!
//! Purpose: send pending surveys whose scheduled time has arrived (quiet
//! hours ended, a delayed survey became due, or a crash interrupted the
//! send). The `ticket.closed` policy now lives in the seeded
//! `ticket-closed-csat` default workflow and its `csat.request` node; this
//! worker loop only drains `csat_surveys` rows the workflow deferred.
//!
//! None-mode honesty: transport resolution is re-checked before each send so
//! a transport removed after queueing marks the row skipped instead of
//! looping forever.

use core_domain::settings as registry;
use sqlx::PgPool;
use tokio::sync::watch;

/// Default seconds between deferred-survey sweeps.
pub const DEFAULT_INTERVAL_SECS: u64 = 60;

#[derive(Debug, Clone)]
pub struct CsatSweepConfig {
    pub core_api_url: String,
    pub internal_token: Option<String>,
    /// Process transport label used when the org has no stored setting.
    pub fallback_transport: String,
}

/// Runs the deferred-survey sweep until shutdown.
pub async fn run_csat_sweep(
    pool: PgPool,
    interval_secs: u64,
    config: CsatSweepConfig,
    mut shutdown: watch::Receiver<bool>,
) {
    let interval = std::time::Duration::from_secs(interval_secs.max(5));
    tracing::info!(
        interval_secs = interval.as_secs(),
        "csat deferred sweep started"
    );
    loop {
        if *shutdown.borrow() {
            break;
        }
        if let Err(error) = sweep_due(&pool, &config).await {
            tracing::error!(%error, "csat deferred sweep failed");
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => {}
            _ = shutdown.changed() => { if *shutdown.borrow() { break; } }
        }
    }
    tracing::info!("csat deferred sweep stopped");
}

/// Sends every pending survey whose scheduled time has arrived (quiet
/// windows end without an event; this also recovers crash-interrupted
/// sends). Transport resolution is re-checked so a config removal marks the
/// row skipped instead of looping.
pub(crate) async fn sweep_due(pool: &PgPool, config: &CsatSweepConfig) -> anyhow::Result<usize> {
    let due = core_db::csat::due(pool, chrono::Utc::now(), 200).await?;
    let mut sent = 0_usize;
    for survey in due {
        if mail_transport_unavailable(pool, survey.org_id, &config.fallback_transport).await {
            core_db::csat::mark_skipped(pool, survey.org_id, survey.id, "transport_not_configured")
                .await?;
            continue;
        }
        // The raw token is gone after the queueing process exits — a crash
        // between queue and send loses THIS link's usability by design
        // (tokens are single-use, unverifiable from the hash). Regenerate:
        // the sweep re-issues the link only for rows that were never sent,
        // which is safe precisely because nothing was ever delivered.
        let (raw, hash) = new_token()?;
        sqlx::query!(
            "UPDATE csat_surveys SET token_hash = $3 WHERE org_id = $1 AND id = $2 AND status = 'pending'",
            survey.org_id,
            survey.id,
            hash,
        )
        .execute(pool)
        .await?;
        match request_send(
            pool,
            config,
            survey.org_id,
            survey.id,
            survey.ticket_id,
            &raw,
            &survey.contact_email,
        )
        .await
        {
            Ok(()) => sent += 1,
            Err(error) => {
                tracing::error!(%error, survey_id = %survey.id, "csat deferred send failed")
            }
        }
    }
    Ok(sent)
}

/// Renders + enqueues through core-api, which also flips the row to `sent`
/// in the same transaction — row state and ledger state never diverge.
async fn request_send(
    pool: &PgPool,
    config: &CsatSweepConfig,
    org_id: uuid::Uuid,
    survey_id: uuid::Uuid,
    ticket_id: uuid::Uuid,
    raw_token: &str,
    contact_email: &str,
) -> anyhow::Result<()> {
    let Some(token) = config.internal_token.as_deref() else {
        // Fail-closed parity with the email loop: without the shared
        // internal token nothing enqueues; the row stays pending.
        anyhow::bail!("internal token unset; csat mail stays queued");
    };
    let client = crate::internal_http::client_for(&config.core_api_url);
    let response = client
        .post(format!(
            "{}/api/internal/email/csat",
            config.core_api_url.trim_end_matches('/')
        ))
        .header("X-Internal-Token", token)
        .json(&serde_json::json!({
            "org_id": org_id,
            "survey_id": survey_id,
            "ticket_id": ticket_id,
            "contact_email": contact_email,
            "token": raw_token,
        }))
        .send()
        .await?
        .error_for_status()?
        .json::<serde_json::Value>()
        .await?;
    if response["outcome"] == "queued" {
        let now = chrono::Utc::now();
        core_db::csat::mark_sent(pool, org_id, survey_id, now).await?;
    }
    Ok(())
}

/// Transport resolution, worker-side: mirror of the mail_config seam. The
/// authoritative per-org resolution still happens in core-api at enqueue
/// time; this check only decides whether to mark the row skipped.
async fn mail_transport_unavailable(pool: &PgPool, org_id: uuid::Uuid, fallback: &str) -> bool {
    match core_db::settings::get_org_value(pool, org_id, registry::EMAIL_TRANSPORT).await {
        Ok(Some(value)) => match value.as_str().map(str::trim) {
            Some(stored) if !stored.is_empty() => stored == "none",
            _ => fallback == "none",
        },
        Ok(None) => fallback == "none",
        Err(_) => false,
    }
}

/// 32 random bytes, hex; stored as SHA-256 hex (64 chars) — same shape the
/// auth one-use tokens use.
fn new_token() -> anyhow::Result<(String, String)> {
    use rand::TryRng;
    use sha2::{Digest, Sha256};
    let mut bytes = [0_u8; 32];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(|error| anyhow::anyhow!("OS CSPRNG unavailable: {error}"))?;
    let raw = hex::encode(bytes);
    let hash = hex::encode(Sha256::digest(raw.as_bytes()));
    Ok((raw, hash))
}
