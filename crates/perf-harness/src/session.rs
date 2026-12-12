//! Shared session setup for the harness runners.
//!
//! Both `load` and `bytes` drive a RUNNING core-api as the seeded harness
//! user, so they log in through the real flow: the measured path then
//! includes bearer auth, the RLS transaction and serialization rather than a
//! shortcut that skips them.

use anyhow::Context;

/// Logs in as the seeded harness user and returns the access token.
///
/// The MFA variant of the login response cannot occur: the seeded user has no
/// enrollment. A failure here names the two things that cause it, because both
/// are operator mistakes rather than server defects.
pub async fn login(client: &reqwest::Client, base_url: &str) -> anyhow::Result<String> {
    let login_url = format!("{}/api/auth/login", base_url.trim_end_matches('/'));
    let resp = client
        .post(&login_url)
        // Login is parsed as JSON, and the caller may have asked the client to
        // accept compressed responses. Identity here keeps that parse sound.
        .header(reqwest::header::ACCEPT_ENCODING, "identity")
        .json(&serde_json::json!({
            "email": crate::PERF_USER_EMAIL,
            "password": crate::PERF_PASSWORD,
        }))
        .send()
        .await
        .context("login request failed — is core-api running at --base-url?")?;
    anyhow::ensure!(
        resp.status().is_success(),
        "perf login failed with {} — seed the org and boot core-api first",
        resp.status()
    );
    let body: serde_json::Value = resp.json().await?;
    body.get("access_token")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .with_context(|| format!("login response missing access_token: {body}"))
}
