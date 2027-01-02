//! worker/effects — the HTTP seam to core-api's internal machine surface.
//!
//! Purpose: every worker-computed effect (SLA verdicts, automation
//! effects) crosses THIS seam as a plain POST with a bearer token. The
//! trait exists so tests can record calls without any network; the real
//! client never touches the database itself (§4.1: only core-api writes).
//!
//! Non-purpose: no retries here — durability is the job queue's business;
//! this module performs exactly one attempt per invocation and reports the
//! outcome classification back. The classification is not invented here: it is
//! [`core_domain::retry`]'s `effects` policy, so a 408 or 429 asks for a retry
//! while a 400 refuses one.

use core_domain::node_registry::ExecutorPath;
use core_domain::retry::{self, Subsystem};
use serde_json::Value;
use std::time::Duration;

/// Ordinary internal effects are expected to answer quickly.
const ORDINARY_TIMEOUT: Duration = Duration::from_secs(15);
/// Synchronous AI nodes cross core-api to a provider with a 60-second
/// completion window; give the API call bounded room above that window
/// without exceeding the worker's stale-job reclaim threshold.
const AI_NODE_TIMEOUT: Duration = Duration::from_secs(75);
/// E-signature internal seams cross core-api to a provider plugin; a send
/// may wait on an upload plus a create call (each slot bounded at 15 s) and
/// reconciliation polls a small batch sequentially (each request bounded by a
/// 15 s status fetch plus a 15 s PDF download and an optional 15 s
/// certificate download). Give those calls bounded room above the worst-case
/// batch without exceeding the stale-job reclaim threshold.
const ESIGN_EFFECT_TIMEOUT: Duration = Duration::from_secs(180);

/// True when this seam call is an e-signature internal seam.
fn is_esign_call(path: &str) -> bool {
    matches!(
        path,
        "/api/internal/esign/send"
            | "/api/internal/esign/reconcile"
            | "/api/internal/esign/cleanup"
    )
}

/// Outcome classes the queue runner maps to done/retry/dead decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectOutcome {
    /// 2xx — effect applied (or idempotently skipped).
    Applied,
    /// Permanent rejection: a retry cannot succeed and would only burn the
    /// job's attempt budget. Produced only for an error class the `effects`
    /// policy refuses — see the module note above.
    Rejected,
    /// Network/5xx — or a status the policy classifies as retryable (408, 429,
    /// and a 409 where the operation is replay-inert). The job retries under
    /// the queue's own backoff.
    Transient,
}

/// The machine-to-core-api seam. `body` is the pre-serialized request for
/// the target endpoint; `path` selects it ("/api/internal/sla/verdict"
/// or "/api/internal/effects").
pub trait EffectApi: Send + Sync {
    fn post(
        &self,
        path: &'static str,
        body: Value,
    ) -> impl std::future::Future<Output = EffectOutcome> + Send;

    /// The same call, returning the response body too. Most effects are
    /// fire-and-forget (the outcome classification is all the queue needs),
    /// but a workflow NODE's output is what a downstream `value.reference`
    /// reads, so the executor needs the body back. The default drops it —
    /// a test double that never sets an output gets `Null` for free.
    fn post_json(
        &self,
        path: &'static str,
        body: Value,
    ) -> impl std::future::Future<Output = (EffectOutcome, Value)> + Send {
        async move { (self.post(path, body).await, Value::Null) }
    }
}

/// The seam's classification for a non-success status. Extracted so a test can
/// prove the 4xx policy without a socket.
#[must_use]
pub fn classify_status(status: u16) -> EffectOutcome {
    let policy = retry::policy(Subsystem::Effects);
    let class = retry::classify_http(status);
    if policy.retryable(class) {
        EffectOutcome::Transient
    } else {
        EffectOutcome::Rejected
    }
}

/// True when this seam call is a workflow node whose executor reaches an AI
/// provider synchronously. Ordinary workflow nodes and all other effects keep
/// the shorter timeout.
fn is_ai_node_call(path: &str, body: &Value) -> bool {
    if path != crate::workflow::NODE_ENDPOINT {
        return false;
    }
    body.get("node_id")
        .and_then(Value::as_str)
        .and_then(core_domain::workflow_document::executor_path)
        .is_some_and(|executor| matches!(executor, ExecutorPath::Ai(_)))
}

