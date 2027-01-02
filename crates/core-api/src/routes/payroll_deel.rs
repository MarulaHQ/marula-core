//! Deel payroll adapter (built-in Core provider).
//!
//! Purpose: submit approved time to Deel through the documented Time
//! Tracking Shifts API (API version `2026-01-01`, `X-Beta: true`). A run
//! groups approved entries by Deel contract, local work date and Deel shift
//! type, renders a deterministic request-plan artifact, then creates one
//! approved shift per group with a stable per-shift `Idempotency-Key`.
//!
//! Boundary: Marula exports approved time only. The adapter never runs Deel
//! payroll, calculates pay or taxes, creates timesheets, projects, breaks or
//! time off, and never touches payroll payments or invoice adjustments.
//!
//! Security posture: the organization bearer token is read from the sealed
//! `api_token` credential, sent only in the `Authorization` header, and never
//! placed in a URL, request body, error detail, debug rendering or artifact.
//! The production transport accepts only the exact Deel production and
//! sandbox REST base URLs, screens and pins the public address through the
//! shared outbound guard, refuses redirects, caps response bodies and error
//! detail, and bounds `Retry-After`.
//!
//! Supported contract types: `eor`, `peo`, `global_payroll`,
//! `hris_direct_employee` and `hris_direct_contractor`. Pay-as-you-go
//! contracts are read-only on the shifts API and are reported as a mapping
//! issue instead of attempting a write.
//!
//! Partial submissions: Deel has no multi-shift transaction, so accepted
//! shifts are compensated with `DELETE /time-tracking/shifts/{id}` on a later
//! failure. A `202` deletion answer or any delete failure is uncertain, not
//! success. If compensation succeeds, a definitive original error is returned
//! unchanged; an uncertain original failure stays uncertain with deterministic
//! batch/shift context so the operator can reconcile before resending.

use crate::outbound;
use crate::routes::payroll_plugin::ProviderDescriptor;
use async_trait::async_trait;
use chrono::NaiveDate;
use core_domain::entities::plugins::{
    SurfacePayrollHandoff, SurfacePayrollPayType, SurfacePayrollWorkerIdFormat,
};
use core_payroll::{
    artifact_sha256, ArtifactRequest, ConnectionTestResult, GeneratedArtifact, HandoffMode,
    MappingValidationRequest, MappingValidationResult, PayCodeMapping, PayrollDataset,
    PayrollProvider, ProviderCapabilities, ProviderContext, ProviderError, ProviderStatus,
    ProviderStatusState, SubmissionReceipt, SubmissionRequest, WorkerMapping,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Provider key stored on Deel payroll connections.
pub const PROVIDER_KEY: &str = "deel";

/// Deel production REST base URL.
pub const PRODUCTION_BASE_URL: &str = "https://api.letsdeel.com/rest";

/// Deel sandbox REST base URL.
pub const SANDBOX_BASE_URL: &str = "https://api-staging.letsdeel.com/rest";

/// The Deel API version pinned by this adapter's Time Tracking Shifts surface.
pub const DEEL_API_VERSION: &str = "2026-01-01";

const MAX_CONTRACT_ID_LEN: usize = 128;
const MAX_SHIFT_ID_LEN: usize = 64;
const MAX_SHIFTS: usize = 1000;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_ERROR_DETAIL_CHARS: usize = 2000;
const MAX_ISSUE_CHARS: usize = 2000;
const MAX_ISSUE_COUNT: usize = 100;
const MAX_RETRY_AFTER_SECS: u64 = 3600;
const MAX_ARTIFACT_BYTES: usize = 2 * 1024 * 1024;
const MAX_PROVIDER_REFERENCE_BYTES: usize = 65_536;
const MAX_TOKEN_BYTES: usize = 4096;
const MAX_ACCOUNT_CHARS: usize = 160;

/// Closed set of Deel shift types accepted by the shifts API. The contract's
/// policy in Deel decides which of these it accepts.
const DEEL_SHIFT_TYPES: [&str; 5] = [
    "REGULAR",
    "OVERTIME",
    "ON_CALL",
    "KEEP_IN_TOUCH",
    "DAY_TRACKING",
];

/// Contract types Deel documents for writing shifts.
const SUPPORTED_CONTRACT_TYPES: [&str; 5] = [
    "eor",
    "peo",
    "global_payroll",
    "hris_direct_employee",
    "hris_direct_contractor",
];

fn pay_type(code: &str, label: &str, column: &str) -> SurfacePayrollPayType {
    SurfacePayrollPayType {
        code: code.to_string(),
        label: label.to_string(),
        column: column.to_string(),
    }
}

/// Catalogue metadata for the built-in Deel provider.
pub fn descriptor() -> ProviderDescriptor {
    ProviderDescriptor {
        key: PROVIDER_KEY.into(),
        display_name: "Deel".into(),
        description: "Submits approved time to Deel as approved Time Tracking shifts through the Deel REST API (beta).".into(),
        setup_guidance: "Uses the Deel Time Tracking Shifts API with the X-Beta: true header. Create a Deel organization API token with contracts:read, time-tracking:read and time-tracking:write, store it as api_token, and leave the base URL blank for production or set https://api-staging.letsdeel.com/rest for the Deel sandbox. Time tracking must be enabled on each mapped contract. Supported contract types: EOR, PEO, Global Payroll, and HRIS direct employee or contractor. Pay-as-you-go contracts are read-only on this API.".into(),
        worker_identifier_label: "Deel contract ID".into(),
        worker_identifier_hint: "The Deel contract ID (UUID or identifier) from Deel's contract list, not the worker's email.".into(),
        pay_code_hint: "Map each Marula pay code to a Deel shift type: REGULAR, OVERTIME, ON_CALL, KEEP_IN_TOUCH or DAY_TRACKING. Deel's contract policy decides which shift types it accepts.".into(),
        handoff_mode: SurfacePayrollHandoff::ApiSubmission,
        supports_connection_test: true,
        supports_mapping_validation: true,
        supports_status_reconciliation: true,
        supports_worker_refresh: false,
        secret_fields: vec!["api_token".into()],
        settings_fields: Vec::new(),
        pay_types: vec![
            pay_type("REGULAR", "Regular", "Regular hours"),
            pay_type("OVERTIME", "Overtime", "Overtime hours"),
            pay_type("ON_CALL", "On-call", "On-call hours"),
            pay_type("KEEP_IN_TOUCH", "Keep in touch", "Keep-in-touch hours"),
            pay_type("DAY_TRACKING", "Day tracking", "Day-tracking hours"),
        ],
        worker_identifier_format: SurfacePayrollWorkerIdFormat::Text,
        bundled: true,
        plugin_entry_key: None,
    }
}

/// The production Deel provider registered in the built-in catalogue.
pub fn provider() -> Arc<dyn PayrollProvider> {
    provider_with_dev_tools(false)
}

/// Built-in provider constructor carrying whether the process runs with
/// development tools. In dev builds a connection with `settings.fixture_mode`
/// set to `succeed` uses a deterministic local transport instead of a socket.
pub fn provider_with_dev_tools(dev_tools: bool) -> Arc<dyn PayrollProvider> {
    Arc::new(DeelProvider::new_with_dev_tools(dev_tools))
}

/// Shared save validation for a Deel contract ID. Trims, requires a non-empty
/// bounded identifier of ASCII letters, digits, hyphens or underscores, and
/// rejects path separators, whitespace and control characters.
pub fn validate_contract_id(value: &str) -> Result<(), String> {
    if value.chars().any(|character| character.is_control()) {
        return Err("Deel contract ID must not contain control characters".into());
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("Deel contract ID must not be empty".into());
    }
    if trimmed.chars().count() > MAX_CONTRACT_ID_LEN || trimmed.len() > MAX_CONTRACT_ID_LEN {
        return Err(format!(
            "Deel contract ID must be at most {MAX_CONTRACT_ID_LEN} characters"
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(
            "Deel contract ID must contain only ASCII letters, digits, hyphens or underscores"
                .into(),
        );
    }
    Ok(())
}

fn validate_shift_id(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("Deel shift ID must not be empty".into());
    }
    if value.len() > MAX_SHIFT_ID_LEN {
        return Err(format!(
            "Deel shift ID must be at most {MAX_SHIFT_ID_LEN} characters"
        ));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(
            "Deel shift ID must contain only ASCII letters, digits, hyphens or underscores".into(),
        );
    }
    Ok(())
}

fn configuration(detail: impl Into<String>) -> ProviderError {
    ProviderError::Configuration {
        detail: detail.into(),
    }
}

fn validation(detail: impl Into<String>) -> ProviderError {
    ProviderError::Validation {
        detail: Some(detail.into()),
    }
}

fn unavailable(detail: impl Into<String>) -> ProviderError {
    ProviderError::Unavailable {
        detail: Some(detail.into()),
    }
}

fn bound_detail(raw: &str, limit: usize) -> String {
    if raw.chars().count() <= limit {
        return raw.to_string();
    }
    const MARKER: &str = "... [truncated]";
    let marker_len = MARKER.chars().count();
    if limit <= marker_len {
        return raw.chars().take(limit).collect();
    }
    let keep = limit - marker_len;
    let mut out: String = raw.chars().take(keep).collect();
    out.push_str(MARKER);
    out
}

/// Replaces any literal occurrence of the credential in a vendor response
/// before the body is parsed into error detail, so a provider that echoes the
/// bearer token cannot leak it into API responses, run detail, audit or events.
fn redact_secret_bytes(body: Vec<u8>, secret: &str) -> Vec<u8> {
    let needle = secret.as_bytes();
    if needle.is_empty() || body.len() < needle.len() {
        return body;
    }
    if !body.windows(needle.len()).any(|window| window == needle) {
        return body;
    }
    let replacement = b"[redacted]";
    let mut out = Vec::with_capacity(body.len());
    let mut index = 0;
    while index < body.len() {
        if index + needle.len() <= body.len() && &body[index..index + needle.len()] == needle {
            out.extend_from_slice(replacement);
            index += needle.len();
        } else {
            out.push(body[index]);
            index += 1;
        }
    }
    out
}

fn redact_secret_text(text: &str, secret: &str) -> String {
    let bytes = redact_secret_bytes(text.as_bytes().to_vec(), secret);
    String::from_utf8_lossy(&bytes).into_owned()
}

fn redact_json_value(value: &mut Value, secret: &str) {
    match value {
        Value::String(text) => *text = redact_secret_text(text, secret),
        Value::Array(items) => {
            for item in items {
                redact_json_value(item, secret);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                redact_json_value(item, secret);
            }
        }
        _ => {}
    }
}

/// Redacts decoded JSON string values as well as raw bytes, so a vendor error
/// that JSON-escapes part of the credential cannot re-materialize it when the
/// envelope is parsed into an error detail or account name.
fn redact_json_body(body: Vec<u8>, secret: &str) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    redact_json_value(&mut value, secret);
    serde_json::to_vec(&value).unwrap_or(body)
}

/// Validates and normalizes the connection base URL against the exact Deel
/// production and sandbox hosts. `None` selects production. Anything else is
/// a configuration error: no arbitrary host, scheme, port, userinfo, query,
/// fragment or trailing-path variant is accepted.
fn resolve_base_url(raw: Option<&str>) -> Result<String, ProviderError> {
    let Some(raw) = raw else {
        return Ok(PRODUCTION_BASE_URL.to_string());
    };
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(configuration(
            "Deel base_url must be the exact Deel production or sandbox REST URL without whitespace or control characters",
        ));
    }
    let Some(rest) = raw.strip_prefix("https://") else {
        return Err(configuration(
            "Deel base_url must use https and the exact Deel REST host",
        ));
    };
    let Some((authority, path)) = rest.split_once('/') else {
        return Err(configuration(
            "Deel base_url must be https://api.letsdeel.com/rest or https://api-staging.letsdeel.com/rest",
        ));
    };
    if authority.contains(':') || authority.contains('@') {
        return Err(configuration(
            "Deel base_url must not carry a port or userinfo",
        ));
    }
    let host_ok = authority.eq_ignore_ascii_case("api.letsdeel.com")
        || authority.eq_ignore_ascii_case("api-staging.letsdeel.com");
    if !host_ok {
        return Err(configuration(
            "Deel base_url host is not an allowed Deel REST host",
        ));
    }
    if path != "rest" {
        return Err(configuration("Deel base_url path must be exactly /rest"));
    }
    let parsed = url::Url::parse(raw).map_err(|_| {
        configuration("Deel base_url is not a valid https://api.letsdeel.com/rest or https://api-staging.letsdeel.com/rest URL")
    })?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.port().is_some()
    {
        return Err(configuration(
            "Deel base_url must not carry a scheme other than https, userinfo, port, query or fragment",
        ));
    }
    let canonical = parsed.as_str();
    if canonical != PRODUCTION_BASE_URL && canonical != SANDBOX_BASE_URL {
        return Err(configuration(
            "Deel base_url must normalize to https://api.letsdeel.com/rest or https://api-staging.letsdeel.com/rest",
        ));
    }
    Ok(canonical.to_string())
}

/// Reads the `api_token` credential. Missing, blank or malformed tokens are a
/// configuration error whose detail never includes the token value.
fn resolve_token(ctx: &ProviderContext) -> Result<String, ProviderError> {
    let Some(raw) = ctx.credentials.get("api_token") else {
        return Err(configuration(
            "Deel connection requires an api_token credential",
        ));
    };
    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(configuration(
            "Deel api_token is blank or contains control characters or whitespace",
        ));
    }
    if raw.len() > MAX_TOKEN_BYTES || !raw.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(configuration(
            "Deel api_token must be printable ASCII without spaces",
        ));
    }
    Ok(raw.to_string())
}

struct DeelTarget {
    base_url: String,
    token: String,
    fixture_mode: Option<String>,
}

fn resolve_target(ctx: &ProviderContext) -> Result<DeelTarget, ProviderError> {
    Ok(DeelTarget {
        base_url: resolve_base_url(ctx.base_url.as_deref())?,
        token: resolve_token(ctx)?,
        fixture_mode: ctx
            .settings
            .get("fixture_mode")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeelMethod {
    Get,
    Post,
    Patch,
    Delete,
}

/// One outbound Deel HTTP request. Debug never renders the bearer token or the
/// request body.
#[derive(Clone)]
pub struct DeelRequest {
    pub method: DeelMethod,
    pub url: String,
    pub bearer_token: String,
    pub beta: bool,
    pub idempotency_key: Option<String>,
    pub body: Option<Vec<u8>>,
}

impl std::fmt::Debug for DeelRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeelRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("bearer_token", &"<redacted>")
            .field("beta", &self.beta)
            .field("idempotency_key", &self.idempotency_key)
            .field("body_len", &self.body.as_ref().map(Vec::len))
            .finish()
    }
}

/// One Deel HTTP response. Debug renders the body length only.
#[derive(Clone, PartialEq, Eq)]
pub struct DeelResponse {
    pub status: u16,
    pub retry_after_secs: Option<u64>,
    pub body: Vec<u8>,
}

impl std::fmt::Debug for DeelResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeelResponse")
            .field("status", &self.status)
            .field("retry_after_secs", &self.retry_after_secs)
            .field("body_len", &self.body.len())
            .finish()
    }
}

/// Injectable HTTP transport for the Deel adapter. Production uses
/// [`HttpDeelTransport`]; tests inject a scripted stub with no DNS or socket.
#[async_trait]
pub trait DeelTransport: Send + Sync {
    async fn send(&self, request: DeelRequest) -> Result<DeelResponse, ProviderError>;
}

/// Production transport: outbound-guard screening and pinning, explicit
/// connect/request timeouts, redirects refused, response bodies streamed and
/// capped, `Retry-After` parsed with a bounded cap.
#[derive(Debug, Default, Clone, Copy)]
pub struct HttpDeelTransport;

fn map_egress_denial(denial: core_domain::egress::EgressDenial) -> ProviderError {
    match denial {
        core_domain::egress::EgressDenial::Unresolved => ProviderError::Network {
            detail: "could not resolve the Deel API host".into(),
        },
        other => configuration(format!(
            "Deel API target refused by outbound policy: {}",
            other.as_str()
        )),
    }
}

fn map_reqwest_error(error: &reqwest::Error) -> ProviderError {
    let detail = if error.is_timeout() {
        "Deel request timed out"
    } else if error.is_connect() {
        "could not connect to the Deel API"
    } else if error.is_redirect() {
        "Deel redirect was refused"
    } else if error.is_body() || error.is_decode() {
        "Deel response could not be read"
    } else {
        "network error while contacting the Deel API"
    };
    ProviderError::Network {
        detail: detail.into(),
    }
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(|secs| secs.min(MAX_RETRY_AFTER_SECS))
}

#[async_trait]
impl DeelTransport for HttpDeelTransport {
    async fn send(&self, request: DeelRequest) -> Result<DeelResponse, ProviderError> {
        let guarded = outbound::guard(&request.url)
            .await
            .map_err(map_egress_denial)?;
        let client = guarded
            .client_with_timeouts(
                Duration::from_secs(core_payroll::DEFAULT_CONNECT_TIMEOUT_SECS),
                Duration::from_secs(core_payroll::DEFAULT_REQUEST_TIMEOUT_SECS),
            )
            .map_err(map_egress_denial)?;
        let mut builder = match request.method {
            DeelMethod::Get => client.get(guarded.url()),
            DeelMethod::Post => client.post(guarded.url()),
            DeelMethod::Patch => client.patch(guarded.url()),
            DeelMethod::Delete => client.delete(guarded.url()),
        };
        builder = builder
            .bearer_auth(&request.bearer_token)
            .header("X-Beta", if request.beta { "true" } else { "false" });
        if let Some(key) = request.idempotency_key.as_deref() {
            builder = builder.header("Idempotency-Key", key);
        }
        if let Some(body) = request.body {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let mut response = builder.send().await.map_err(|e| map_reqwest_error(&e))?;
        let status = response.status().as_u16();
        if outbound::is_redirect(status) {
            return Err(unavailable(format!(
                "Deel returned HTTP {status} redirect, which is not followed"
            )));
        }
        let retry_after_secs = parse_retry_after(response.headers());
        let mut body: Vec<u8> = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                        return Err(unavailable(format!(
                            "Deel response exceeded the {MAX_RESPONSE_BYTES}-byte limit"
                        )));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(error) => return Err(map_reqwest_error(&error)),
            }
        }
        Ok(DeelResponse {
            status,
            retry_after_secs,
            body,
        })
    }
}

/// Deterministic local transport for development stacks when a connection's
/// `settings.fixture_mode` is `succeed` and `dev_tools` is enabled. It makes
/// no network call; production builds never select it.
#[derive(Debug, Default, Clone, Copy)]
struct DevStubDeelTransport;

#[async_trait]
impl DeelTransport for DevStubDeelTransport {
    async fn send(&self, request: DeelRequest) -> Result<DeelResponse, ProviderError> {
        let parsed = url::Url::parse(&request.url)
            .map_err(|_| configuration("Deel stub transport received an invalid URL"))?;
        let path = parsed.path().to_string();
        let json = |status: u16, value: Value| DeelResponse {
            status,
            retry_after_secs: None,
            body: serde_json::to_vec(&value).unwrap_or_default(),
        };
        match (request.method, path.as_str()) {
            (DeelMethod::Get, "/rest/contracts") => Ok(DeelResponse {
                status: 200,
                retry_after_secs: None,
                body: br#"{"data":[],"organization":{"id":"org-deel-stub","name":"Deel stub organization"}}"#.to_vec(),
            }),
            (DeelMethod::Get, path) if path.starts_with("/rest/contracts/") => {
                let contract_id = path.trim_start_matches("/rest/contracts/");
                Ok(json(
                    200,
                    serde_json::json!({
                        "data": {
                            "id": contract_id,
                            "type": "hris_direct_employee",
                            "status": "active"
                        }
                    }),
                ))
            }
            (DeelMethod::Post, "/rest/time-tracking/shifts") => {
                let seed = request.idempotency_key.clone().unwrap_or_else(|| {
                    request
                        .body
                        .as_ref()
                        .map(|bytes| String::from_utf8_lossy(bytes).to_string())
                        .unwrap_or_default()
                });
                let digest = hex::encode(Sha256::digest(seed.as_bytes()));
                let shift_id = format!("stub-{}", &digest[..24]);
                Ok(json(
                    201,
                    serde_json::json!({
                        "data": { "id": shift_id, "status": "APPROVED" }
                    }),
                ))
            }
            (DeelMethod::Patch, path) if path.starts_with("/rest/time-tracking/shifts/") => {
                let shift_id = path.trim_start_matches("/rest/time-tracking/shifts/");
                Ok(json(
                    200,
                    serde_json::json!({
                        "data": { "id": shift_id, "status": "APPROVED" }
                    }),
                ))
            }
            (DeelMethod::Get, path) if path.starts_with("/rest/time-tracking/shifts/") => {
                let shift_id = path.trim_start_matches("/rest/time-tracking/shifts/");
                Ok(json(
                    200,
                    serde_json::json!({
                        "data": { "id": shift_id, "status": "APPROVED" }
                    }),
                ))
            }
            (DeelMethod::Delete, path) if path.starts_with("/rest/time-tracking/shifts/") => {
                let shift_id = path.trim_start_matches("/rest/time-tracking/shifts/");
                Ok(json(
                    200,
                    serde_json::json!({ "data": { "id": shift_id, "deleted": true } }),
                ))
            }
            _ => Ok(json(
                404,
                serde_json::json!({"errors":[{"code":"NOT_FOUND","message":"Deel stub route not found"}]}),
            )),
        }
    }
}

/// The built-in Deel payroll provider.
pub struct DeelProvider {
    transport: Arc<dyn DeelTransport>,
    dev_tools: bool,
}

impl DeelProvider {
    /// Production constructor with the guarded HTTP transport.
    pub fn new() -> Self {
        Self::new_with_dev_tools(false)
    }

    fn new_with_dev_tools(dev_tools: bool) -> Self {
        Self {
            transport: Arc::new(HttpDeelTransport),
            dev_tools,
        }
    }

    #[cfg(test)]
    fn with_transport(transport: Arc<dyn DeelTransport>) -> Self {
        Self {
            transport,
            dev_tools: false,
        }
    }

    async fn send_target(
        &self,
        target: &DeelTarget,
        method: DeelMethod,
        path: &str,
        body: Option<Vec<u8>>,
        idempotency_key: Option<&str>,
    ) -> Result<DeelResponse, ProviderError> {
        let request = DeelRequest {
            method,
            url: format!("{}{}", target.base_url, path),
            bearer_token: target.token.clone(),
            beta: true,
            idempotency_key: idempotency_key.map(str::to_string),
            body,
        };
        let response = if self.dev_tools && target.fixture_mode.as_deref() == Some("succeed") {
            DevStubDeelTransport.send(request).await?
        } else {
            self.transport.send(request).await?
        };
        if outbound::is_redirect(response.status) {
            return Err(unavailable(format!(
                "Deel returned HTTP {} redirect, which is not followed",
                response.status
            )));
        }
        if response.body.len() > MAX_RESPONSE_BYTES {
            return Err(unavailable(format!(
                "Deel response exceeded the {MAX_RESPONSE_BYTES}-byte limit"
            )));
        }
        let body = redact_secret_bytes(response.body, &target.token);
        Ok(DeelResponse {
            body: redact_json_body(body, &target.token),
            ..response
        })
    }

    async fn compensate(&self, target: &DeelTarget, created: &[String]) -> Option<String> {
        if created.is_empty() {
            return None;
        }
        let mut failures: Vec<String> = Vec::new();
        for shift_id in created.iter().rev() {
            let path = format!("/time-tracking/shifts/{shift_id}");
            match self
                .send_target(target, DeelMethod::Delete, &path, None, None)
                .await
            {
                Ok(response) => match response.status {
                    200 | 204 | 404 => {}
                    202 => failures.push(format!(
                        "delete {shift_id} returned HTTP 202 (deletion pending, not confirmed)"
                    )),
                    status => failures.push(format!(
                        "delete {shift_id} failed: {}",
                        response_summary(&DeelResponse { status, ..response })
                    )),
                },
                Err(error) => failures.push(format!(
                    "delete {shift_id} failed: {}",
                    provider_error_text(&error)
                )),
            }
        }
        if failures.is_empty() {
            None
        } else {
            Some(failures.join("; "))
        }
    }

    async fn fail_after(
        &self,
        target: &DeelTarget,
        created: &[String],
        context: &str,
        original: ProviderError,
        force_uncertain: bool,
    ) -> ProviderError {
        let uncertain = force_uncertain || original.acceptance_unknown();
        let context = bound_detail(context, 800);
        // On an uncertain outcome, keep every accepted shift. Deel caches the
        // successful create response for its idempotency key, so deleting a
        // shift here would let a same-run resend replay that cached success
        // for a shift that no longer exists. Retaining the shifts lets the
        // resend reuse the same keys and resume the batch. Only a definitive
        // rejection compensates by deleting already-created shifts.
        if uncertain {
            let detail = bound_detail(
                &format!("{context}; {}", provider_error_text(&original)),
                MAX_ERROR_DETAIL_CHARS,
            );
            return match original {
                ProviderError::Network { .. } => ProviderError::Network { detail },
                _ => ProviderError::Unavailable {
                    detail: Some(detail),
                },
            };
        }
        match self.compensate(target, created).await {
            None => original,
            Some(compensation) => {
                let detail = bound_detail(
                    &format!(
                        "{context}; original failure {}; compensation failed: {compensation}",
                        provider_error_text(&original)
                    ),
                    MAX_ERROR_DETAIL_CHARS,
                );
                ProviderError::Unavailable {
                    detail: Some(detail),
                }
            }
        }
    }
}

impl Default for DeelProvider {
    fn default() -> Self {
        Self::new()
    }
}