fn request_timeout(path: &str, body: &Value) -> Duration {
    if is_esign_call(path) {
        ESIGN_EFFECT_TIMEOUT
    } else if is_ai_node_call(path, body) {
        AI_NODE_TIMEOUT
    } else {
        ORDINARY_TIMEOUT
    }
}

fn build_http(base_url: &str, timeout: Duration) -> reqwest::Client {
    let client = reqwest::Client::builder().timeout(timeout);
    crate::internal_http::add_internal_ca(client, base_url)
        .build()
        .unwrap_or_default()
}

/// Production client: reqwest with rustls, one attempt, no redirects.
#[derive(Clone)]
pub struct ReqwestEffectApi {
    base_url: String,
    token: Option<String>,
    http: reqwest::Client,
    ai_http: reqwest::Client,
    esign_http: reqwest::Client,
}

impl ReqwestEffectApi {
    pub fn new(base_url: String, token: Option<String>) -> Self {
        let http = build_http(&base_url, ORDINARY_TIMEOUT);
        let ai_http = build_http(&base_url, AI_NODE_TIMEOUT);
        let esign_http = build_http(&base_url, ESIGN_EFFECT_TIMEOUT);
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token,
            http,
            ai_http,
            esign_http,
        }
    }

    /// One attempt, returning the classification and the decoded body when
    /// the call succeeded. `post` throws the body away; `post_json` keeps it.
    async fn call(&self, path: &'static str, body: Value) -> (EffectOutcome, Value) {
        let Some(token) = &self.token else {
            tracing::warn!(
                path,
                "MARULA_INTERNAL_TOKEN unset; skipping effect call (job will dead-letter)"
            );
            return (EffectOutcome::Rejected, Value::Null);
        };
        let url = format!("{}{path}", self.base_url);
        let timeout = request_timeout(path, &body);
        let client = if timeout == ESIGN_EFFECT_TIMEOUT {
            &self.esign_http
        } else if timeout == AI_NODE_TIMEOUT {
            &self.ai_http
        } else {
            &self.http
        };
        let response = client
            .post(&url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await;
        match response {
            Ok(resp) if resp.status().is_success() => {
                let value = resp.json::<Value>().await.unwrap_or(Value::Null);
                (EffectOutcome::Applied, value)
            }
            Ok(resp) if resp.status().is_client_error() => {
                // The defect this branch fixes: every 4xx dead-lettered, so a
                // rate-limited or timing-out core-api killed the job it
                // refused. 408/429 (and a 409, because every endpoint on this
                // seam is replay-inert) are the policy's to retry; the rest
                // stay permanent. Keep the typed error envelope: the AI
                // failure path reads its `reason` for the refusal code.
                let status = resp.status();
                let outcome = classify_status(status.as_u16());
                let class = retry::classify_http(status.as_u16());
                if outcome == EffectOutcome::Transient {
                    tracing::warn!(
                        status = %status,
                        class = class.as_str(),
                        path,
                        "core-api asked the effect to be retried"
                    );
                } else {
                    tracing::warn!(
                        status = %status,
                        class = class.as_str(),
                        path,
                        "core-api rejected effect permanently"
                    );
                }
                let body = resp.json::<Value>().await.unwrap_or(Value::Null);
                (outcome, body)
            }
            Ok(resp) => {
                tracing::error!(status = %resp.status(), path, "core-api error on effect");
                (EffectOutcome::Transient, Value::Null)
            }
            Err(error) => {
                tracing::error!(%error, path, "effect call transport failure");
                (EffectOutcome::Transient, Value::Null)
            }
        }
    }
}

impl EffectApi for ReqwestEffectApi {
    async fn post(&self, path: &'static str, body: Value) -> EffectOutcome {
        self.call(path, body).await.0
    }

    async fn post_json(&self, path: &'static str, body: Value) -> (EffectOutcome, Value) {
        self.call(path, body).await
    }
}

/// Test double recording every posted body.
pub struct RecordingEffectApi {
    pub calls: std::sync::Mutex<Vec<(&'static str, Value)>>,
    pub outcome: EffectOutcome,
    /// The body `post_json` returns. `Null` unless set, so a fire-and-forget
    /// test needs nothing.
    pub output: Value,
}

impl RecordingEffectApi {
    pub fn new(outcome: EffectOutcome) -> Self {
        Self {
            calls: std::sync::Mutex::new(Vec::new()),
            outcome,
            output: Value::Null,
        }
    }

    /// Sets the body every `post_json` call returns.
    pub fn with_output(mut self, output: Value) -> Self {
        self.output = output;
        self
    }