fn provider_error_text(error: &ProviderError) -> String {
    match error.detail() {
        Some(detail) if !detail.is_empty() => format!("{}: {}", error.code(), detail),
        _ => error.code().to_string(),
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn deel_error_entries(response: &DeelResponse) -> Vec<Value> {
    if response.body.is_empty() {
        return Vec::new();
    }
    match serde_json::from_slice::<Value>(&response.body) {
        Ok(Value::Object(map)) => match map.get("errors") {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn format_deel_error_entry(entry: &Value) -> String {
    if let Value::Object(object) = entry {
        let mut parts: Vec<String> = Vec::new();
        for key in ["code", "message", "field", "details"] {
            if let Some(value) = object.get(key) {
                if !value.is_null() {
                    parts.push(format!("{key}={}", value_text(value)));
                }
            }
        }
        if !parts.is_empty() {
            return parts.join(" ");
        }
    }
    value_text(entry)
}

/// Deel's own error fields (`code`, `message`, `field`, `details`) preserved
/// in order, bounded by the caller. Falls back to the bounded raw body when
/// the response is not the documented error envelope.
fn deel_error_detail(response: &DeelResponse) -> String {
    let entries = deel_error_entries(response);
    let pieces: Vec<String> = entries
        .iter()
        .map(format_deel_error_entry)
        .filter(|piece| !piece.trim().is_empty())
        .collect();
    if !pieces.is_empty() {
        return pieces.join("; ");
    }
    if response.body.is_empty() {
        return String::new();
    }
    let raw = String::from_utf8_lossy(&response.body);
    raw.trim().to_string()
}

fn response_summary(response: &DeelResponse) -> String {
    let vendor = deel_error_detail(response);
    if vendor.is_empty() {
        format!("Deel returned HTTP {}", response.status)
    } else {
        format!("Deel returned HTTP {}: {vendor}", response.status)
    }
}

fn response_error_codes(response: &DeelResponse) -> Vec<String> {
    deel_error_entries(response)
        .iter()
        .filter_map(|entry| entry.get("code").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

fn map_deel_error(response: &DeelResponse) -> ProviderError {
    let status = response.status;
    let detail = bound_detail(&response_summary(response), MAX_ERROR_DETAIL_CHARS);
    let retry_after = response
        .retry_after_secs
        .map(|secs| secs.min(MAX_RETRY_AFTER_SECS));
    match status {
        400 | 422 => ProviderError::Validation {
            detail: Some(detail),
        },
        401 | 403 => ProviderError::Auth {
            detail: Some(detail),
        },
        404 => ProviderError::Rejected {
            detail: Some(detail),
        },
        409 => {
            let codes = response_error_codes(response);
            let idempotency_conflict = codes.iter().any(|code| {
                code.as_str() == "IDEMPOTENCY_CONFLICT" || code.as_str() == "IDEMPOTENCY_KEY_REUSED"
            });
            if idempotency_conflict && retry_after.is_some() {
                ProviderError::RateLimited {
                    retry_after_secs: retry_after,
                    detail: Some(detail),
                }
            } else if idempotency_conflict {
                ProviderError::Validation {
                    detail: Some(detail),
                }
            } else {
                ProviderError::Rejected {
                    detail: Some(detail),
                }
            }
        }
        429 => ProviderError::RateLimited {
            retry_after_secs: retry_after,
            detail: Some(detail),
        },
        300..=399 => ProviderError::Unavailable {
            detail: Some(detail),
        },
        500..=599 => ProviderError::Unavailable {
            detail: Some(detail),
        },
        400..=499 => ProviderError::Rejected {
            detail: Some(detail),
        },
        _ => ProviderError::Unavailable {
            detail: Some(detail),
        },
    }
}

fn ensure_success(response: DeelResponse) -> Result<DeelResponse, ProviderError> {
    if (200..300).contains(&response.status) {
        Ok(response)
    } else {
        Err(map_deel_error(&response))
    }
}

fn decode_json_object(response: &DeelResponse, context: &str) -> Result<Value, ProviderError> {
    if response.body.is_empty() {
        return Err(unavailable(format!(
            "Deel returned an empty {context} response"
        )));
    }
    let value: Value = serde_json::from_slice(&response.body).map_err(|_| {
        unavailable(format!(
            "Deel returned malformed JSON for the {context} response"
        ))
    })?;
    if !value.is_object() {
        return Err(unavailable(format!(
            "Deel returned a non-object JSON {context} response"
        )));
    }
    Ok(value)
}

fn sanitize_account_part(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return None;
    }
    let bounded: String = trimmed.chars().take(120).collect();
    if bounded.is_empty() {
        None
    } else {
        Some(bounded)
    }
}

fn account_from_organization(organization: &Value) -> Option<String> {
    let name = organization
        .get("name")
        .and_then(Value::as_str)
        .and_then(sanitize_account_part);
    let id = match organization.get("id") {
        Some(Value::String(text)) => sanitize_account_part(text),
        Some(Value::Number(number)) => sanitize_account_part(&number.to_string()),
        _ => None,
    };
    match (name, id) {
        (Some(name), Some(id)) => Some(format!("{name} ({id})")),
        (Some(name), None) => Some(name),
        (None, Some(id)) => Some(id),
        (None, None) => None,
    }
}

/// Extracts an account identity only from safe, non-secret organization
/// values Deel might include in a response.
fn extract_account(value: &Value) -> Option<String> {
    if let Some(organization) = value.get("organization") {
        if let Some(account) = account_from_organization(organization) {
            return Some(bound_detail(&account, MAX_ACCOUNT_CHARS));
        }
    }
    if let Some(data) = value.get("data") {
        if let Some(organization) = data.get("organization") {
            if let Some(account) = account_from_organization(organization) {
                return Some(bound_detail(&account, MAX_ACCOUNT_CHARS));
            }
        }
        if let Some(first) = data.as_array().and_then(|items| items.first()) {
            if let Some(organization) = first.get("organization") {
                if let Some(account) = account_from_organization(organization) {
                    return Some(bound_detail(&account, MAX_ACCOUNT_CHARS));
                }
            }
        }
    }
    let name = value
        .get("organization_name")
        .and_then(Value::as_str)
        .and_then(sanitize_account_part);
    let id = value
        .get("organization_id")
        .and_then(Value::as_str)
        .and_then(sanitize_account_part);
    let account = match (name, id) {
        (Some(name), Some(id)) => Some(format!("{name} ({id})")),
        (Some(name), None) => Some(name),
        (None, Some(id)) => Some(id),
        (None, None) => None,
    };
    account.map(|value| bound_detail(&value, MAX_ACCOUNT_CHARS))
}

fn contract_type_supported(kind: &str) -> bool {
    SUPPORTED_CONTRACT_TYPES
        .iter()
        .any(|supported| kind.eq_ignore_ascii_case(supported))
}

fn worker_label(worker: &WorkerMapping) -> String {
    match worker
        .provider_display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => format!("{} ({})", bound_detail(name, 80), worker.user_id),
        None => worker.user_id.to_string(),
    }
}

struct IssueCollector {
    issues: Vec<String>,
    dropped: usize,
    total: usize,
}

impl IssueCollector {
    fn new() -> Self {
        Self {
            issues: Vec::new(),
            dropped: 0,
            total: 0,
        }
    }

    fn add(&mut self, issue: String) {
        self.total += 1;
        if self.issues.len() < MAX_ISSUE_COUNT {
            self.issues
                .push(bound_detail(issue.trim(), MAX_ISSUE_CHARS));
        } else {
            self.dropped += 1;
        }
    }

    fn finish(mut self) -> Vec<String> {
        if self.dropped > 0 {
            self.issues.push(format!(
                "{} additional mapping issue(s) were omitted; {} total issue(s) found (first {} itemised)",
                self.dropped, self.total, MAX_ISSUE_COUNT
            ));
        }
        self.issues
    }
}

fn local_mapping_issues(req: &MappingValidationRequest) -> Vec<String> {
    let mut collector = IssueCollector::new();
    let mut contracts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for worker in &req.workers {
        let label = worker_label(worker);
        let raw = worker.provider_worker_id.trim();
        match validate_contract_id(raw) {
            Ok(()) => {
                contracts.entry(raw.to_string()).or_default().push(label);
            }
            Err(reason) => {
                let shown = bound_detail(raw, 160);
                collector.add(format!(
                    "worker {label} has an invalid Deel contract ID {shown:?}: {reason}"
                ));
            }
        }
    }
    for (contract_id, labels) in contracts {
        if labels.len() > 1 {
            collector.add(format!(
                "Deel contract ID {contract_id} is mapped to {} workers: {}",
                labels.len(),
                labels.join(", ")
            ));
        }
    }
    let mut seen_sources: BTreeSet<String> = BTreeSet::new();
    for code in &req.pay_codes {
        let source = code.source_key.trim();
        if source.is_empty() {
            collector.add("a pay code mapping has an empty Marula source key".into());
        } else if !seen_sources.insert(source.to_string()) {
            collector.add(format!(
                "Marula pay code {:?} is mapped more than once",
                bound_detail(source, 160)
            ));
        }
        let shift_type = code.provider_pay_code.trim();
        let source_label = if source.is_empty() {
            "<empty>".to_string()
        } else {
            bound_detail(source, 160)
        };
        if shift_type.is_empty() {
            collector.add(format!(
                "pay code {source_label} has an empty Deel shift type"
            ));
        } else if !DEEL_SHIFT_TYPES.contains(&shift_type) {
            collector.add(format!(
                "pay code {source_label} maps to unsupported Deel shift type {:?}; allowed shift types: {}",
                bound_detail(shift_type, 120),
                DEEL_SHIFT_TYPES.join(", ")
            ));
        }
    }
    collector.finish()
}

/// One grouped, sorted shift ready for the artifact and submission.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlannedShift {
    contract_id: String,
    date: NaiveDate,
    shift_type: String,
    minutes: i64,
    hundredths: i64,
}

fn hours_hundredths(minutes: i64) -> Option<i64> {
    if minutes < 0 {
        return None;
    }
    minutes
        .checked_mul(100)
        .and_then(|value| value.checked_add(30))
        .map(|value| value / 60)
}

fn decimal_hours(hundredths: i64) -> String {
    let whole = hundredths / 100;
    let frac = hundredths % 100;
    if frac == 0 {
        format!("{whole}")
    } else if frac % 10 == 0 {
        format!("{whole}.{}", frac / 10)
    } else {
        format!("{whole}.{frac:02}")
    }
}

fn build_plan(
    dataset: &PayrollDataset,
    workers: &[WorkerMapping],
    pay_codes: &[PayCodeMapping],
) -> Result<Vec<PlannedShift>, ProviderError> {
    let mut worker_map: BTreeMap<Uuid, String> = BTreeMap::new();
    for worker in workers {
        let raw = worker.provider_worker_id.trim();
        validate_contract_id(raw).map_err(|reason| {
            validation(format!(
                "worker {} has an invalid Deel contract ID: {reason}",
                worker.user_id
            ))
        })?;
        if worker_map.insert(worker.user_id, raw.to_string()).is_some() {
            return Err(validation(format!(
                "worker {} has more than one Deel contract mapping",
                worker.user_id
            )));
        }
    }
    let mut code_map: BTreeMap<String, String> = BTreeMap::new();
    for code in pay_codes {
        let source = code.source_key.trim();
        if source.is_empty() {
            return Err(validation(
                "a pay code mapping has an empty Marula source key",
            ));
        }
        let shift_type = code.provider_pay_code.trim();
        if !DEEL_SHIFT_TYPES.contains(&shift_type) {
            return Err(validation(format!(
                "pay code {source} maps to unsupported Deel shift type {shift_type:?}; allowed shift types: {}",
                DEEL_SHIFT_TYPES.join(", ")
            )));
        }
        if code_map
            .insert(source.to_string(), shift_type.to_string())
            .is_some()
        {
            return Err(validation(format!(
                "Marula pay code {source} is mapped more than once"
            )));
        }
    }
    let mut groups: BTreeMap<(String, NaiveDate, String), i64> = BTreeMap::new();
    for entry in &dataset.entries {
        let Some(contract_id) = worker_map.get(&entry.worker_id) else {
            return Err(validation(format!(
                "missing Deel contract mapping for worker {}",
                entry.worker_id
            )));
        };
        let Some(shift_type) = code_map.get(entry.pay_code_key.as_str()) else {
            return Err(validation(format!(
                "missing Deel shift type mapping for pay code {:?}",
                entry.pay_code_key
            )));
        };
        if entry.minutes < 0 {
            return Err(validation(format!(
                "entry {} has negative approved minutes",
                entry.entry_id
            )));
        }
        let key = (contract_id.clone(), entry.work_date, shift_type.clone());
        let total = groups.entry(key).or_insert(0);
        *total = total.checked_add(entry.minutes).ok_or_else(|| {
            validation(format!(
                "approved minutes overflow while grouping worker {}",
                entry.worker_id
            ))
        })?;
    }
    let mut plan: Vec<PlannedShift> = Vec::new();
    for ((contract_id, date, shift_type), minutes) in groups {
        if minutes == 0 {
            continue;
        }
        let hundredths = hours_hundredths(minutes).ok_or_else(|| {
            validation(format!(
                "approved minutes overflow for contract {contract_id} on {date}"
            ))
        })?;
        plan.push(PlannedShift {
            contract_id,
            date,
            shift_type,
            minutes,
            hundredths,
        });
    }
    if plan.len() > MAX_SHIFTS {
        return Err(validation(format!(
            "Deel export has {} shifts, above the {MAX_SHIFTS}-shift cap",
            plan.len()
        )));
    }
    Ok(plan)
}

fn shift_description(shift: &PlannedShift) -> String {
    format!("Marula approved time {} {}", shift.date, shift.shift_type)
}

fn push_json_string(out: &mut String, value: &str) -> Result<(), ProviderError> {
    let encoded = serde_json::to_string(value)
        .map_err(|_| validation("could not serialize the Deel request plan JSON"))?;
    out.push_str(&encoded);
    Ok(())
}

/// Exact compact request body for one shift:
/// `{"data":{"contract_id":...,"date":...,"type":...,"worked_hours":...,
/// "timezone":...,"status":"APPROVED","description":...}}`.
fn render_shift_body(shift: &PlannedShift, timezone: &str) -> Result<String, ProviderError> {
    let mut out = String::from("{\"data\":{");
    out.push_str("\"contract_id\":");
    push_json_string(&mut out, &shift.contract_id)?;
    out.push_str(",\"date\":");
    push_json_string(&mut out, &shift.date.to_string())?;
    out.push_str(",\"type\":");
    push_json_string(&mut out, &shift.shift_type)?;
    out.push_str(",\"worked_hours\":");
    out.push_str(&decimal_hours(shift.hundredths));
    out.push_str(",\"timezone\":");
    push_json_string(&mut out, timezone)?;
    out.push_str(",\"status\":\"APPROVED\",\"description\":");
    push_json_string(&mut out, &shift_description(shift))?;
    out.push_str("}}");
    Ok(out)
}

fn render_artifact_with_limit(
    plan: &[PlannedShift],
    dataset: &PayrollDataset,
    max_bytes: usize,
) -> Result<Vec<u8>, ProviderError> {
    if plan.len() > MAX_SHIFTS {
        return Err(validation(format!(
            "Deel export has {} shifts, above the {MAX_SHIFTS}-shift cap",
            plan.len()
        )));
    }
    let timezone = &dataset.period.timezone;
    let mut out = String::new();
    out.push_str("{\"provider\":\"deel\",\"api_version\":\"");
    out.push_str(DEEL_API_VERSION);
    out.push_str("\",\"period\":{\"from\":");
    push_json_string(&mut out, &dataset.period.from.to_string())?;
    out.push_str(",\"to\":");
    push_json_string(&mut out, &dataset.period.to.to_string())?;
    out.push_str(",\"timezone\":");
    push_json_string(&mut out, timezone)?;
    out.push_str("},\"requests\":[");
    for (index, shift) in plan.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&render_shift_body(shift, timezone)?);
    }
    out.push_str("]}\n");
    let bytes = out.into_bytes();
    if bytes.len() > max_bytes {
        return Err(validation(format!(
            "Deel artifact is {} bytes, above the {max_bytes}-byte cap",
            bytes.len()
        )));
    }
    Ok(bytes)
}

fn shift_key(shift: &PlannedShift) -> String {
    format!("{}|{}|{}", shift.contract_id, shift.date, shift.shift_type)
}

fn derive_idempotency_key(run_key: &str, shift_key: &str, purpose: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(run_key.as_bytes());
    hasher.update(b"|");
    hasher.update(shift_key.as_bytes());
    hasher.update(b"|");
    hasher.update(purpose.as_bytes());
    let hex = hex::encode(hasher.finalize());
    let prefix: String = hex.chars().take(48).collect();
    format!("deel-{prefix}")
}

/// Strictly parses the comma-separated shift IDs stored as `provider_reference`.
fn parse_provider_reference(reference: &str) -> Result<Vec<String>, ProviderError> {
    if reference.is_empty() {
        return Err(validation("Deel provider reference is empty"));
    }
    if reference.len() > MAX_PROVIDER_REFERENCE_BYTES {
        return Err(validation(format!(
            "Deel provider reference exceeds {MAX_PROVIDER_REFERENCE_BYTES} bytes"
        )));
    }
    let parts: Vec<&str> = reference.split(',').collect();
    if parts.len() > MAX_SHIFTS {
        return Err(validation(format!(
            "Deel provider reference lists {} shift IDs, above the {MAX_SHIFTS}-shift cap",
            parts.len()
        )));
    }
    let mut ids: Vec<String> = Vec::with_capacity(parts.len());
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for part in parts {
        if part.is_empty() {
            return Err(validation(
                "Deel provider reference contains an empty shift ID",
            ));
        }
        validate_shift_id(part).map_err(|reason| {
            validation(format!(
                "Deel provider reference contains an invalid shift ID: {reason}"
            ))
        })?;
        if !seen.insert(part) {
            return Err(validation(format!(
                "Deel provider reference repeats shift ID {part}"
            )));
        }
        ids.push(part.to_string());
    }
    Ok(ids)
}

#[async_trait]
impl PayrollProvider for DeelProvider {
    fn key(&self) -> &str {
        PROVIDER_KEY
    }

    fn display_name(&self) -> &str {
        "Deel"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            handoff: HandoffMode::ApiSubmission,
            supports_connection_test: true,
            supports_mapping_validation: true,
            supports_status_reconciliation: true,
            supports_worker_refresh: false,
        }
    }

    async fn test_connection(
        &self,
        ctx: &ProviderContext,
    ) -> Result<ConnectionTestResult, ProviderError> {
        let target = resolve_target(ctx)?;
        let response = self
            .send_target(&target, DeelMethod::Get, "/contracts?limit=1", None, None)
            .await?;
        let response = ensure_success(response)?;
        let value = decode_json_object(&response, "contracts")?;
        let account = extract_account(&value);
        let detail = match &account {
            Some(account) => format!("Deel API accepted api_token for account {account}"),
            None => "Deel API accepted api_token".to_string(),
        };
        Ok(ConnectionTestResult {
            ok: true,
            detail: bound_detail(&detail, MAX_ERROR_DETAIL_CHARS),
            account,
        })
    }

    async fn validate_mappings(
        &self,
        ctx: &ProviderContext,
        req: &MappingValidationRequest,
    ) -> Result<MappingValidationResult, ProviderError> {
        let local_issues = local_mapping_issues(req);
        if !local_issues.is_empty() {
            return Ok(MappingValidationResult {
                ok: false,
                issues: local_issues,
            });
        }
        let target = resolve_target(ctx)?;
        let mut worker_by_contract: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for worker in &req.workers {
            worker_by_contract
                .entry(worker.provider_worker_id.trim().to_string())
                .or_default()
                .push(worker_label(worker));
        }
        let mut collector = IssueCollector::new();
        for (contract_id, labels) in worker_by_contract {
            let workers = labels.join(", ");
            let path = format!("/contracts/{contract_id}");
            let response = self
                .send_target(&target, DeelMethod::Get, &path, None, None)
                .await?;
            if response.status == 404 {
                let vendor = deel_error_detail(&response);
                let message = if vendor.is_empty() {
                    format!(
                        "Deel contract {contract_id} for worker {workers} was not found (HTTP 404)"
                    )
                } else {
                    format!(
                        "Deel contract {contract_id} for worker {workers} was not found (HTTP 404): {vendor}"
                    )
                };
                collector.add(message);
                continue;
            }
            let response = ensure_success(response)?;
            let value = decode_json_object(&response, "contract")?;
            let Some(data) = value.get("data").and_then(Value::as_object) else {
                return Err(unavailable(format!(
                    "Deel contract response for {contract_id} is missing the data object"
                )));
            };
            match data.get("status").and_then(Value::as_str) {
                Some(status) if status.eq_ignore_ascii_case("terminated") => {
                    collector.add(format!(
                        "Deel contract {contract_id} for worker {workers} is terminated (status {:?})",
                        bound_detail(status, 80)
                    ));
                    continue;
                }
                Some(_) => {}
                None => {
                    collector.add(format!(
                        "Deel contract {contract_id} for worker {workers} has no status in the Deel contract response"
                    ));
                }
            }
            match data.get("type").and_then(Value::as_str) {
                None => collector.add(format!(
                    "Deel contract {contract_id} for worker {workers} has no contract type in the Deel contract response"
                )),
                Some(kind) if contract_type_supported(kind) => {}
                Some(kind) if kind.eq_ignore_ascii_case("pay_as_you_go_time_based") => {
                    collector.add(format!(
                        "Deel contract {contract_id} for worker {workers} has type pay_as_you_go_time_based, which is read-only: the Time Tracking Shifts API cannot record, correct or remove shifts on a pay-as-you-go contract"
                    ));
                }
                Some(kind) => collector.add(format!(
                    "Deel contract {contract_id} for worker {workers} has unsupported contract type {:?}; supported contract types: {}",
                    bound_detail(kind, 80),
                    SUPPORTED_CONTRACT_TYPES.join(", ")
                )),
            }
        }
        let issues = collector.finish();
        Ok(MappingValidationResult {
            ok: issues.is_empty(),
            issues,
        })
    }

    async fn generate_artifact(
        &self,
        _ctx: &ProviderContext,
        req: &ArtifactRequest<'_>,
    ) -> Result<GeneratedArtifact, ProviderError> {
        req.dataset
            .period
            .validate()
            .map_err(|error| validation(format!("invalid payroll period: {error}")))?;
        let plan = build_plan(req.dataset, req.workers, req.pay_codes)?;
        let bytes = render_artifact_with_limit(&plan, req.dataset, MAX_ARTIFACT_BYTES)?;
        let filename = format!(
            "deel-payroll-{}-to-{}.json",
            req.dataset.period.from, req.dataset.period.to
        );
        Ok(GeneratedArtifact {
            filename,
            content_type: "application/json".into(),
            sha256: artifact_sha256(&bytes),
            bytes,
        })
    }

    async fn submit(
        &self,
        ctx: &ProviderContext,
        req: &SubmissionRequest<'_>,
    ) -> Result<SubmissionReceipt, ProviderError> {
        if req.idempotency_key.trim().is_empty() {
            return Err(validation(
                "a Deel submission requires a non-empty idempotency key",
            ));
        }
        let plan = build_plan(req.dataset, req.workers, req.pay_codes)?;
        if plan.is_empty() {
            return Err(validation(
                "the Deel export contains no approved shifts to submit",
            ));
        }
        let timezone = req.dataset.period.timezone.as_str();
        let mut bodies: Vec<Vec<u8>> = Vec::with_capacity(plan.len());
        for shift in &plan {
            bodies.push(render_shift_body(shift, timezone)?.into_bytes());
        }
        let target = resolve_target(ctx)?;
        let total = plan.len();
        let mut created: Vec<String> = Vec::with_capacity(total);
        for (index, shift) in plan.iter().enumerate() {
            let body = match bodies.get(index) {
                Some(body) => body.clone(),
                None => {
                    return Err(validation("Deel submission plan is inconsistent"));
                }
            };
            let key = shift_key(shift);
            let post_key = derive_idempotency_key(req.idempotency_key, &key, "post");
            let context = format!(
                "Deel submission failed at shift {}/{} (contract {}, date {}, type {})",
                index + 1,
                total,
                shift.contract_id,
                shift.date,
                shift.shift_type
            );
            let response = match self
                .send_target(
                    &target,
                    DeelMethod::Post,
                    "/time-tracking/shifts",
                    Some(body),
                    Some(&post_key),
                )
                .await
            {
                Ok(response) => response,
                Err(error) => {
                    return Err(self
                        .fail_after(&target, &created, &context, error, false)
                        .await);
                }
            };
            if !(200..300).contains(&response.status) {
                let idempotency_conflict = response.status == 409
                    && response_error_codes(&response).iter().any(|code| {
                        code == "IDEMPOTENCY_CONFLICT" || code == "IDEMPOTENCY_KEY_REUSED"
                    });
                let error = map_deel_error(&response);
                return Err(self
                    .fail_after(&target, &created, &context, error, idempotency_conflict)
                    .await);
            }
            let value = match decode_json_object(&response, "created shift") {
                Ok(value) => value,
                Err(error) => {
                    return Err(self
                        .fail_after(&target, &created, &context, error, true)
                        .await);
                }
            };
            let Some(data) = value.get("data").and_then(Value::as_object) else {
                let error =
                    unavailable("Deel returned a created shift response without a data object");
                return Err(self
                    .fail_after(&target, &created, &context, error, true)
                    .await);
            };
            let shift_id = match data.get("id").and_then(Value::as_str) {
                Some(id) => match validate_shift_id(id) {
                    Ok(()) => id.to_string(),
                    Err(_) => {
                        let error =
                            unavailable("Deel returned a created shift ID that is not path-safe");
                        return Err(self
                            .fail_after(&target, &created, &context, error, true)
                            .await);
                    }
                },
                None => {
                    let error =
                        unavailable("Deel returned a created shift response without a shift ID");
                    return Err(self
                        .fail_after(&target, &created, &context, error, true)
                        .await);
                }
            };
            created.push(shift_id.clone());
            let status = data
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if status.eq_ignore_ascii_case("APPROVED") {
                continue;
            }
            if status.eq_ignore_ascii_case("PENDING") {
                let patch_key = derive_idempotency_key(req.idempotency_key, &key, "approve");
                let patch_context = format!(
                    "Deel approval failed for shift {}/{} (shift ID {shift_id}, contract {}, date {}, type {})",
                    index + 1,
                    total,
                    shift.contract_id,
                    shift.date,
                    shift.shift_type
                );
                let path = format!("/time-tracking/shifts/{shift_id}");
                let patch_body = br#"{"data":{"status":"APPROVED"}}"#.to_vec();
                let patch_response = match self
                    .send_target(
                        &target,
                        DeelMethod::Patch,
                        &path,
                        Some(patch_body),
                        Some(&patch_key),
                    )
                    .await
                {
                    Ok(response) => response,
                    Err(error) => {
                        return Err(self
                            .fail_after(&target, &created, &patch_context, error, true)
                            .await);
                    }
                };
                if !(200..300).contains(&patch_response.status) {
                    let error = map_deel_error(&patch_response);
                    return Err(self
                        .fail_after(&target, &created, &patch_context, error, true)
                        .await);
                }
                let patch_value = match decode_json_object(&patch_response, "approved shift") {
                    Ok(value) => value,
                    Err(error) => {
                        return Err(self
                            .fail_after(&target, &created, &patch_context, error, true)
                            .await);
                    }
                };
                let patch_status = patch_value
                    .get("data")
                    .and_then(Value::as_object)
                    .and_then(|data| data.get("status"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if !patch_status.eq_ignore_ascii_case("APPROVED") {
                    // A cached POST or PATCH response can repeat PENDING even
                    // after the shift was approved in Deel. Read the current
                    // shift and accept it only when the read says APPROVED.
                    let verify_response = match self
                        .send_target(&target, DeelMethod::Get, &path, None, None)
                        .await
                    {
                        Ok(response) => response,
                        Err(error) => {
                            return Err(self
                                .fail_after(&target, &created, &patch_context, error, true)
                                .await);
                        }
                    };
                    let verified_status = if (200..300).contains(&verify_response.status) {
                        decode_json_object(&verify_response, "confirmed shift")
                            .ok()
                            .and_then(|value| {
                                value
                                    .get("data")
                                    .and_then(Value::as_object)
                                    .and_then(|data| data.get("status"))
                                    .and_then(Value::as_str)
                                    .map(|status| status.trim().to_string())
                            })
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    if verified_status.eq_ignore_ascii_case("APPROVED") {
                        continue;
                    }
                    let observed = if !verified_status.is_empty() {
                        format!("current status {:?}", bound_detail(&verified_status, 80))
                    } else {
                        format!("status check HTTP {}", verify_response.status)
                    };
                    let error = if patch_status.is_empty() {
                        unavailable(format!(
                            "Deel did not confirm an APPROVED status after the shift approval request ({observed})"
                        ))
                    } else {
                        unavailable(format!(
                            "Deel reported status {:?} after the shift approval request ({observed})",
                            bound_detail(patch_status, 80)
                        ))
                    };
                    return Err(self
                        .fail_after(&target, &created, &patch_context, error, true)
                        .await);
                }
                continue;
            }
            let error = unavailable(format!(
                "Deel returned unexpected shift status {:?} after creation",
                bound_detail(status, 80)
            ));
            return Err(self
                .fail_after(&target, &created, &context, error, true)
                .await);
        }
        let reference = created.join(",");
        if reference.len() > MAX_PROVIDER_REFERENCE_BYTES {
            return Err(unavailable(format!(
                "Deel shift reference is {} bytes, above the {MAX_PROVIDER_REFERENCE_BYTES}-byte cap",
                reference.len()
            )));
        }
        Ok(SubmissionReceipt {
            provider_reference: reference,
            status: "succeeded".into(),
            detail: Some(format!("recorded {} approved Deel shift(s)", created.len())),
        })
    }

    async fn fetch_status(
        &self,
        ctx: &ProviderContext,
        provider_reference: &str,
    ) -> Result<ProviderStatus, ProviderError> {
        let ids = parse_provider_reference(provider_reference)?;
        let target = resolve_target(ctx)?;
        let mut failed: Vec<String> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        let mut pending = 0usize;
        let total = ids.len();
        for id in &ids {
            let path = format!("/time-tracking/shifts/{id}");
            let response = self
                .send_target(&target, DeelMethod::Get, &path, None, None)
                .await?;
            if response.status == 404 {
                missing.push(id.clone());
                continue;
            }
            let response = ensure_success(response)?;
            let value = decode_json_object(&response, "shift")?;
            let Some(data) = value.get("data").and_then(Value::as_object) else {
                return Err(unavailable(format!(
                    "Deel shift response for {id} is missing the data object"
                )));
            };
            let Some(status) = data.get("status").and_then(Value::as_str).map(str::trim) else {
                return Err(unavailable(format!(
                    "Deel shift response for {id} has no status"
                )));
            };
            if status.eq_ignore_ascii_case("APPROVED") {
                continue;
            }
            if status.eq_ignore_ascii_case("PENDING") {
                pending += 1;
                continue;
            }
            let mut detail = format!("Deel shift {id} status is {}", bound_detail(status, 80));
            let reason = data
                .get("rejection_reason")
                .and_then(Value::as_str)
                .or_else(|| data.get("message").and_then(Value::as_str))
                .map(str::trim)
                .filter(|text| !text.is_empty());
            if let Some(reason) = reason {
                detail.push_str(": ");
                detail.push_str(&bound_detail(reason, 400));
            }
            failed.push(detail);
        }
        let state = if !failed.is_empty() {
            ProviderStatusState::Failed
        } else if !missing.is_empty() {
            ProviderStatusState::Unknown
        } else if pending > 0 {
            ProviderStatusState::Submitted
        } else {
            ProviderStatusState::Succeeded
        };
        let detail = if !failed.is_empty() {
            Some(bound_detail(&failed.join("; "), MAX_ERROR_DETAIL_CHARS))
        } else if !missing.is_empty() {
            Some(bound_detail(
                &format!("Deel shift(s) not found: {}", missing.join(", ")),
                MAX_ERROR_DETAIL_CHARS,
            ))
        } else if pending > 0 {
            Some(format!(
                "{pending} of {total} Deel shift(s) are still pending approval"
            ))
        } else {
            None
        };
        Ok(ProviderStatus {
            provider_reference: provider_reference.to_string(),
            state,
            detail,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::payroll_plugin as plugin;
    use chrono::{TimeZone as _, Utc};
    use core_payroll::dataset::PayEntryInput;
    use core_payroll::{assemble_dataset, EmployeeStatus, PayPeriod, ProviderContextCreds};
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    const GOLDEN: &[u8] = include_bytes!("../../tests/fixtures/payroll/deel-payroll.json");
    const GOLDEN_SHA256: &str = "012d37821a9801fe6223cf00bd264c31b1116faad0b1ea759bf49be010e09a6d";
    const TOKEN: &str = "deel-test-token-7f3a9c";

    type FetchStatusCase<'a> = (
        Vec<Result<DeelResponse, ProviderError>>,
        ProviderStatusState,
        Option<&'a str>,
    );

    struct StubTransport {
        responses: Mutex<VecDeque<Result<DeelResponse, ProviderError>>>,
        recorded: Mutex<Vec<DeelRequest>>,
    }

    impl StubTransport {
        fn new(responses: Vec<Result<DeelResponse, ProviderError>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                recorded: Mutex::new(Vec::new()),
            })
        }

        fn recorded(&self) -> Vec<DeelRequest> {
            self.recorded.lock().expect("stub recorded lock").clone()
        }

        fn request_count(&self) -> usize {
            self.recorded.lock().expect("stub recorded lock").len()
        }
    }

    #[async_trait]
    impl DeelTransport for StubTransport {
        async fn send(&self, request: DeelRequest) -> Result<DeelResponse, ProviderError> {
            self.recorded
                .lock()
                .expect("stub recorded lock")
                .push(request);
            let next = self
                .responses
                .lock()
                .expect("stub responses lock")
                .pop_front();
            match next {
                Some(result) => result,
                None => Err(configuration("stub transport has no scripted response")),
            }
        }
    }

    fn u(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("valid date")
    }

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, 0)
            .single()
            .expect("valid utc instant")
    }

    fn response(status: u16, body: Vec<u8>) -> DeelResponse {
        DeelResponse {
            status,
            retry_after_secs: None,
            body,
        }
    }

    fn json_response(status: u16, body: Value) -> DeelResponse {
        response(
            status,
            serde_json::to_vec(&body).expect("test json response"),
        )
    }

    fn with_retry_after(mut response: DeelResponse, secs: u64) -> DeelResponse {
        response.retry_after_secs = Some(secs);
        response
    }

    fn test_ctx(base_url: Option<&str>) -> ProviderContext {
        ProviderContext {
            connection_id: u(1),
            provider_key: PROVIDER_KEY.into(),
            base_url: base_url.map(str::to_string),
            settings: json!({}),
            credentials: ProviderContextCreds::from_pairs(&[("api_token", TOKEN)]),
        }
    }

    fn ctx_with_token(token: &str) -> ProviderContext {
        ProviderContext {
            connection_id: u(1),
            provider_key: PROVIDER_KEY.into(),
            base_url: None,
            settings: json!({}),
            credentials: ProviderContextCreds::from_pairs(&[("api_token", token)]),
        }
    }

    fn worker(user: u128, contract: &str) -> WorkerMapping {
        WorkerMapping {
            user_id: u(user),
            provider_worker_id: contract.into(),
            provider_display_name: None,
            provider_status: None,
            mapping_version: 1,
            updated_at: None,
        }
    }

    fn code(source: &str, shift_type: &str) -> PayCodeMapping {
        PayCodeMapping {
            source_key: source.into(),
            provider_pay_code: shift_type.into(),
            provider_label: None,
            mapping_version: 1,
            updated_at: None,
        }
    }

    fn golden_data() -> (PayrollDataset, Vec<WorkerMapping>, Vec<PayCodeMapping>) {
        let period = PayPeriod {
            from: date(2026, 3, 1),
            to: date(2026, 3, 7),
            timezone: "America/New_York".into(),
        };
        let inputs = vec![
            PayEntryInput {
                entry_id: u(1),
                worker_id: u(10),
                display_name: "Ada Lovelace".into(),
                email: "ada@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 2, 14, 0),
                ended_at: utc(2026, 3, 2, 15, 0),
                minutes: 60,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("remote".into()),
                time_category_slug: Some("remote".into()),
                time_category_label: Some("Remote".into()),
                notes: Some("do not export this note".into()),
                reference: Some("T-100".into()),
            },
            PayEntryInput {
                entry_id: u(2),
                worker_id: u(10),
                display_name: "Ada Lovelace".into(),
                email: "ada@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 2, 15, 0),
                ended_at: utc(2026, 3, 2, 17, 30),
                minutes: 150,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("remote".into()),
                time_category_slug: Some("remote".into()),
                time_category_label: Some("Remote".into()),
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(3),
                worker_id: u(10),
                display_name: "Ada Lovelace".into(),
                email: "ada@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 2, 18, 0),
                ended_at: utc(2026, 3, 2, 18, 45),
                minutes: 45,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("support".into()),
                time_category_slug: Some("support".into()),
                time_category_label: Some("Support".into()),
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(4),
                worker_id: u(10),
                display_name: "Ada Lovelace".into(),
                email: "ada@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 3, 14, 0),
                ended_at: utc(2026, 3, 3, 14, 1),
                minutes: 1,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("remote".into()),
                time_category_slug: Some("remote".into()),
                time_category_label: Some("Remote".into()),
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(5),
                worker_id: u(11),
                display_name: "Grace Hopper".into(),
                email: "grace@example.test".into(),
                employee_status: Some(EmployeeStatus::Contractor),
                started_at: utc(2026, 3, 2, 14, 0),
                ended_at: utc(2026, 3, 2, 15, 30),
                minutes: 90,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("remote".into()),
                time_category_slug: Some("remote".into()),
                time_category_label: Some("Remote".into()),
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(6),
                worker_id: u(11),
                display_name: "Grace Hopper".into(),
                email: "grace@example.test".into(),
                employee_status: Some(EmployeeStatus::Contractor),
                started_at: utc(2026, 3, 4, 5, 0),
                ended_at: utc(2026, 3, 4, 5, 0),
                minutes: 0,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("remote".into()),
                time_category_slug: Some("remote".into()),
                time_category_label: Some("Remote".into()),
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(7),
                worker_id: u(11),
                display_name: "Grace Hopper".into(),
                email: "grace@example.test".into(),
                employee_status: Some(EmployeeStatus::Contractor),
                started_at: utc(2026, 3, 8, 4, 0),
                ended_at: utc(2026, 3, 8, 4, 30),
                minutes: 30,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("support".into()),
                time_category_slug: Some("support".into()),
                time_category_label: Some("Support".into()),
                notes: None,
                reference: None,
            },
        ];
        let dataset = assemble_dataset(&period, inputs).expect("golden dataset");
        let workers = vec![
            WorkerMapping {
                user_id: u(10),
                provider_worker_id: "contract-ada-01".into(),
                provider_display_name: Some("Ada Lovelace".into()),
                provider_status: Some("active".into()),
                mapping_version: 2,
                updated_at: None,
            },
            WorkerMapping {
                user_id: u(11),
                provider_worker_id: "contract-grace-02".into(),
                provider_display_name: None,
                provider_status: None,
                mapping_version: 2,
                updated_at: None,
            },
        ];
        let codes = vec![
            PayCodeMapping {
                source_key: "remote".into(),
                provider_pay_code: "REGULAR".into(),
                provider_label: Some("Regular".into()),
                mapping_version: 2,
                updated_at: None,
            },
            PayCodeMapping {
                source_key: "support".into(),
                provider_pay_code: "OVERTIME".into(),
                provider_label: Some("Overtime".into()),
                mapping_version: 2,
                updated_at: None,
            },
        ];
        (dataset, workers, codes)
    }

    fn two_shift_data() -> (PayrollDataset, Vec<WorkerMapping>, Vec<PayCodeMapping>) {
        let period = PayPeriod {
            from: date(2026, 3, 2),
            to: date(2026, 3, 3),
            timezone: "UTC".into(),
        };
        let inputs = vec![
            PayEntryInput {
                entry_id: u(21),
                worker_id: u(1),
                display_name: "Sam Worker".into(),
                email: "sam@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 2, 9, 0),
                ended_at: utc(2026, 3, 2, 10, 0),
                minutes: 60,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("normal".into()),
                time_category_slug: Some("normal".into()),
                time_category_label: None,
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(22),
                worker_id: u(1),
                display_name: "Sam Worker".into(),
                email: "sam@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 3, 10, 0),
                ended_at: utc(2026, 3, 3, 10, 30),
                minutes: 30,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("ot".into()),
                time_category_slug: Some("ot".into()),
                time_category_label: None,
                notes: None,
                reference: None,
            },
        ];
        let dataset = assemble_dataset(&period, inputs).expect("two shift dataset");
        let workers = vec![worker(1, "contract-1")];
        let codes = vec![code("normal", "REGULAR"), code("ot", "OVERTIME")];
        (dataset, workers, codes)
    }

    fn artifact_request<'a>(
        dataset: &'a PayrollDataset,
        workers: &'a [WorkerMapping],
        codes: &'a [PayCodeMapping],
    ) -> ArtifactRequest<'a> {
        ArtifactRequest {
            dataset,
            workers,
            pay_codes: codes,
        }
    }

    fn submission<'a>(
        dataset: &'a PayrollDataset,
        workers: &'a [WorkerMapping],
        codes: &'a [PayCodeMapping],
        key: &'a str,
    ) -> SubmissionRequest<'a> {
        SubmissionRequest {
            dataset,
            workers,
            pay_codes: codes,
            artifact: None,
            idempotency_key: key,
        }
    }

    fn approved_shift(id: &str) -> Result<DeelResponse, ProviderError> {
        Ok(json_response(
            201,
            json!({ "data": { "id": id, "status": "APPROVED" } }),
        ))
    }

    #[test]
    fn descriptor_matches_deel_surface_and_closed_shift_types() {
        let descriptor = descriptor();
        assert_eq!(descriptor.key, "deel");
        assert_eq!(descriptor.display_name, "Deel");
        assert_eq!(
            descriptor.handoff_mode,
            SurfacePayrollHandoff::ApiSubmission
        );
        assert!(descriptor.supports_connection_test);
        assert!(descriptor.supports_mapping_validation);
        assert!(descriptor.supports_status_reconciliation);
        assert!(!descriptor.supports_worker_refresh);
        assert_eq!(descriptor.secret_fields, vec!["api_token".to_string()]);
        assert!(descriptor.settings_fields.is_empty());
        assert!(descriptor.bundled);
        assert!(descriptor.plugin_entry_key.is_none());
        assert_eq!(
            descriptor.worker_identifier_format,
            SurfacePayrollWorkerIdFormat::Text
        );
        assert_eq!(descriptor.worker_identifier_label, "Deel contract ID");
        assert!(descriptor.worker_identifier_hint.contains("contract list"));
        assert!(descriptor.worker_identifier_hint.contains("not the worker"));
        for shift_type in [
            "REGULAR",
            "OVERTIME",
            "ON_CALL",
            "KEEP_IN_TOUCH",
            "DAY_TRACKING",
        ] {
            assert!(descriptor.pay_code_hint.contains(shift_type));
        }
        let codes: Vec<&str> = descriptor
            .pay_types
            .iter()
            .map(|pay_type| pay_type.code.as_str())
            .collect();
        assert_eq!(
            codes,
            vec![
                "REGULAR",
                "OVERTIME",
                "ON_CALL",
                "KEEP_IN_TOUCH",
                "DAY_TRACKING"
            ]
        );
        for pay_type in &descriptor.pay_types {
            assert!(!pay_type.label.is_empty());
            assert!(!pay_type.column.is_empty());
        }
        assert!(plugin::validate_pay_code(&descriptor, "REGULAR").is_ok());
        let err = plugin::validate_pay_code(&descriptor, "regular")
            .expect_err("case variants are not declared codes");
        assert!(err.contains("REGULAR"));
        assert!(plugin::validate_pay_code(&descriptor, "BONUS").is_err());
        assert!(plugin::validate_worker_id(&descriptor, "contract-ada-01").is_ok());
        assert!(plugin::validate_worker_id(&descriptor, " ").is_err());
    }

    #[test]
    fn contract_id_validation_accepts_trimmed_safe_ids_and_rejects_unsafe() {
        assert!(validate_contract_id("contract-ada-01").is_ok());
        assert!(validate_contract_id("  contract_ada_01  ").is_ok());
        assert!(validate_contract_id(&"a".repeat(128)).is_ok());
        for bad in [
            "",
            "   ",
            "a/b",
            "../etc/passwd",
            "a\\b",
            "contract id",
            "contract\nid",
            "contract-id\n",
            "contract\tid",
            "contract\u{0000}id",
            "caf\u{e9}",
            "contract.id",
            &"a".repeat(129),
        ] {
            assert!(
                validate_contract_id(bad).is_err(),
                "{bad:?} must be refused"
            );
        }
    }

    #[test]
    fn base_url_accepts_only_exact_production_and_sandbox() {
        assert_eq!(
            resolve_base_url(None).expect("default"),
            PRODUCTION_BASE_URL
        );
        assert_eq!(
            resolve_base_url(Some(PRODUCTION_BASE_URL)).expect("production"),
            PRODUCTION_BASE_URL
        );
        assert_eq!(
            resolve_base_url(Some(SANDBOX_BASE_URL)).expect("sandbox"),
            SANDBOX_BASE_URL
        );
        assert_eq!(
            resolve_base_url(Some("https://API.letsdeel.com/rest")).expect("normalized host"),
            PRODUCTION_BASE_URL
        );
        for bad in [
            "",
            " ",
            "http://api.letsdeel.com/rest",
            "https://user:pass@api.letsdeel.com/rest",
            "https://user@api.letsdeel.com/rest",
            "https://api.letsdeel.com:443/rest",
            "https://api.letsdeel.com/rest/",
            "https://api.letsdeel.com/rest?limit=1",
            "https://api.letsdeel.com/rest#frag",
            "https://api.letsdeel.com/rest/../rest",
            "https://api.letsdeel.com/rest%2F",
            "https://api.letsdeel.com",
            "https://api.letsdeel.com/",
            "https://api.letsdeel.com/rest/api",
            "https://api.deel.com/rest",
            "https://api.letsdeel.com.evil.example/rest",
            "https://evil.example/api.letsdeel.com/rest",
            "https://127.0.0.1/rest",
            "https://api.letsdeel.com/re\nst",
            "https://api.letsdeel.com/rest ",
            " https://api.letsdeel.com/rest",
            "https://api-staging.letsdeel.com/rest/",
        ] {
            let err = resolve_base_url(Some(bad)).expect_err("must be refused");
            assert!(
                matches!(err, ProviderError::Configuration { .. }),
                "{bad:?} gave {err:?}"
            );
            assert!(!err.detail().unwrap_or_default().contains("user:pass"));
        }
    }

    #[tokio::test]
    async fn token_validation_never_echoes_the_secret() {
        let secret = "super-secret-token-value";
        let invalid = vec![
            format!("{secret}\n"),
            "secret token".to_string(),
            "secret\u{00e9}".to_string(),
        ];
        for token in invalid {
            let ctx = ctx_with_token(&token);
            let stub = StubTransport::new(Vec::new());
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .test_connection(&ctx)
                .await
                .expect_err("invalid token refused");
            assert!(matches!(err, ProviderError::Configuration { .. }));
            let rendered = format!("{err:?} {}", err.detail().unwrap_or_default());
            assert!(!rendered.contains(&token), "{rendered}");
            assert_eq!(stub.request_count(), 0);
        }
        for token in ["", "   "] {
            let ctx = ctx_with_token(token);
            let stub = StubTransport::new(Vec::new());
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .test_connection(&ctx)
                .await
                .expect_err("blank token refused");
            assert!(matches!(err, ProviderError::Configuration { .. }));
            assert_eq!(stub.request_count(), 0);
        }
        let no_token = ProviderContext {
            connection_id: u(1),
            provider_key: PROVIDER_KEY.into(),
            base_url: None,
            settings: json!({}),
            credentials: ProviderContextCreds::default(),
        };
        let stub = StubTransport::new(Vec::new());
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .test_connection(&no_token)
            .await
            .expect_err("missing token refused");
        assert!(matches!(err, ProviderError::Configuration { .. }));
    }

    #[tokio::test]
    async fn vendor_error_bodies_never_echo_the_api_token() {
        let json_case = json_response(
            401,
            json!({"errors":[{"code":"UNAUTHORIZED","message":format!("Invalid token {TOKEN}")}]}),
        );
        let plain_case = response(
            422,
            format!("rejected token {TOKEN} by policy").into_bytes(),
        );
        let escaped_case = response(
            401,
            br#"{"errors":[{"code":"UNAUTHORIZED","message":"Invalid token \u0064eel-test-token-7f3a9c"}]}"#.to_vec(),
        );
        for (case, expected) in [
            (json_case, "UNAUTHORIZED"),
            (plain_case, "rejected token"),
            (escaped_case, "UNAUTHORIZED"),
        ] {
            let stub = StubTransport::new(vec![Ok(case)]);
            let provider = DeelProvider::with_transport(stub);
            let err = provider
                .test_connection(&test_ctx(None))
                .await
                .expect_err("vendor error");
            let detail = err.detail().unwrap_or_default();
            assert!(detail.contains(expected), "detail: {detail}");
            assert!(detail.contains("[redacted]"), "detail: {detail}");
            assert!(!detail.contains(TOKEN), "detail leaked token: {detail}");
            assert!(!format!("{err:?}").contains(TOKEN));
        }
        // A success body that echoes the credential is redacted before any
        // decoder or error summary can copy it into a detail string.
        let echo = json_response(
            200,
            json!({"data":[],"organization":{"id":"org","name":TOKEN}}),
        );
        let stub = StubTransport::new(vec![Ok(echo)]);
        let provider = DeelProvider::with_transport(stub);
        let tested = provider
            .test_connection(&test_ctx(None))
            .await
            .expect("redacted success response still parses");
        assert!(!tested.detail.contains(TOKEN), "detail: {}", tested.detail);
        assert!(
            tested.detail.contains("[redacted]"),
            "detail: {}",
            tested.detail
        );
        assert!(!format!("{tested:?}").contains(TOKEN));
    }

    #[tokio::test]
    async fn test_connection_sends_beta_bearer_and_reports_safe_account() {
        let stub = StubTransport::new(vec![Ok(json_response(
            200,
            json!({
                "data": [],
                "organization": { "id": "org-123", "name": "Acme Test Org" }
            }),
        ))]);
        let provider = DeelProvider::with_transport(stub.clone());
        let result = provider
            .test_connection(&test_ctx(None))
            .await
            .expect("connection test");
        assert!(result.ok);
        assert_eq!(result.account.as_deref(), Some("Acme Test Org (org-123)"));
        assert!(!result.detail.contains(TOKEN));
        let requests = stub.recorded();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, DeelMethod::Get);
        assert_eq!(
            requests[0].url,
            "https://api.letsdeel.com/rest/contracts?limit=1"
        );
        assert_eq!(requests[0].bearer_token, TOKEN);
        assert!(requests[0].beta);
        assert!(requests[0].idempotency_key.is_none());
        assert!(requests[0].body.is_none());
        assert!(!requests[0].url.contains(TOKEN));

        let stub = StubTransport::new(vec![Ok(json_response(200, json!({ "data": [] })))]);
        let provider = DeelProvider::with_transport(stub.clone());
        let result = provider
            .test_connection(&test_ctx(Some(SANDBOX_BASE_URL)))
            .await
            .expect("sandbox connection test");
        assert!(result.ok);
        assert!(result.account.is_none());
        assert!(!result.detail.contains(TOKEN));
    }

    #[tokio::test]
    async fn test_connection_maps_status_and_transport_errors_without_token_leaks() {
        let cases: Vec<(DeelResponse, &str)> = vec![
            (
                json_response(
                    400,
                    json!({"errors":[{"code":"BAD_REQUEST","message":"Bad payload","field":"limit"}]}),
                ),
                "validation",
            ),
            (
                json_response(
                    422,
                    json!({"errors":[{"code":"CONTRACT_CLOSED","message":"Contract is closed","field":"contract_id","details":{"status":"terminated"}}]}),
                ),
                "validation-contract",
            ),
            (
                json_response(
                    401,
                    json!({"errors":[{"code":"UNAUTHORIZED","message":"Invalid token"}]}),
                ),
                "auth",
            ),
            (
                json_response(
                    403,
                    json!({"errors":[{"code":"FORBIDDEN","message":"Missing scope"}]}),
                ),
                "auth",
            ),
            (
                json_response(
                    404,
                    json!({"errors":[{"code":"NOT_FOUND","message":"No such route"}]}),
                ),
                "rejected",
            ),
            (
                json_response(
                    422,
                    json!({"errors":[{"code":"LIMIT","message":"x".repeat(4000)}]}),
                ),
                "validation-bounded",
            ),
            (
                json_response(
                    500,
                    json!({"errors":[{"code":"INTERNAL","message":"Server exploded"}]}),
                ),
                "unavailable",
            ),
            (
                json_response(
                    503,
                    json!({"errors":[{"code":"UNAVAILABLE","message":"Maintenance"}]}),
                ),
                "unavailable",
            ),
            (
                json_response(418, json!({"errors":[{"code":"TEAPOT","message":"Nope"}]})),
                "rejected",
            ),
        ];
        for (resp, expected) in cases {
            let stub = StubTransport::new(vec![Ok(resp)]);
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .test_connection(&test_ctx(None))
                .await
                .expect_err("error response");
            let detail = err.detail().unwrap_or_default();
            match expected {
                "validation" => {
                    assert!(matches!(err, ProviderError::Validation { .. }));
                    assert!(detail.contains("code=BAD_REQUEST"), "detail={detail}");
                    assert!(detail.contains("message=Bad payload"), "detail={detail}");
                }
                "validation-contract" => {
                    assert!(matches!(err, ProviderError::Validation { .. }));
                    assert!(detail.contains("code=CONTRACT_CLOSED"), "detail={detail}");
                    assert!(detail.contains("field=contract_id"), "detail={detail}");
                }
                "validation-bounded" => {
                    assert!(matches!(err, ProviderError::Validation { .. }));
                    assert!(detail.chars().count() <= MAX_ERROR_DETAIL_CHARS);
                    assert!(detail.contains("LIMIT"));
                }
                "auth" => assert!(matches!(err, ProviderError::Auth { .. })),
                "rejected" => assert!(matches!(err, ProviderError::Rejected { .. })),
                "unavailable" => {
                    assert!(matches!(err, ProviderError::Unavailable { .. }))
                }
                _ => {}
            }
            assert!(!detail.contains(TOKEN));
            assert!(!format!("{err:?}").contains(TOKEN));
        }

        let detail_cases = vec![
            (
                json_response(
                    422,
                    json!({"errors":[{"code":"CONTRACT_CLOSED","message":"Contract is closed","field":"contract_id","details":{"status":"terminated"}}]}),
                ),
                vec![
                    "code=CONTRACT_CLOSED",
                    "message=Contract is closed",
                    "field=contract_id",
                    "details={\"status\":\"terminated\"}",
                ],
            ),
            (
                response(422, b"plain vendor words".to_vec()),
                vec!["plain vendor words"],
            ),
        ];
        for (resp, needles) in detail_cases {
            let stub = StubTransport::new(vec![Ok(resp)]);
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .test_connection(&test_ctx(None))
                .await
                .expect_err("error response");
            let detail = err.detail().unwrap_or_default();
            for needle in needles {
                assert!(detail.contains(needle), "missing {needle:?} in {detail}");
            }
        }

        let stub = StubTransport::new(vec![Err(ProviderError::Network {
            detail: "connect timed out".into(),
        })]);
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .test_connection(&test_ctx(None))
            .await
            .expect_err("network error");
        assert!(matches!(err, ProviderError::Network { .. }));
        assert_eq!(err.detail().as_deref(), Some("connect timed out"));
    }

    #[tokio::test]
    async fn retry_after_and_conflict_mapping_is_bounded() {
        let cases = vec![
            (
                with_retry_after(
                    json_response(
                        429,
                        json!({"errors":[{"code":"RATE_LIMITED","message":"Slow down"}]}),
                    ),
                    45,
                ),
                ProviderError::RateLimited {
                    retry_after_secs: Some(45),
                    detail: None,
                },
            ),
            (
                with_retry_after(
                    json_response(
                        429,
                        json!({"errors":[{"code":"RATE_LIMITED","message":"Slow down"}]}),
                    ),
                    99_999,
                ),
                ProviderError::RateLimited {
                    retry_after_secs: Some(3600),
                    detail: None,
                },
            ),
            (
                json_response(429, json!({"errors":[{"code":"RATE_LIMITED"}]})),
                ProviderError::RateLimited {
                    retry_after_secs: None,
                    detail: None,
                },
            ),
            (
                with_retry_after(
                    json_response(
                        409,
                        json!({"errors":[{"code":"IDEMPOTENCY_CONFLICT","message":"Key conflict"}]}),
                    ),
                    12,
                ),
                ProviderError::RateLimited {
                    retry_after_secs: Some(12),
                    detail: None,
                },
            ),
            (
                json_response(
                    409,
                    json!({"errors":[{"code":"IDEMPOTENCY_KEY_REUSED","message":"Key reused"}]}),
                ),
                ProviderError::Validation { detail: None },
            ),
            (
                json_response(409, json!({"errors":[{"code":"OTHER_CONFLICT"}]})),
                ProviderError::Rejected { detail: None },
            ),
        ];
        for (resp, expected) in cases {
            let stub = StubTransport::new(vec![Ok(resp)]);
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .test_connection(&test_ctx(None))
                .await
                .expect_err("mapped error");
            assert_eq!(
                std::mem::discriminant(&err),
                std::mem::discriminant(&expected)
            );
            match (&err, &expected) {
                (
                    ProviderError::RateLimited {
                        retry_after_secs: actual,
                        detail,
                    },
                    ProviderError::RateLimited {
                        retry_after_secs: wanted,
                        ..
                    },
                ) => {
                    assert_eq!(actual, wanted);
                    assert!(detail.as_deref().unwrap_or_default().contains("HTTP"));
                }
                (ProviderError::Validation { detail }, _) => {
                    assert!(detail.as_deref().unwrap_or_default().contains("Key reused"));
                }
                (ProviderError::Rejected { detail }, _) => {
                    assert!(detail
                        .as_deref()
                        .unwrap_or_default()
                        .contains("OTHER_CONFLICT"));
                }
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn malformed_empty_oversized_and_redirect_responses_are_typed_errors() {
        let cases: Vec<(DeelResponse, &str)> = vec![
            (response(200, Vec::new()), "empty"),
            (response(200, b"not json".to_vec()), "malformed"),
            (response(200, b"[1,2,3]".to_vec()), "non-object"),
            (
                response(200, vec![b'x'; MAX_RESPONSE_BYTES + 1]),
                "exceeded",
            ),
            (response(302, b"moved".to_vec()), "redirect"),
            (response(301, Vec::new()), "redirect"),
        ];
        for (resp, needle) in cases {
            let stub = StubTransport::new(vec![Ok(resp)]);
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .test_connection(&test_ctx(None))
                .await
                .expect_err("typed failure");
            assert!(
                matches!(err, ProviderError::Unavailable { .. }),
                "{needle} -> {err:?}"
            );
            let detail = err.detail().unwrap_or_default();
            assert!(detail.contains(needle), "{needle:?} not in {detail:?}");
        }
    }

    #[test]
    fn egress_denials_map_to_configuration_or_network() {
        let unresolved = map_egress_denial(core_domain::egress::EgressDenial::Unresolved);
        assert!(matches!(unresolved, ProviderError::Network { .. }));
        for denial in [
            core_domain::egress::EgressDenial::MalformedUrl,
            core_domain::egress::EgressDenial::SchemeDenied,
            core_domain::egress::EgressDenial::UserInfoDenied,
            core_domain::egress::EgressDenial::PortDenied,
            core_domain::egress::EgressDenial::HostDenied,
            core_domain::egress::EgressDenial::PathDenied,
            core_domain::egress::EgressDenial::PrivateAddress,
            core_domain::egress::EgressDenial::UrlTooLong,
        ] {
            let mapped = map_egress_denial(denial);
            assert!(
                matches!(mapped, ProviderError::Configuration { .. }),
                "{denial:?} -> {mapped:?}"
            );
            assert!(mapped
                .detail()
                .unwrap_or_default()
                .contains(denial.as_str()));
        }
    }

    #[tokio::test]
    async fn validate_mappings_rejects_local_shape_without_http() {
        let stub = StubTransport::new(Vec::new());
        let provider = DeelProvider::with_transport(stub.clone());
        let req = MappingValidationRequest {
            workers: vec![
                worker(1, "../bad"),
                worker(2, "contract-ok"),
                worker(3, "contract-ok"),
                worker(4, ""),
            ],
            pay_codes: vec![
                code("", "REGULAR"),
                code("remote", ""),
                code("support", "BONUS"),
                code("remote", "REGULAR"),
                code("remote", "OVERTIME"),
            ],
        };
        let result = provider
            .validate_mappings(&test_ctx(None), &req)
            .await
            .expect("local validation result");
        assert!(!result.ok);
        assert_eq!(stub.request_count(), 0);
        let joined = result.issues.join("\n");
        assert!(joined.contains("invalid Deel contract ID"));
        assert!(joined.contains("../bad"));
        assert!(joined.contains("contract-ok"));
        assert!(joined.contains("mapped to 2 workers"));
        assert!(joined.contains("empty Marula source key"));
        assert!(joined.contains("empty Deel shift type"));
        assert!(joined.contains("BONUS"));
        assert!(joined.contains("mapped more than once"));
        assert!(joined.contains("REGULAR"));
        assert!(result.issues.len() < MAX_ISSUE_COUNT);
    }

    #[tokio::test]
    async fn validate_mappings_checks_contracts_and_itemises_unsupported_types() {
        let stub = StubTransport::new(vec![
            Ok(json_response(
                404,
                json!({"errors":[{"code":"NOT_FOUND","message":"Contract not found","field":"contract_id"}]}),
            )),
            Ok(json_response(
                200,
                json!({"data":{"id":"c-2","status":"active","type":"pay_as_you_go_time_based"}}),
            )),
            Ok(json_response(
                200,
                json!({"data":{"id":"c-3","status":"Active","type":"eor"}}),
            )),
            Ok(json_response(
                200,
                json!({"data":{"id":"c-4","status":"TERMINATED","type":"eor"}}),
            )),
            Ok(json_response(
                200,
                json!({"data":{"id":"c-5","status":"active","type":"unknown_contract_type"}}),
            )),
        ]);
        let provider = DeelProvider::with_transport(stub.clone());
        let mut w1 = worker(1, "c-1");
        w1.provider_display_name = Some("Worker One".into());
        let req = MappingValidationRequest {
            workers: vec![
                w1,
                worker(2, "c-2"),
                worker(3, "c-3"),
                worker(4, "c-4"),
                worker(5, "c-5"),
            ],
            pay_codes: vec![code("remote", "REGULAR")],
        };
        let result = provider
            .validate_mappings(&test_ctx(None), &req)
            .await
            .expect("validation result");
        assert!(!result.ok);
        let joined = result.issues.join("\n");
        assert!(joined.contains("c-1"));
        assert!(joined.contains("Worker One"));
        assert!(joined.contains("not found"));
        assert!(joined.contains("code=NOT_FOUND"));
        assert!(joined.contains("message=Contract not found"));
        assert!(joined.contains("field=contract_id"));
        assert!(joined.contains("c-2"));
        assert!(joined.contains("pay_as_you_go_time_based"));
        assert!(joined.contains("read-only"));
        assert!(joined.contains("c-4"));
        assert!(joined.contains("terminated"));
        assert!(joined.contains("c-5"));
        assert!(joined.contains("unsupported contract type"));
        assert!(joined.contains("global_payroll"));
        assert!(!joined.contains("c-3"));
        let requests = stub.recorded();
        assert_eq!(requests.len(), 5);
        for request in &requests {
            assert_eq!(request.method, DeelMethod::Get);
            assert!(request
                .url
                .starts_with("https://api.letsdeel.com/rest/contracts/"));
            assert_eq!(request.bearer_token, TOKEN);
            assert!(request.beta);
            assert!(request.idempotency_key.is_none());
            assert!(request.body.is_none());
        }
        let urls: Vec<&str> = requests.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://api.letsdeel.com/rest/contracts/c-1",
                "https://api.letsdeel.com/rest/contracts/c-2",
                "https://api.letsdeel.com/rest/contracts/c-3",
                "https://api.letsdeel.com/rest/contracts/c-4",
                "https://api.letsdeel.com/rest/contracts/c-5",
            ]
        );
    }

    #[tokio::test]
    async fn validate_mappings_accepts_all_supported_contract_types() {
        let supported = [
            "eor",
            "PEO",
            "global_payroll",
            "hris_direct_employee",
            "hris_direct_contractor",
        ];
        let responses: Vec<Result<DeelResponse, ProviderError>> = supported
            .iter()
            .enumerate()
            .map(|(index, kind)| {
                Ok(json_response(
                    200,
                    json!({"data":{"id": format!("c-{index}"), "status": "active", "type": kind}}),
                ))
            })
            .collect();
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let workers: Vec<WorkerMapping> = (0..supported.len())
            .map(|index| worker(index as u128 + 1, &format!("c-{index}")))
            .collect();
        let req = MappingValidationRequest {
            workers,
            pay_codes: vec![code("remote", "REGULAR")],
        };
        let result = provider
            .validate_mappings(&test_ctx(None), &req)
            .await
            .expect("validation result");
        assert!(result.ok, "{:?}", result.issues);
        assert!(result.issues.is_empty());
    }

    #[tokio::test]
    async fn validate_mappings_caps_local_and_remote_issues_with_summary() {
        let stub = StubTransport::new(Vec::new());
        let provider = DeelProvider::with_transport(stub.clone());
        let workers: Vec<WorkerMapping> = (0..150)
            .map(|index| worker(index + 1, "bad/contract"))
            .collect();
        let req = MappingValidationRequest {
            workers,
            pay_codes: vec![code("remote", "REGULAR")],
        };
        let result = provider
            .validate_mappings(&test_ctx(None), &req)
            .await
            .expect("local capped result");
        assert!(!result.ok);
        assert_eq!(result.issues.len(), MAX_ISSUE_COUNT + 1);
        let summary = result.issues.last().expect("summary issue");
        assert!(summary.contains("50 additional"));
        assert!(summary.contains("150 total"));
        assert_eq!(stub.request_count(), 0);

        let responses: Vec<Result<DeelResponse, ProviderError>> = (0..105)
            .map(|_| {
                Ok(json_response(
                    200,
                    json!({"data":{"status":"terminated","type":"eor"}}),
                ))
            })
            .collect();
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let workers: Vec<WorkerMapping> = (0..105)
            .map(|index| worker(index + 1, &format!("contract-{index}")))
            .collect();
        let req = MappingValidationRequest {
            workers,
            pay_codes: vec![code("remote", "REGULAR")],
        };
        let result = provider
            .validate_mappings(&test_ctx(None), &req)
            .await
            .expect("remote capped result");
        assert!(!result.ok);
        assert_eq!(result.issues.len(), MAX_ISSUE_COUNT + 1);
        let summary = result.issues.last().expect("summary issue");
        assert!(summary.contains("5 additional"));
        assert!(summary.contains("105 total"));
        assert_eq!(stub.request_count(), 105);
    }

    #[tokio::test]
    async fn validate_mappings_propagates_http_and_malformed_failures() {
        let stub = StubTransport::new(vec![Ok(json_response(
            401,
            json!({"errors":[{"code":"UNAUTHORIZED","message":"Bad token"}]}),
        ))]);
        let provider = DeelProvider::with_transport(stub.clone());
        let req = MappingValidationRequest {
            workers: vec![worker(1, "c-1")],
            pay_codes: vec![code("remote", "REGULAR")],
        };
        let err = provider
            .validate_mappings(&test_ctx(None), &req)
            .await
            .expect_err("auth error");
        assert!(matches!(err, ProviderError::Auth { .. }));
        assert!(err
            .detail()
            .unwrap_or_default()
            .contains("message=Bad token"));

        let stub = StubTransport::new(vec![Ok(response(200, b"not json".to_vec()))]);
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .validate_mappings(&test_ctx(None), &req)
            .await
            .expect_err("malformed contract response");
        assert!(matches!(err, ProviderError::Unavailable { .. }));
        assert!(err.detail().unwrap_or_default().contains("malformed JSON"));
    }

    #[tokio::test]
    async fn generate_artifact_matches_golden_fixture_and_hash() {
        let (dataset, workers, codes) = golden_data();
        let provider = DeelProvider::new();
        let artifact = provider
            .generate_artifact(
                &test_ctx(None),
                &artifact_request(&dataset, &workers, &codes),
            )
            .await
            .expect("artifact");
        assert_eq!(
            artifact.filename,
            "deel-payroll-2026-03-01-to-2026-03-07.json"
        );
        assert_eq!(artifact.content_type, "application/json");
        assert_eq!(artifact.bytes.as_slice(), GOLDEN);
        assert_eq!(artifact.sha256, GOLDEN_SHA256);
        assert_eq!(artifact_sha256(GOLDEN), GOLDEN_SHA256);
        let again = provider
            .generate_artifact(
                &test_ctx(Some(SANDBOX_BASE_URL)),
                &artifact_request(&dataset, &workers, &codes),
            )
            .await
            .expect("artifact again");
        assert_eq!(artifact, again);
        let text = String::from_utf8(artifact.bytes.clone()).expect("utf8 artifact");
        assert!(text.ends_with('\n'));
        assert!(!text.contains(TOKEN));
        assert!(!text.contains("api_token"));
        assert!(!text.contains("Ada"));
        assert!(!text.contains("Grace"));
        assert!(!text.contains("ada@example.test"));
        assert!(!text.contains("grace@example.test"));
        assert!(!text.contains("do not export this note"));
        for needle in [
            "\"worked_hours\":0.75",
            "\"worked_hours\":3.5",
            "\"worked_hours\":0.02",
            "\"worked_hours\":1.5",
            "\"worked_hours\":0.5",
            "\"status\":\"APPROVED\"",
            "\"description\":\"Marula approved time 2026-03-07 OVERTIME\"",
        ] {
            assert!(text.contains(needle), "missing {needle} in {text}");
        }
    }

    #[test]
    fn hours_rounding_is_integer_half_up_to_hundredths() {
        assert_eq!(hours_hundredths(0), Some(0));
        assert_eq!(hours_hundredths(1), Some(2));
        assert_eq!(hours_hundredths(3), Some(5));
        assert_eq!(hours_hundredths(30), Some(50));
        assert_eq!(hours_hundredths(60), Some(100));
        assert_eq!(hours_hundredths(90), Some(150));
        assert_eq!(hours_hundredths(450), Some(750));
        assert_eq!(hours_hundredths(61), Some(102));
        assert_eq!(hours_hundredths(-1), None);
        assert_eq!(decimal_hours(2), "0.02");
        assert_eq!(decimal_hours(5), "0.05");
        assert_eq!(decimal_hours(10), "0.1");
        assert_eq!(decimal_hours(100), "1");
        assert_eq!(decimal_hours(102), "1.02");
        assert_eq!(decimal_hours(150), "1.5");
        assert_eq!(decimal_hours(750), "7.5");
    }

    #[test]
    fn plan_groups_sums_orders_and_omits_zero_groups() {
        let period = PayPeriod {
            from: date(2026, 3, 2),
            to: date(2026, 3, 3),
            timezone: "UTC".into(),
        };
        let inputs = vec![
            PayEntryInput {
                entry_id: u(1),
                worker_id: u(10),
                display_name: "B Worker".into(),
                email: "b@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 2, 9, 0),
                ended_at: utc(2026, 3, 2, 9, 1),
                minutes: 1,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("regular".into()),
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(2),
                worker_id: u(11),
                display_name: "A Worker".into(),
                email: "a@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 3, 9, 0),
                ended_at: utc(2026, 3, 3, 9, 45),
                minutes: 45,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("ot".into()),
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(3),
                worker_id: u(11),
                display_name: "A Worker".into(),
                email: "a@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 2, 9, 0),
                ended_at: utc(2026, 3, 2, 9, 30),
                minutes: 30,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("regular".into()),
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(4),
                worker_id: u(11),
                display_name: "A Worker".into(),
                email: "a@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 2, 10, 0),
                ended_at: utc(2026, 3, 2, 10, 30),
                minutes: 30,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("other_regular".into()),
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(5),
                worker_id: u(11),
                display_name: "A Worker".into(),
                email: "a@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: utc(2026, 3, 2, 11, 0),
                ended_at: utc(2026, 3, 2, 11, 0),
                minutes: 0,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("ot".into()),
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            },
        ];
        let dataset = assemble_dataset(&period, inputs).expect("dataset");
        let workers = vec![worker(10, "contract-b"), worker(11, "contract-a")];
        let codes = vec![
            code("regular", "REGULAR"),
            code("other_regular", "REGULAR"),
            code("ot", "OVERTIME"),
        ];
        let plan = build_plan(&dataset, &workers, &codes).expect("plan");
        let summary: Vec<(&str, String, &str, i64, i64)> = plan
            .iter()
            .map(|shift| {
                (
                    shift.contract_id.as_str(),
                    shift.date.to_string(),
                    shift.shift_type.as_str(),
                    shift.minutes,
                    shift.hundredths,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("contract-a", "2026-03-02".to_string(), "REGULAR", 60, 100),
                ("contract-a", "2026-03-03".to_string(), "OVERTIME", 45, 75),
                ("contract-b", "2026-03-02".to_string(), "REGULAR", 1, 2),
            ]
        );
        let bytes = render_artifact_with_limit(&plan, &dataset, MAX_ARTIFACT_BYTES)
            .expect("artifact bytes");
        let text = String::from_utf8(bytes).expect("utf8");
        assert_eq!(text.matches("\"worked_hours\":").count(), 3);
        assert!(text.find("contract-a").expect("a") < text.find("contract-b").expect("b"));
        assert!(text.contains("\"worked_hours\":1,"));
        assert!(text.contains("\"worked_hours\":0.75,"));
        assert!(text.contains("\"worked_hours\":0.02,"));
        assert!(!text.contains("\"worked_hours\":0,"));
    }

    #[tokio::test]
    async fn generate_artifact_uses_worker_local_work_date_across_dst_boundary() {
        let period = PayPeriod {
            from: date(2026, 3, 7),
            to: date(2026, 3, 9),
            timezone: "America/New_York".into(),
        };
        let inputs = vec![
            PayEntryInput {
                entry_id: u(1),
                worker_id: u(1),
                display_name: "Dst Worker".into(),
                email: "dst@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                // 23:00 EST on 2026-03-07; the UTC date is already 2026-03-08.
                started_at: utc(2026, 3, 8, 4, 0),
                ended_at: utc(2026, 3, 8, 5, 0),
                minutes: 60,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("regular".into()),
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            },
            PayEntryInput {
                entry_id: u(2),
                worker_id: u(1),
                display_name: "Dst Worker".into(),
                email: "dst@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                // 23:30 EDT on 2026-03-08; the UTC date is already 2026-03-09.
                started_at: utc(2026, 3, 9, 3, 30),
                ended_at: utc(2026, 3, 9, 3, 45),
                minutes: 15,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("regular".into()),
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            },
        ];
        let dataset = assemble_dataset(&period, inputs).expect("dst dataset");
        let workers = vec![worker(1, "contract-dst")];
        let codes = vec![code("regular", "REGULAR")];
        let plan = build_plan(&dataset, &workers, &codes).expect("plan");
        let dates: Vec<String> = plan.iter().map(|shift| shift.date.to_string()).collect();
        assert_eq!(dates, vec!["2026-03-07", "2026-03-08"]);
        let artifact = DeelProvider::new()
            .generate_artifact(
                &test_ctx(None),
                &artifact_request(&dataset, &workers, &codes),
            )
            .await
            .expect("artifact");
        let text = String::from_utf8(artifact.bytes).expect("utf8");
        assert!(text.contains("\"date\":\"2026-03-07\""));
        assert!(text.contains("\"date\":\"2026-03-08\""));
        assert!(text.contains("\"timezone\":\"America/New_York\""));
    }

    #[tokio::test]
    async fn generate_artifact_refuses_over_shift_cap_and_size_cap() {
        let period = PayPeriod {
            from: date(2026, 1, 1),
            to: date(2029, 1, 1),
            timezone: "UTC".into(),
        };
        let start_day = date(2026, 1, 1);
        let mut inputs = Vec::new();
        for index in 0..1001u64 {
            let day = start_day
                .checked_add_days(chrono::Days::new(index))
                .expect("date in range");
            let started_at = Utc.from_utc_datetime(&day.and_hms_opt(12, 0, 0).expect("noon"));
            inputs.push(PayEntryInput {
                entry_id: u(index as u128 + 1),
                worker_id: u(1),
                display_name: "Cap Worker".into(),
                email: "cap@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at,
                ended_at: started_at + chrono::Duration::minutes(60),
                minutes: 60,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("regular".into()),
                time_category_slug: None,
                time_category_label: None,
                notes: None,
                reference: None,
            });
        }
        let dataset = assemble_dataset(&period, inputs).expect("cap dataset");
        let workers = vec![worker(1, "contract-cap")];
        let codes = vec![code("regular", "REGULAR")];
        let err = DeelProvider::new()
            .generate_artifact(
                &test_ctx(None),
                &artifact_request(&dataset, &workers, &codes),
            )
            .await
            .expect_err("over shift cap");
        assert!(matches!(err, ProviderError::Validation { .. }));
        let detail = err.detail().unwrap_or_default();
        assert!(detail.contains("1001"));
        assert!(detail.contains("1000"));

        let (dataset, workers, codes) = golden_data();
        let plan = build_plan(&dataset, &workers, &codes).expect("golden plan");
        let err =
            render_artifact_with_limit(&plan, &dataset, 64).expect_err("over artifact byte cap");
        assert!(matches!(err, ProviderError::Validation { .. }));
        assert!(err.detail().unwrap_or_default().contains("64-byte cap"));
    }

    #[tokio::test]
    async fn submit_sends_requests_in_plan_order_with_stable_idempotency_keys() {
        let (dataset, workers, codes) = golden_data();
        let artifact = DeelProvider::new()
            .generate_artifact(
                &test_ctx(None),
                &artifact_request(&dataset, &workers, &codes),
            )
            .await
            .expect("artifact");
        let artifact_text = String::from_utf8(artifact.bytes.clone()).expect("artifact text");
        let ids = ["shift-1", "shift-2", "shift-3", "shift-4", "shift-5"];
        let mut responses: Vec<Result<DeelResponse, ProviderError>> =
            ids.iter().map(|id| approved_shift(id)).collect();
        responses.extend(ids.iter().map(|id| approved_shift(id)));
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let ctx = test_ctx(None);
        let req = submission(&dataset, &workers, &codes, "run-golden-1");
        let first = provider.submit(&ctx, &req).await.expect("first submit");
        assert_eq!(first.status, "succeeded");
        assert_eq!(
            first.provider_reference,
            "shift-1,shift-2,shift-3,shift-4,shift-5"
        );
        assert!(
            first.detail.as_deref().unwrap_or_default().chars().count() <= MAX_ERROR_DETAIL_CHARS
        );
        let second = provider.submit(&ctx, &req).await.expect("replay submit");
        assert_eq!(second.provider_reference, first.provider_reference);
        let requests = stub.recorded();
        assert_eq!(requests.len(), 10);
        for request in &requests {
            assert_eq!(request.method, DeelMethod::Post);
            assert_eq!(
                request.url,
                "https://api.letsdeel.com/rest/time-tracking/shifts"
            );
            assert_eq!(request.bearer_token, TOKEN);
            assert!(request.beta);
            assert!(!request.url.contains(TOKEN));
            let key = request.idempotency_key.as_deref().expect("idempotency key");
            assert!(key.starts_with("deel-"));
            assert!(key.len() <= 64);
            let body = request.body.as_deref().expect("request body");
            let body_text = String::from_utf8(body.to_vec()).expect("utf8 body");
            assert!(
                artifact_text.contains(&body_text),
                "body not in artifact: {body_text}"
            );
            assert!(!body_text.contains(TOKEN));
            assert!(!body_text.contains("api_token"));
            assert!(!body_text.contains("worked_hours\":null"));
        }
        let first_keys: Vec<&str> = requests[0..5]
            .iter()
            .filter_map(|request| request.idempotency_key.as_deref())
            .collect();
        let second_keys: Vec<&str> = requests[5..10]
            .iter()
            .filter_map(|request| request.idempotency_key.as_deref())
            .collect();
        assert_eq!(first_keys, second_keys);
        let unique: BTreeSet<&str> = first_keys.iter().copied().collect();
        assert_eq!(unique.len(), 5);
        assert_eq!(
            String::from_utf8(requests[0].body.clone().expect("body")).expect("utf8"),
            "{\"data\":{\"contract_id\":\"contract-ada-01\",\"date\":\"2026-03-02\",\"type\":\"OVERTIME\",\"worked_hours\":0.75,\"timezone\":\"America/New_York\",\"status\":\"APPROVED\",\"description\":\"Marula approved time 2026-03-02 OVERTIME\"}}"
        );
    }

    #[tokio::test]
    async fn submit_uses_sandbox_base_url_when_configured() {
        let (dataset, workers, codes) = two_shift_data();
        let stub = StubTransport::new(vec![approved_shift("shift-1"), approved_shift("shift-2")]);
        let provider = DeelProvider::with_transport(stub.clone());
        let receipt = provider
            .submit(
                &test_ctx(Some(SANDBOX_BASE_URL)),
                &submission(&dataset, &workers, &codes, "run-sandbox"),
            )
            .await
            .expect("sandbox submit");
        assert_eq!(receipt.provider_reference, "shift-1,shift-2");
        for request in stub.recorded() {
            assert_eq!(
                request.url,
                "https://api-staging.letsdeel.com/rest/time-tracking/shifts"
            );
            assert_eq!(request.bearer_token, TOKEN);
            assert!(request.beta);
        }
    }

    #[tokio::test]
    async fn submit_patches_pending_shift_and_requires_approved() {
        let (dataset, workers, codes) = golden_data();
        let mut responses: Vec<Result<DeelResponse, ProviderError>> = Vec::new();
        // Golden plan starts with contract-ada-01 OVERTIME; make the first
        // shift return PENDING and require the PATCH fallback.
        responses.push(Ok(json_response(
            201,
            json!({"data":{"id":"shift-pending-1","status":"PENDING"}}),
        )));
        responses.push(Ok(json_response(
            200,
            json!({"data":{"id":"shift-pending-1","status":"APPROVED"}}),
        )));
        for id in ["shift-2", "shift-3", "shift-4", "shift-5"] {
            responses.push(approved_shift(id));
        }
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let receipt = provider
            .submit(
                &test_ctx(None),
                &submission(&dataset, &workers, &codes, "run-pending"),
            )
            .await
            .expect("pending patched and accepted");
        assert_eq!(receipt.status, "succeeded");
        assert_eq!(
            receipt.provider_reference,
            "shift-pending-1,shift-2,shift-3,shift-4,shift-5"
        );
        let requests = stub.recorded();
        assert_eq!(requests.len(), 6);
        assert_eq!(requests[0].method, DeelMethod::Post);
        assert_eq!(requests[1].method, DeelMethod::Patch);
        assert_eq!(
            requests[1].url,
            "https://api.letsdeel.com/rest/time-tracking/shifts/shift-pending-1"
        );
        assert_eq!(
            requests[1].body.as_deref().map(|b| b.to_vec()),
            Some(br#"{"data":{"status":"APPROVED"}}"#.to_vec())
        );
        let post_key = requests[0].idempotency_key.clone().expect("post key");
        let patch_key = requests[1].idempotency_key.clone().expect("patch key");
        assert_ne!(post_key, patch_key);
        assert!(patch_key.starts_with("deel-"));
        assert!(patch_key.len() <= 64);
        assert!(requests[1].beta);
        assert_eq!(requests[1].bearer_token, TOKEN);
    }

    #[tokio::test]
    async fn submit_pending_or_unapproved_patch_is_uncertain_and_keeps_shifts() {
        let (dataset, workers, codes) = two_shift_data();
        // Shift 1 is accepted; shift 2 returns PENDING and PATCH says PENDING.
        let responses = vec![
            approved_shift("shift-1"),
            Ok(json_response(
                201,
                json!({"data":{"id":"shift-2","status":"PENDING"}}),
            )),
            Ok(json_response(
                200,
                json!({"data":{"id":"shift-2","status":"PENDING"}}),
            )),
            Ok(json_response(
                200,
                json!({"data":{"id":"shift-2","status":"PENDING"}}),
            )),
        ];
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .submit(
                &test_ctx(None),
                &submission(&dataset, &workers, &codes, "run-still-pending"),
            )
            .await
            .expect_err("pending approval is uncertain");
        assert!(matches!(err, ProviderError::Unavailable { .. }));
        assert!(err.acceptance_unknown());
        let detail = err.detail().unwrap_or_default();
        assert!(detail.contains("shift 2/2"));
        assert!(detail.contains("contract-1"));
        assert!(detail.contains("2026-03-03"));
        assert!(detail.contains("OVERTIME"));
        assert!(detail.contains("current status"));
        assert!(!detail.contains(TOKEN));
        assert!(!detail.contains("worked_hours"));
        let requests = stub.recorded();
        assert_eq!(
            requests.len(),
            4,
            "uncertain outcome retains accepted shifts"
        );
        assert_eq!(requests[3].method, DeelMethod::Get);
        assert!(requests
            .iter()
            .all(|request| request.method != DeelMethod::Delete));

        // A PATCH that fails (422) is still uncertain, never a success.
        let responses = vec![
            Ok(json_response(
                201,
                json!({"data":{"id":"shift-1","status":"PENDING"}}),
            )),
            Ok(json_response(
                422,
                json!({"errors":[{"code":"INVALID_STATUS","message":"Cannot approve"}]}),
            )),
        ];
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .submit(
                &test_ctx(None),
                &submission(&dataset, &workers, &codes, "run-patch-fail"),
            )
            .await
            .expect_err("patch failure uncertain");
        assert!(matches!(err, ProviderError::Unavailable { .. }));
        assert!(err.acceptance_unknown());
        assert!(err.detail().unwrap_or_default().contains("INVALID_STATUS"));
        assert_eq!(stub.request_count(), 2);
        assert!(stub
            .recorded()
            .iter()
            .all(|request| request.method != DeelMethod::Delete));
    }

    #[tokio::test]
    async fn submit_unconfirmed_patch_reads_current_shift_and_accepts_approved() {
        let (dataset, workers, codes) = two_shift_data();
        let responses = vec![
            approved_shift("shift-1"),
            Ok(json_response(
                201,
                json!({"data":{"id":"shift-2","status":"PENDING"}}),
            )),
            Ok(json_response(
                200,
                json!({"data":{"id":"shift-2","status":"PENDING"}}),
            )),
            Ok(json_response(
                200,
                json!({"data":{"id":"shift-2","status":"APPROVED"}}),
            )),
        ];
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let receipt = provider
            .submit(
                &test_ctx(None),
                &submission(&dataset, &workers, &codes, "run-replay-pending"),
            )
            .await
            .expect("current approved status settles the shift");
        assert_eq!(receipt.status, "succeeded");
        assert_eq!(receipt.provider_reference, "shift-1,shift-2");
        let requests = stub.recorded();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[2].method, DeelMethod::Patch);
        assert_eq!(requests[3].method, DeelMethod::Get);
        assert_eq!(
            requests[3].url,
            "https://api.letsdeel.com/rest/time-tracking/shifts/shift-2"
        );
    }

    #[tokio::test]
    async fn submit_idempotency_conflict_is_uncertain_and_keeps_shifts() {
        let (dataset, workers, codes) = two_shift_data();
        let conflict = with_retry_after(
            json_response(
                409,
                json!({"errors":[{"code":"IDEMPOTENCY_CONFLICT","message":"Request still in progress"}]}),
            ),
            5,
        );
        let stub = StubTransport::new(vec![approved_shift("shift-1"), Ok(conflict)]);
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .submit(
                &test_ctx(None),
                &submission(&dataset, &workers, &codes, "run-conflict"),
            )
            .await
            .expect_err("in-progress idempotency conflict is uncertain");
        assert!(matches!(err, ProviderError::Unavailable { .. }));
        assert!(err.acceptance_unknown());
        let detail = err.detail().unwrap_or_default();
        assert!(detail.contains("IDEMPOTENCY_CONFLICT"), "detail: {detail}");
        assert!(detail.contains("shift 2/2"), "detail: {detail}");
        let requests = stub.recorded();
        assert_eq!(requests.len(), 2);
        assert!(requests
            .iter()
            .all(|request| request.method != DeelMethod::Delete));
    }

    #[tokio::test]
    async fn submit_partial_failure_compensates_and_returns_original_error() {
        let (dataset, workers, codes) = two_shift_data();
        for delete_status in [200u16, 204, 404] {
            let responses = vec![
                approved_shift("shift-1"),
                Ok(json_response(
                    422,
                    json!({"errors":[{"code":"CONTRACT_CLOSED","message":"Contract is closed","field":"contract_id","details":{"status":"terminated"}}]}),
                )),
                Ok(response(delete_status, Vec::new())),
            ];
            let stub = StubTransport::new(responses);
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .submit(
                    &test_ctx(None),
                    &submission(&dataset, &workers, &codes, "run-compensate"),
                )
                .await
                .expect_err("second shift rejected");
            assert!(
                matches!(err, ProviderError::Validation { .. }),
                "delete {delete_status} -> {err:?}"
            );
            let detail = err.detail().unwrap_or_default();
            assert!(detail.contains("CONTRACT_CLOSED"));
            assert!(detail.contains("Contract is closed"));
            assert!(detail.contains("field=contract_id"));
            assert!(detail.contains("details={\"status\":\"terminated\"}"));
            assert!(!detail.contains(TOKEN));
            assert!(!detail.contains("worked_hours"));
            let requests = stub.recorded();
            assert_eq!(requests.len(), 3);
            assert_eq!(requests[0].method, DeelMethod::Post);
            assert_eq!(requests[1].method, DeelMethod::Post);
            assert_eq!(requests[2].method, DeelMethod::Delete);
            assert_eq!(
                requests[2].url,
                "https://api.letsdeel.com/rest/time-tracking/shifts/shift-1"
            );
            assert_eq!(requests[2].bearer_token, TOKEN);
            assert!(requests[2].beta);
        }
    }

    #[tokio::test]
    async fn submit_delete_202_or_failure_is_uncertain() {
        let (dataset, workers, codes) = two_shift_data();
        let delete_cases: Vec<Result<DeelResponse, ProviderError>> = vec![
            Ok(response(202, b"pending".to_vec())),
            Ok(json_response(
                500,
                json!({"errors":[{"code":"INTERNAL","message":"Delete failed"}]}),
            )),
            Err(ProviderError::Network {
                detail: "delete timed out".into(),
            }),
        ];
        for delete_response in delete_cases {
            let responses = vec![
                approved_shift("shift-1"),
                Ok(json_response(
                    422,
                    json!({"errors":[{"code":"CONTRACT_CLOSED","message":"Contract is closed"}]}),
                )),
                delete_response,
            ];
            let stub = StubTransport::new(responses);
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .submit(
                    &test_ctx(None),
                    &submission(&dataset, &workers, &codes, "run-delete-uncertain"),
                )
                .await
                .expect_err("uncertain compensation");
            assert!(matches!(err, ProviderError::Unavailable { .. }));
            assert!(err.acceptance_unknown());
            let detail = err.detail().unwrap_or_default();
            assert!(detail.contains("compensation failed"));
            assert!(detail.contains("original failure"));
            assert!(detail.contains("CONTRACT_CLOSED"));
            assert!(!detail.contains(TOKEN));
            assert!(!detail.contains("worked_hours"));
        }
    }

    #[tokio::test]
    async fn submit_original_uncertain_keeps_accepted_shifts_for_resend() {
        let (dataset, workers, codes) = two_shift_data();
        let req = submission(&dataset, &workers, &codes, "run-uncertain");
        let responses = vec![
            approved_shift("shift-1"),
            Ok(json_response(
                503,
                json!({"errors":[{"code":"UNAVAILABLE","message":"Try later"}]}),
            )),
        ];
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .submit(&test_ctx(None), &req)
            .await
            .expect_err("acceptance unknown");
        assert!(matches!(err, ProviderError::Unavailable { .. }));
        assert!(err.acceptance_unknown());
        let detail = err.detail().unwrap_or_default();
        assert!(detail.contains("shift 2/2"));
        assert!(detail.contains("contract-1"));
        assert!(detail.contains("2026-03-03"));
        assert!(detail.contains("OVERTIME"));
        assert!(detail.contains("UNAVAILABLE"));
        assert!(!detail.contains(TOKEN));
        assert!(!detail.contains("worked_hours"));
        let first_requests = stub.recorded();
        assert_eq!(first_requests.len(), 2);
        assert_eq!(first_requests[0].method, DeelMethod::Post);
        assert_eq!(first_requests[1].method, DeelMethod::Post);
        assert!(first_requests
            .iter()
            .all(|request| request.method != DeelMethod::Delete));

        // Resending the same run reuses the create keys and resumes the batch.
        let replay = StubTransport::new(vec![approved_shift("shift-1"), approved_shift("shift-2")]);
        let replay_provider = DeelProvider::with_transport(replay.clone());
        let receipt = replay_provider
            .submit(&test_ctx(None), &req)
            .await
            .expect("resend resumes accepted shift");
        assert_eq!(receipt.provider_reference, "shift-1,shift-2");
        let replay_requests = replay.recorded();
        assert_eq!(
            first_requests[0].idempotency_key,
            replay_requests[0].idempotency_key
        );

        let responses = vec![
            approved_shift("shift-1"),
            Err(ProviderError::Network {
                detail: "connection reset".into(),
            }),
        ];
        let stub = StubTransport::new(responses);
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .submit(
                &test_ctx(None),
                &submission(&dataset, &workers, &codes, "run-network"),
            )
            .await
            .expect_err("network uncertain");
        assert!(matches!(err, ProviderError::Network { .. }));
        assert!(err.acceptance_unknown());
        let detail = err.detail().unwrap_or_default();
        assert!(detail.contains("shift 2/2"));
        assert!(detail.contains("connection reset"));
        assert!(!detail.contains(TOKEN));
        assert!(stub
            .recorded()
            .iter()
            .all(|request| request.method != DeelMethod::Delete));
    }

    #[tokio::test]
    async fn submit_malformed_success_response_is_uncertain_and_keeps_shifts() {
        let (dataset, workers, codes) = two_shift_data();
        let bad_responses: Vec<DeelResponse> = vec![
            response(200, Vec::new()),
            response(200, b"not json".to_vec()),
            json_response(200, json!({"data":{"status":"APPROVED"}})),
            json_response(200, json!({"status":"APPROVED","id":"shift-2"})),
            json_response(200, json!({"data":{"id":"../evil","status":"APPROVED"}})),
            json_response(200, json!({"data":{"id":"shift-2","status":"WHATEVER"}})),
        ];
        for bad in bad_responses {
            let responses = vec![approved_shift("shift-1"), Ok(bad)];
            let stub = StubTransport::new(responses);
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .submit(
                    &test_ctx(None),
                    &submission(&dataset, &workers, &codes, "run-malformed"),
                )
                .await
                .expect_err("malformed success is uncertain");
            assert!(matches!(err, ProviderError::Unavailable { .. }));
            assert!(err.acceptance_unknown());
            let detail = err.detail().unwrap_or_default();
            assert!(detail.contains("shift 2/2"));
            assert!(!detail.contains(TOKEN));
            assert!(!detail.contains("worked_hours"));
            assert_eq!(stub.request_count(), 2);
            assert!(stub
                .recorded()
                .iter()
                .all(|request| request.method != DeelMethod::Delete));
        }
    }

    #[tokio::test]
    async fn submit_empty_plan_and_missing_token_fail_before_http() {
        let stub = StubTransport::new(Vec::new());
        let provider = DeelProvider::with_transport(stub.clone());
        let period = PayPeriod {
            from: date(2026, 3, 2),
            to: date(2026, 3, 3),
            timezone: "UTC".into(),
        };
        let empty = assemble_dataset(&period, Vec::new()).expect("empty dataset");
        let workers = vec![worker(1, "contract-1")];
        let codes = vec![code("normal", "REGULAR")];
        let err = provider
            .submit(
                &test_ctx(None),
                &submission(&empty, &workers, &codes, "run-empty"),
            )
            .await
            .expect_err("empty plan");
        assert!(matches!(err, ProviderError::Validation { .. }));
        assert_eq!(stub.request_count(), 0);

        let (dataset, workers, codes) = two_shift_data();
        let err = provider
            .submit(
                &ctx_with_token(""),
                &submission(&dataset, &workers, &codes, "run-no-token"),
            )
            .await
            .expect_err("missing token");
        assert!(matches!(err, ProviderError::Configuration { .. }));
        assert_eq!(stub.request_count(), 0);
    }

    #[tokio::test]
    async fn fetch_status_maps_all_states_and_precedence() {
        let cases: Vec<FetchStatusCase<'_>> = vec![
            (
                vec![
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s1","status":"APPROVED"}}),
                    )),
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s2","status":"approved"}}),
                    )),
                ],
                ProviderStatusState::Succeeded,
                None,
            ),
            (
                vec![
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s1","status":"APPROVED"}}),
                    )),
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s2","status":"PENDING"}}),
                    )),
                ],
                ProviderStatusState::Submitted,
                Some("1 of 2"),
            ),
            (
                vec![
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s1","status":"APPROVED"}}),
                    )),
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s2","status":"REJECTED","rejection_reason":"Outside contract dates"}}),
                    )),
                ],
                ProviderStatusState::Failed,
                Some("Outside contract dates"),
            ),
            (
                vec![
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s1","status":"PENDING"}}),
                    )),
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s2","status":"CANCELLED"}}),
                    )),
                ],
                ProviderStatusState::Failed,
                Some("CANCELLED"),
            ),
            (
                vec![
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s1","status":"APPROVED"}}),
                    )),
                    Ok(json_response(
                        404,
                        json!({"errors":[{"code":"NOT_FOUND","message":"No shift"}]}),
                    )),
                ],
                ProviderStatusState::Unknown,
                Some("s2"),
            ),
            (
                vec![
                    Ok(json_response(
                        200,
                        json!({"data":{"id":"s1","status":"PENDING"}}),
                    )),
                    Ok(json_response(404, json!({"errors":[{"code":"NOT_FOUND"}]}))),
                ],
                ProviderStatusState::Unknown,
                Some("s2"),
            ),
        ];
        for (responses, expected, detail_needle) in cases {
            let stub = StubTransport::new(responses);
            let provider = DeelProvider::with_transport(stub.clone());
            let status = provider
                .fetch_status(&test_ctx(None), "s1,s2")
                .await
                .expect("status");
            assert_eq!(status.provider_reference, "s1,s2");
            assert_eq!(status.state, expected);
            if let Some(needle) = detail_needle {
                assert!(
                    status
                        .detail
                        .as_deref()
                        .unwrap_or_default()
                        .contains(needle),
                    "{expected:?} detail {:?}",
                    status.detail
                );
            } else {
                assert!(status.detail.is_none());
            }
            let requests = stub.recorded();
            assert_eq!(requests.len(), 2);
            assert_eq!(
                requests[0].url,
                "https://api.letsdeel.com/rest/time-tracking/shifts/s1"
            );
            assert_eq!(
                requests[1].url,
                "https://api.letsdeel.com/rest/time-tracking/shifts/s2"
            );
            for request in requests {
                assert_eq!(request.method, DeelMethod::Get);
                assert_eq!(request.bearer_token, TOKEN);
                assert!(request.beta);
                assert!(request.body.is_none());
            }
        }
    }

    #[tokio::test]
    async fn fetch_status_propagates_taxonomy_and_malformed_errors() {
        let cases: Vec<(DeelResponse, &str)> = vec![
            (
                json_response(401, json!({"errors":[{"code":"UNAUTHORIZED"}]})),
                "auth",
            ),
            (
                with_retry_after(
                    json_response(429, json!({"errors":[{"code":"RATE_LIMITED"}]})),
                    5,
                ),
                "rate",
            ),
            (
                json_response(503, json!({"errors":[{"code":"UNAVAILABLE"}]})),
                "unavailable",
            ),
            (response(200, Vec::new()), "empty"),
            (response(200, b"not json".to_vec()), "malformed"),
            (json_response(200, json!({"data":{"id":"s1"}})), "no status"),
            (
                json_response(200, json!({"id":"s1","status":"APPROVED"})),
                "missing the data object",
            ),
        ];
        for (resp, label) in cases {
            let stub = StubTransport::new(vec![Ok(resp)]);
            let provider = DeelProvider::with_transport(stub.clone());
            let err = provider
                .fetch_status(&test_ctx(None), "s1")
                .await
                .expect_err("typed status error");
            let detail = err.detail().unwrap_or_default();
            match (label, &err) {
                ("auth", ProviderError::Auth { .. }) => {}
                (
                    "rate",
                    ProviderError::RateLimited {
                        retry_after_secs, ..
                    },
                ) => assert_eq!(*retry_after_secs, Some(5)),
                ("unavailable", ProviderError::Unavailable { .. }) => {}
                (_, ProviderError::Unavailable { .. }) => {
                    assert!(detail.contains(label), "{label} not in {detail:?}");
                }
                _ => panic!("unexpected mapping for {label}: {err:?}"),
            }
        }
    }

    #[test]
    fn provider_reference_parsing_is_strict() {
        assert_eq!(
            parse_provider_reference("shift-1,shift_2,ABC").expect("valid reference"),
            vec![
                "shift-1".to_string(),
                "shift_2".to_string(),
                "ABC".to_string()
            ]
        );
        let bad_refs = vec![
            "".to_string(),
            ",".to_string(),
            "shift-1,".into(),
            ",shift-1".into(),
            "shift-1,,shift-2".into(),
            " shift-1".into(),
            "shift-1 ".into(),
            "../evil".into(),
            "shift/1".into(),
            "shift 1".into(),
            "shift.1".into(),
            "shift\n1".into(),
            "a".repeat(65),
            "shift-1,shift-1".into(),
            (0..=MAX_SHIFTS)
                .map(|index| format!("s{index}"))
                .collect::<Vec<_>>()
                .join(","),
            "a".repeat(MAX_PROVIDER_REFERENCE_BYTES + 1),
        ];
        for bad in bad_refs {
            let err = parse_provider_reference(&bad).expect_err("invalid reference");
            assert!(matches!(err, ProviderError::Validation { .. }));
            assert!(!format!("{err:?}").contains(TOKEN));
        }
    }

    #[tokio::test]
    async fn fetch_status_rejects_bad_reference_before_http() {
        let stub = StubTransport::new(Vec::new());
        let provider = DeelProvider::with_transport(stub.clone());
        let err = provider
            .fetch_status(&test_ctx(None), "../evil")
            .await
            .expect_err("bad reference");
        assert!(matches!(err, ProviderError::Validation { .. }));
        assert_eq!(stub.request_count(), 0);
    }

    #[test]
    fn provider_constructor_matches_descriptor() {
        let provider = provider();
        let descriptor = descriptor();
        assert_eq!(provider.key(), descriptor.key.as_str());
        assert_eq!(provider.display_name(), descriptor.display_name.as_str());
        let capabilities = provider.capabilities();
        assert_eq!(capabilities.handoff, HandoffMode::ApiSubmission);
        assert!(capabilities.supports_connection_test);
        assert!(capabilities.supports_mapping_validation);
        assert!(capabilities.supports_status_reconciliation);
        assert!(!capabilities.supports_worker_refresh);
        let default = DeelProvider::default();
        assert_eq!(default.key(), "deel");
    }

    #[test]
    fn debug_views_and_artifact_redact_secrets() {
        let request = DeelRequest {
            method: DeelMethod::Post,
            url: "https://api.letsdeel.com/rest/time-tracking/shifts".into(),
            bearer_token: "secret-bearer-value".into(),
            beta: true,
            idempotency_key: Some("deel-key".into()),
            body: Some(b"{\"secret\":\"payload-secret\"}".to_vec()),
        };
        let request_debug = format!("{request:?}");
        assert!(!request_debug.contains("secret-bearer-value"));
        assert!(!request_debug.contains("payload-secret"));
        assert!(request_debug.contains("<redacted>"));
        let response = DeelResponse {
            status: 200,
            retry_after_secs: None,
            body: b"response-secret-body".to_vec(),
        };
        let response_debug = format!("{response:?}");
        assert!(!response_debug.contains("response-secret-body"));
        assert!(response_debug.contains("body_len"));

        let ctx = test_ctx(None);
        let ctx_debug = format!("{ctx:?}");
        assert!(!ctx_debug.contains(TOKEN));
        let descriptor_debug = format!("{:?}", descriptor());
        assert!(!descriptor_debug.contains(TOKEN));
        let golden_debug = String::from_utf8_lossy(GOLDEN);
        assert!(!golden_debug.contains(TOKEN));
        assert!(!golden_debug.contains("api_token"));
    }
}