    pub fn recorded(&self) -> Vec<(&'static str, Value)> {
        self.calls.lock().expect("mutex").clone()
    }
}

impl EffectApi for RecordingEffectApi {
    async fn post(&self, path: &'static str, body: Value) -> EffectOutcome {
        self.calls.lock().expect("mutex").push((path, body));
        self.outcome
    }

    async fn post_json(&self, path: &'static str, body: Value) -> (EffectOutcome, Value) {
        self.calls.lock().expect("mutex").push((path, body));
        (self.outcome, self.output.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_domain::retry::ErrorClass;
    use serde_json::json;

    #[test]
    fn ai_node_calls_get_the_bounded_provider_timeout() {
        let endpoint = crate::workflow::NODE_ENDPOINT;
        for node in ["ai.completion", "ai.transcription", "decision.ask"] {
            assert_eq!(
                request_timeout(endpoint, &json!({ "node_id": node })),
                AI_NODE_TIMEOUT,
                "{node} must allow the provider completion window"
            );
        }
        assert_eq!(
            request_timeout(endpoint, &json!({ "node_id": "ticket.update" })),
            ORDINARY_TIMEOUT,
            "ordinary workflow nodes keep the shorter timeout"
        );
        assert_eq!(
            request_timeout(
                "/api/internal/effects",
                &json!({ "node_id": "ai.completion" })
            ),
            ORDINARY_TIMEOUT,
            "non-node effects keep the shorter timeout"
        );
        assert!(AI_NODE_TIMEOUT >= Duration::from_secs(60));
        assert!(AI_NODE_TIMEOUT < Duration::from_secs(300));
        assert_eq!(
            request_timeout("/api/internal/esign/send", &json!({})),
            ESIGN_EFFECT_TIMEOUT,
            "e-sign send must outlast the plugin slot transport budget"
        );
        assert!(ESIGN_EFFECT_TIMEOUT >= Duration::from_secs(75));
        assert!(ESIGN_EFFECT_TIMEOUT < Duration::from_secs(300));
    }

    #[tokio::test]
    async fn recording_api_captures_path_and_body() {
        let api = RecordingEffectApi::new(EffectOutcome::Applied);
        let out = api
            .post("/api/internal/sla/verdict", json!({ "x": 1 }))
            .await;
        assert_eq!(out, EffectOutcome::Applied);
        let calls = api.recorded();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "/api/internal/sla/verdict");
        assert_eq!(calls[0].1["x"], 1);
    }

    /// The defect: `effects.rs` dead-lettered every core-api 4xx, so a
    /// core-api that timed out or rate-limited the seam killed the job it
    /// refused. These three are the ones that must now retry.
    #[test]
    fn timeout_rate_limit_and_conflict_retry() {
        assert_eq!(classify_status(408), EffectOutcome::Transient);
        assert_eq!(classify_status(429), EffectOutcome::Transient);
        // A 409 on this seam means "someone else wrote first"; every endpoint
        // the seam posts to is replay-inert, so the policy opts into a retry.
        assert_eq!(classify_status(409), EffectOutcome::Transient);
    }

    /// The other direction matters as much: a retried 400 is a job that burns
    /// its whole budget proving the same thing five times.
    #[test]
    fn a_permanent_4xx_is_refused_not_retried() {
        for status in [400, 401, 403, 404, 405, 410, 413, 415, 422, 425] {
            assert_eq!(
                classify_status(status),
                EffectOutcome::Rejected,
                "{status} must dead-letter rather than retry"
            );
        }
    }

    #[test]
    fn a_server_error_is_transient() {
        for status in [500, 502, 503, 504] {
            assert_eq!(classify_status(status), EffectOutcome::Transient);
        }
    }

    /// The posture is not a global truth: flipping it on the policy flips the
    /// classification, which is how a future non-idempotent seam opts out.
    #[test]
    fn the_conflict_decision_is_the_policys_not_the_statuss() {
        // Pure classification says "client", i.e. "the operation decides".
        assert_eq!(retry::classify_http(409), ErrorClass::Client);
        let conservative =
            retry::policy(Subsystem::Effects).on_conflict(retry::ConflictPosture::Permanent);
        assert!(!conservative.retryable(retry::classify_http(409)));
        // 429 is unaffected by that opt-out.
        assert!(conservative.retryable(retry::classify_http(429)));
    }
}
