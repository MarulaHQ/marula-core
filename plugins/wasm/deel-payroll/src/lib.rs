//! First-party Deel payroll provider plugin.
//!
//! Bundled Core example of an API-submitting payroll provider. The guest
//! implements the Deel Time Tracking Shifts surface (API version `2026-01-01`,
//! `X-Beta: true`): it validates mappings, renders a deterministic request-plan
//! artifact, submits approved shifts through the host `http_request` bridge
//! and reconciles shift status.
//!
//! ## Security boundary
//!
//! The Deel API token never enters the guest. The parent injects
//! `Authorization: Bearer <token>` for the named egress profile and redacts
//! echoed secrets from responses. The guest only learns the credential field
//! name (`context.credential_fields`) and never sets an `Authorization` header,
//! reads token values, logs them, or returns them.
//!
//! ## Continuation protocol
//!
//! Each invocation makes a bounded number of host calls. When more work
//! remains the reply is `{"ok":true,"continue":true,"cursor":...}` and the
//! host calls the guest again with the same request plus that `cursor`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use marula_pdk::Refusal;
use serde_json::Value;
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

/// Provider key stored on Deel payroll connections.
pub const PROVIDER_KEY: &str = "deel";

/// Deel production REST base URL.
pub const PRODUCTION_BASE_URL: &str = "https://api.letsdeel.com/rest";
/// Deel sandbox REST base URL.
pub const SANDBOX_BASE_URL: &str = "https://api-staging.letsdeel.com/rest";

/// Egress profile names bound in the manifest for the two Deel hosts.
pub const PRODUCTION_PROFILE: &str = "deel_production";
pub const SANDBOX_PROFILE: &str = "deel_sandbox";

/// The Deel API version pinned by this adapter's Time Tracking Shifts surface.
pub const DEEL_API_VERSION: &str = "2026-01-01";

const PRODUCTION_HOST: &str = "api.letsdeel.com";
const SANDBOX_HOST: &str = "api-staging.letsdeel.com";

const MAX_CONTRACT_ID_LEN: usize = 128;
const MAX_SHIFT_ID_LEN: usize = 64;
const MAX_SHIFTS: usize = 1000;
const MAX_RESPONSE_BYTES: usize = 256 * 1024;
const MAX_ERROR_DETAIL_CHARS: usize = 2000;
const MAX_ISSUE_CHARS: usize = 2000;
const MAX_ISSUE_COUNT: usize = 100;
const MAX_RETRY_AFTER_SECS: u64 = 3600;
const MAX_ARTIFACT_BYTES: usize = 1_000_000;
const MAX_REPLY_BYTES: usize = 1024 * 1024;
const MAX_PROVIDER_REFERENCE_BYTES: usize = 65_536;
const MAX_ACCOUNT_CHARS: usize = 160;

/// Host-call batching limits. Every invocation stays far below the 64-call
/// and 256-continuation ceilings.
const VALIDATE_BATCH: usize = 16;
const FETCH_BATCH: usize = 16;
const SUBMIT_BATCH: usize = 16;
const DELETE_BATCH: usize = 60;

/// Closed set of Deel shift types accepted by the shifts API.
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

// --- error taxonomy ------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProviderError {
    Auth {
        detail: Option<String>,
    },
    Configuration {
        detail: String,
    },
    Validation {
        detail: Option<String>,
    },
    Rejected {
        detail: Option<String>,
    },
    RateLimited {
        retry_after_secs: Option<u64>,
        detail: Option<String>,
    },
    Unavailable {
        detail: Option<String>,
    },
    #[allow(dead_code)]
    Network {
        detail: String,
    },
}

impl ProviderError {
    fn code(&self) -> &'static str {
        match self {
            ProviderError::Auth { .. } => "auth_failed",
            ProviderError::Configuration { .. } => "configuration_error",
            ProviderError::Validation { .. } => "validation_rejected",
            ProviderError::Rejected { .. } => "provider_rejected",
            ProviderError::RateLimited { .. } => "rate_limited",
            ProviderError::Unavailable { .. } => "provider_unavailable",
            ProviderError::Network { .. } => "network_failed",
        }
    }

    fn detail(&self) -> Option<String> {
        match self {
            ProviderError::Auth { detail }
            | ProviderError::Validation { detail }
            | ProviderError::Rejected { detail }
            | ProviderError::RateLimited { detail, .. }
            | ProviderError::Unavailable { detail } => detail.clone(),
            ProviderError::Configuration { detail } | ProviderError::Network { detail } => {
                Some(detail.clone())
            }
        }
    }

    fn retry_after_secs(&self) -> Option<u64> {
        match self {
            ProviderError::RateLimited {
                retry_after_secs, ..
            } => *retry_after_secs,
            _ => None,
        }
    }

    fn acceptance_unknown(&self) -> bool {
        matches!(
            self,
            ProviderError::Unavailable { .. } | ProviderError::Network { .. }
        )
    }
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

fn provider_error_text(error: &ProviderError) -> String {
    provider_error_text_parts(error.code(), error.detail().as_deref())
}

fn provider_error_text_parts(code: &str, detail: Option<&str>) -> String {
    match detail {
        Some(detail) if !detail.is_empty() => format!("{code}: {detail}"),
        _ => code.to_string(),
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

// --- JSON writer ---------------------------------------------------------------

fn write_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_string(value: &str) -> String {
    let mut out = String::new();
    write_json_string(&mut out, value);
    out
}

fn error_reply_fields(code: &str, detail: Option<&str>, retry_after: Option<u64>) -> String {
    let mut out = String::from("{\"ok\":false,\"error\":{\"code\":");
    write_json_string(&mut out, code);
    out.push_str(",\"detail\":");
    match detail {
        Some(detail) => write_json_string(&mut out, detail),
        None => out.push_str("null"),
    }
    if let Some(secs) = retry_after {
        out.push_str(",\"retry_after_secs\":");
        out.push_str(&format!("{secs}"));
    }
    out.push_str("}}");
    out
}

fn error_reply(error: &ProviderError) -> String {
    let detail = error.detail();
    error_reply_fields(error.code(), detail.as_deref(), error.retry_after_secs())
}

fn ok_continue(cursor: &str) -> String {
    let mut out = String::from("{\"ok\":true,\"continue\":true,\"cursor\":");
    out.push_str(cursor);
    out.push('}');
    out
}

fn ok_test_connection(detail: &str, account: Option<&str>) -> String {
    let mut out = String::from("{\"ok\":true,\"detail\":");
    write_json_string(&mut out, detail);
    out.push_str(",\"account\":");
    match account {
        Some(account) => write_json_string(&mut out, account),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

fn ok_issues(issues: &[String]) -> String {
    let mut out = String::from("{\"ok\":true,\"issues\":[");
    for (index, issue) in issues.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, issue);
    }
    out.push_str("]}");
    out
}

fn ok_artifact(filename: &str, content: &str, content_bytes: usize) -> String {
    let mut out = String::from("{\"ok\":true,\"filename\":");
    write_json_string(&mut out, filename);
    out.push_str(",\"content_type\":\"application/json\",\"content\":");
    write_json_string(&mut out, content);
    out.push_str(",\"content_bytes\":");
    out.push_str(&format!("{content_bytes}"));
    out.push('}');
    out
}

fn ok_submit(reference: &str, detail: &str) -> String {
    let mut out = String::from("{\"ok\":true,\"provider_reference\":");
    write_json_string(&mut out, reference);
    out.push_str(",\"status\":\"succeeded\",\"detail\":");
    write_json_string(&mut out, detail);
    out.push('}');
    out
}

fn ok_status(reference: &str, state: &str, detail: Option<&str>) -> String {
    let mut out = String::from("{\"ok\":true,\"provider_reference\":");
    write_json_string(&mut out, reference);
    out.push_str(",\"state\":");
    write_json_string(&mut out, state);
    out.push_str(",\"detail\":");
    match detail {
        Some(detail) => write_json_string(&mut out, detail),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

fn cursor_invalid() -> ProviderError {
    configuration("Deel continuation cursor is invalid")
}

fn cursor_validate(next: usize, issues: &[String], dropped: usize, total: usize) -> String {
    let mut out = String::from("{\"kind\":\"validate_mappings\",\"next\":");
    out.push_str(&format!("{next}"));
    out.push_str(",\"issues\":[");
    for (index, issue) in issues.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, issue);
    }
    out.push_str("],\"dropped\":");
    out.push_str(&format!("{dropped}"));
    out.push_str(",\"total\":");
    out.push_str(&format!("{total}"));
    out.push('}');
    out
}

fn cursor_fetch(next: usize, pending: usize, failed: &[String], missing: &[String]) -> String {
    let mut out = String::from("{\"kind\":\"fetch_status\",\"next\":");
    out.push_str(&format!("{next}"));
    out.push_str(",\"pending\":");
    out.push_str(&format!("{pending}"));
    out.push_str(",\"failed\":[");
    for (index, item) in failed.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, item);
    }
    out.push_str("],\"missing\":[");
    for (index, item) in missing.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, item);
    }
    out.push_str("]}");
    out
}

fn cursor_submit(next: usize, created: &[String]) -> String {
    let mut out = String::from("{\"kind\":\"submit\",\"next\":");
    out.push_str(&format!("{next}"));
    out.push_str(",\"created\":[");
    for (index, id) in created.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, id);
    }
    out.push_str("]}");
    out
}

fn cursor_compensate(
    remaining: &[String],
    original_code: &str,
    original_detail: Option<&str>,
    original_retry_after: Option<u64>,
    context: &str,
    failures: &[String],
) -> String {
    let mut out = String::from("{\"kind\":\"compensate\",\"remaining\":[");
    for (index, id) in remaining.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, id);
    }
    out.push_str("],\"original_code\":");
    write_json_string(&mut out, original_code);
    out.push_str(",\"original_detail\":");
    match original_detail {
        Some(detail) => write_json_string(&mut out, detail),
        None => out.push_str("null"),
    }
    out.push_str(",\"original_retry_after\":");
    match original_retry_after {
        Some(secs) => out.push_str(&format!("{secs}")),
        None => out.push_str("null"),
    }
    out.push_str(",\"context\":");
    write_json_string(&mut out, context);
    out.push_str(",\"failures\":[");
    for (index, failure) in failures.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, failure);
    }
    out.push_str("]}");
    out
}

fn cursor_string_array(cursor: &Value, key: &str) -> Result<Vec<String>, ProviderError> {
    let array = cursor
        .get(key)
        .and_then(Value::as_array)
        .ok_or_else(cursor_invalid)?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        let text = item.as_str().ok_or_else(cursor_invalid)?;
        out.push(text.to_string());
    }
    Ok(out)
}

fn cursor_usize(cursor: &Value, key: &str) -> Result<usize, ProviderError> {
    let value = cursor
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(cursor_invalid)?;
    usize::try_from(value).map_err(|_| cursor_invalid())
}

// --- request parsing -----------------------------------------------------------

struct WorkerInfo {
    user_id: String,
    provider_worker_id: String,
    provider_display_name: Option<String>,
}

struct PayCodeInfo {
    source_key: String,
    provider_pay_code: String,
}

struct DateTotal {
    user_id: String,
    pay_code_key: String,
    work_date: String,
    minutes: i64,
}

struct Dataset {
    period_from: String,
    period_to: String,
    timezone: String,
    date_totals: Vec<DateTotal>,
}

fn parse_json(input: &[u8]) -> Result<Value, ()> {
    serde_json::from_slice::<Value>(input).map_err(|_| ())
}

fn parse_workers(root: &Value) -> Result<Vec<WorkerInfo>, ProviderError> {
    let workers = root
        .get("workers")
        .and_then(Value::as_array)
        .ok_or_else(|| configuration("workers is missing"))?;
    let mut out = Vec::with_capacity(workers.len());
    for worker in workers {
        let user_id = worker
            .get("user_id")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| configuration("worker user_id is missing"))?;
        let provider_worker_id = worker
            .get("provider_worker_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let provider_display_name = worker
            .get("provider_display_name")
            .and_then(Value::as_str)
            .map(str::to_string);
        out.push(WorkerInfo {
            user_id: user_id.to_string(),
            provider_worker_id,
            provider_display_name,
        });
    }
    Ok(out)
}

fn parse_pay_codes(root: &Value) -> Result<Vec<PayCodeInfo>, ProviderError> {
    let codes = root
        .get("pay_codes")
        .and_then(Value::as_array)
        .ok_or_else(|| configuration("pay_codes is missing"))?;
    let mut out = Vec::with_capacity(codes.len());
    for code in codes {
        let source_key = code
            .get("source_key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let provider_pay_code = code
            .get("provider_pay_code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        out.push(PayCodeInfo {
            source_key,
            provider_pay_code,
        });
    }
    Ok(out)
}

fn parse_dataset(root: &Value) -> Result<Dataset, ProviderError> {
    let dataset = root
        .get("dataset")
        .and_then(Value::as_object)
        .ok_or_else(|| validation("dataset is missing"))?;
    let period_from = dataset
        .get("period_from")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let period_to = dataset
        .get("period_to")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let timezone = dataset
        .get("timezone")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let totals = dataset
        .get("worker_pay_code_date_totals")
        .and_then(Value::as_array)
        .ok_or_else(|| validation("dataset.worker_pay_code_date_totals is missing"))?;
    let mut date_totals = Vec::with_capacity(totals.len());
    for total in totals {
        let user_id = total
            .get("user_id")
            .and_then(Value::as_str)
            .ok_or_else(|| validation("date total user_id is missing"))?
            .to_string();
        let pay_code_key = total
            .get("pay_code_key")
            .and_then(Value::as_str)
            .ok_or_else(|| validation("date total pay_code_key is missing"))?
            .to_string();
        let work_date = total
            .get("work_date")
            .and_then(Value::as_str)
            .ok_or_else(|| validation("date total work_date is missing"))?
            .to_string();
        let minutes = total
            .get("minutes")
            .and_then(Value::as_i64)
            .ok_or_else(|| validation("date total minutes is missing"))?;
        date_totals.push(DateTotal {
            user_id,
            pay_code_key,
            work_date,
            minutes,
        });
    }
    Ok(Dataset {
        period_from,
        period_to,
        timezone,
        date_totals,
    })
}

// --- target resolution ---------------------------------------------------------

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
    let host_ok = authority.eq_ignore_ascii_case(PRODUCTION_HOST)
        || authority.eq_ignore_ascii_case(SANDBOX_HOST);
    if !host_ok {
        return Err(configuration(
            "Deel base_url host is not an allowed Deel REST host",
        ));
    }
    if path != "rest" {
        return Err(configuration("Deel base_url path must be exactly /rest"));
    }
    if authority.eq_ignore_ascii_case(PRODUCTION_HOST) {
        Ok(PRODUCTION_BASE_URL.to_string())
    } else {
        Ok(SANDBOX_BASE_URL.to_string())
    }
}

fn context_base_url(root: &Value) -> Result<Option<String>, ProviderError> {
    let Some(value) = root
        .get("context")
        .and_then(|context| context.get("base_url"))
    else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text.clone())),
        _ => Err(configuration(
            "Deel base_url must be the exact Deel production or sandbox REST URL without whitespace or control characters",
        )),
    }
}

fn has_api_token_field(root: &Value) -> bool {
    root.get("context")
        .and_then(|context| context.get("credential_fields"))
        .and_then(Value::as_array)
        .map(|fields| {
            fields
                .iter()
                .any(|field| field.as_str() == Some("api_token"))
        })
        .unwrap_or(false)
}

fn context_dev_stub(root: &Value) -> bool {
    let dev_tools = root
        .get("context")
        .and_then(|context| context.get("dev_tools"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !dev_tools {
        return false;
    }
    root.get("context")
        .and_then(|context| context.get("settings"))
        .and_then(|settings| settings.get("fixture_mode"))
        .and_then(Value::as_str)
        == Some("succeed")
}

fn resolve_target(root: &Value) -> Result<Target, ProviderError> {
    let base_url_raw = context_base_url(root)?;
    let base_url = resolve_base_url(base_url_raw.as_deref())?;
    if !has_api_token_field(root) {
        return Err(configuration(
            "Deel connection requires an api_token credential",
        ));
    }
    Ok(Target {
        base_url,
        dev_stub: context_dev_stub(root),
    })
}

// --- HTTP transport boundary ---------------------------------------------------

trait Transport {
    fn send(&mut self, profile: &str, request_json: &str) -> Result<Vec<u8>, Refusal>;
}

#[allow(dead_code)]
struct HostTransport;

impl Transport for HostTransport {
    fn send(&mut self, profile: &str, request_json: &str) -> Result<Vec<u8>, Refusal> {
        #[cfg(target_arch = "wasm32")]
        {
            marula_pdk::host::http_request(profile, request_json)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (profile, request_json);
            Err(Refusal::NotImplemented)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

impl Method {
    fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }
}

struct Target {
    base_url: String,
    dev_stub: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Response {
    status: u16,
    retry_after_secs: Option<u64>,
    body: Vec<u8>,
}

fn map_refusal(refusal: Refusal) -> ProviderError {
    match refusal {
        Refusal::CredentialRefused => {
            configuration("Deel connection requires an api_token credential")
        }
        Refusal::EgressProfileMissing
        | Refusal::EgressHostDenied
        | Refusal::EgressSchemeDenied
        | Refusal::FrameInvalid => configuration(format!(
            "Deel API target refused by outbound policy: {}",
            refusal.as_str()
        )),
        Refusal::EgressResponseTooLarge => unavailable(format!(
            "Deel response exceeded the {MAX_RESPONSE_BYTES}-byte limit"
        )),
        Refusal::FuelExhausted => unavailable("Deel request budget exhausted"),
        _ => unavailable("Deel network request failed"),
    }
}

fn profile_for(base_url: &str) -> &'static str {
    if base_url == SANDBOX_BASE_URL {
        SANDBOX_PROFILE
    } else {
        PRODUCTION_PROFILE
    }
}

fn render_http_request(
    method: Method,
    url: &str,
    body: Option<&str>,
    idempotency_key: Option<&str>,
) -> String {
    let mut out = String::from("{\"method\":");
    out.push_str(&json_string(method.as_str()));
    out.push_str(",\"url\":");
    out.push_str(&json_string(url));
    out.push_str(",\"headers\":{\"X-Beta\":\"true\"");
    if let Some(key) = idempotency_key {
        out.push_str(",\"Idempotency-Key\":");
        out.push_str(&json_string(key));
    }
    if body.is_some() {
        out.push_str(",\"Content-Type\":\"application/json\"");
    }
    out.push_str("},\"body\":");
    match body {
        Some(body) => out.push_str(&json_string(body)),
        None => out.push_str("null"),
    }
    out.push('}');
    out
}

fn parse_host_response(raw: &[u8]) -> Result<Response, ProviderError> {
    let value: Value =
        serde_json::from_slice(raw).map_err(|_| unavailable("Deel network request failed"))?;
    let object = value
        .as_object()
        .ok_or_else(|| unavailable("Deel network request failed"))?;
    let status_raw = object
        .get("status")
        .and_then(Value::as_u64)
        .ok_or_else(|| unavailable("Deel network request failed"))?;
    if status_raw > u16::MAX as u64 {
        return Err(unavailable("Deel network request failed"));
    }
    let mut retry_after_secs = None;
    if let Some(headers) = object.get("headers") {
        if headers.is_null() {
            // no headers
        } else if let Some(headers) = headers.as_object() {
            for (name, value) in headers {
                if name.eq_ignore_ascii_case("retry-after") {
                    if let Some(text) = value.as_str() {
                        if let Ok(secs) = text.trim().parse::<u64>() {
                            retry_after_secs = Some(secs.min(MAX_RETRY_AFTER_SECS));
                        }
                    }
                }
            }
        } else {
            return Err(unavailable("Deel network request failed"));
        }
    }
    let body = match object.get("body") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(text)) => text.as_bytes().to_vec(),
        Some(_) => return Err(unavailable("Deel network request failed")),
    };
    Ok(Response {
        status: status_raw as u16,
        retry_after_secs,
        body,
    })
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    hex_lower(&digest[..])
}

fn url_path(url: &str) -> &str {
    let after_scheme = match url.find("://") {
        Some(index) => &url[index + 3..],
        None => url,
    };
    let path = match after_scheme.find('/') {
        Some(index) => &after_scheme[index..],
        None => "/",
    };
    match path.find(|c| c == '?' || c == '#') {
        Some(index) => &path[..index],
        None => path,
    }
}

fn dev_stub_response(
    url: &str,
    method: Method,
    body: Option<&str>,
    idempotency_key: Option<&str>,
) -> Response {
    let path = url_path(url);
    let make = |status: u16, body: String| Response {
        status,
        retry_after_secs: None,
        body: body.into_bytes(),
    };
    match (method, path) {
        (Method::Get, "/rest/contracts") => make(
            200,
            String::from(
                "{\"data\":[],\"organization\":{\"id\":\"org-deel-stub\",\"name\":\"Deel stub organization\"}}",
            ),
        ),
        (Method::Get, path) if path.starts_with("/rest/contracts/") => {
            let contract_id = path.trim_start_matches("/rest/contracts/");
            make(
                200,
                format!(
                    "{{\"data\":{{\"id\":{},\"status\":\"active\",\"type\":\"hris_direct_employee\"}}}}",
                    json_string(contract_id)
                ),
            )
        }
        (Method::Post, "/rest/time-tracking/shifts") => {
            let seed = match idempotency_key {
                Some(key) => key.to_string(),
                None => body.unwrap_or("").to_string(),
            };
            let digest = Sha256::digest(seed.as_bytes());
            let hex = hex_lower(&digest[..]);
            let shift_id = format!("stub-{}", &hex[..24]);
            make(
                201,
                format!(
                    "{{\"data\":{{\"id\":{},\"status\":\"APPROVED\"}}}}",
                    json_string(&shift_id)
                ),
            )
        }
        (Method::Patch, path) if path.starts_with("/rest/time-tracking/shifts/") => {
            let shift_id = path.trim_start_matches("/rest/time-tracking/shifts/");
            make(
                200,
                format!(
                    "{{\"data\":{{\"id\":{},\"status\":\"APPROVED\"}}}}",
                    json_string(shift_id)
                ),
            )
        }
        (Method::Get, path) if path.starts_with("/rest/time-tracking/shifts/") => {
            let shift_id = path.trim_start_matches("/rest/time-tracking/shifts/");
            make(
                200,
                format!(
                    "{{\"data\":{{\"id\":{},\"status\":\"APPROVED\"}}}}",
                    json_string(shift_id)
                ),
            )
        }
        (Method::Delete, path) if path.starts_with("/rest/time-tracking/shifts/") => {
            let shift_id = path.trim_start_matches("/rest/time-tracking/shifts/");
            make(
                200,
                format!(
                    "{{\"data\":{{\"deleted\":true,\"id\":{}}}}}",
                    json_string(shift_id)
                ),
            )
        }
        _ => make(
            404,
            String::from(
                "{\"errors\":[{\"code\":\"NOT_FOUND\",\"message\":\"Deel stub route not found\"}]}",
            ),
        ),
    }
}

fn send_target(
    target: &Target,
    transport: &mut dyn Transport,
    method: Method,
    path: &str,
    body: Option<&str>,
    idempotency_key: Option<&str>,
) -> Result<Response, ProviderError> {
    let url = format!("{}{}", target.base_url, path);
    let response = if target.dev_stub {
        dev_stub_response(&url, method, body, idempotency_key)
    } else {
        let request_json = render_http_request(method, &url, body, idempotency_key);
        let raw = transport
            .send(profile_for(&target.base_url), &request_json)
            .map_err(map_refusal)?;
        parse_host_response(&raw)?
    };
    if (300..=399).contains(&response.status) {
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
    Ok(response)
}

// --- response/error helpers ----------------------------------------------------

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn deel_error_entries(response: &Response) -> Vec<Value> {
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

fn deel_error_detail(response: &Response) -> String {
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

fn response_summary(response: &Response) -> String {
    let vendor = deel_error_detail(response);
    if vendor.is_empty() {
        format!("Deel returned HTTP {}", response.status)
    } else {
        format!("Deel returned HTTP {}: {vendor}", response.status)
    }
}

fn response_error_codes(response: &Response) -> Vec<String> {
    deel_error_entries(response)
        .iter()
        .filter_map(|entry| entry.get("code").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

fn map_deel_error(response: &Response) -> ProviderError {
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

fn ensure_success(response: Response) -> Result<Response, ProviderError> {
    if (200..300).contains(&response.status) {
        Ok(response)
    } else {
        Err(map_deel_error(&response))
    }
}

fn decode_json_object(response: &Response, context: &str) -> Result<Value, ProviderError> {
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

// --- account extraction --------------------------------------------------------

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

// --- mapping validation and plan ----------------------------------------------

fn validate_contract_id(value: &str) -> Result<(), String> {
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

fn contract_type_supported(kind: &str) -> bool {
    SUPPORTED_CONTRACT_TYPES
        .iter()
        .any(|supported| kind.eq_ignore_ascii_case(supported))
}

fn worker_label(worker: &WorkerInfo) -> String {
    match worker
        .provider_display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => format!("{} ({})", bound_detail(name, 80), worker.user_id),
        None => worker.user_id.clone(),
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

    fn from_cursor(issues: Vec<String>, dropped: usize, total: usize) -> Self {
        Self {
            issues,
            dropped,
            total,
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

fn local_mapping_issues(workers: &[WorkerInfo], pay_codes: &[PayCodeInfo]) -> Vec<String> {
    let mut collector = IssueCollector::new();
    let mut contracts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for worker in workers {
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
    for code in pay_codes {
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlannedShift {
    contract_id: String,
    date: String,
    shift_type: String,
    #[allow(dead_code)]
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
    workers: &[WorkerInfo],
    pay_codes: &[PayCodeInfo],
    dataset: &Dataset,
) -> Result<Vec<PlannedShift>, ProviderError> {
    let mut worker_map: BTreeMap<String, String> = BTreeMap::new();
    for worker in workers {
        let raw = worker.provider_worker_id.trim();
        validate_contract_id(raw).map_err(|reason| {
            validation(format!(
                "worker {} has an invalid Deel contract ID: {reason}",
                worker.user_id
            ))
        })?;
        if worker_map
            .insert(worker.user_id.clone(), raw.to_string())
            .is_some()
        {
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
    let mut groups: BTreeMap<(String, String, String), i64> = BTreeMap::new();
    for entry in &dataset.date_totals {
        let Some(contract_id) = worker_map.get(&entry.user_id) else {
            return Err(validation(format!(
                "missing Deel contract mapping for worker {}",
                entry.user_id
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
                "worker {} has negative approved minutes on {}",
                entry.user_id, entry.work_date
            )));
        }
        let key = (
            contract_id.clone(),
            entry.work_date.clone(),
            shift_type.clone(),
        );
        let total = groups.entry(key).or_insert(0);
        *total = total.checked_add(entry.minutes).ok_or_else(|| {
            validation(format!(
                "approved minutes overflow while grouping worker {}",
                entry.user_id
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

fn render_shift_body(shift: &PlannedShift, timezone: &str) -> String {
    let mut out = String::from("{\"data\":{\"contract_id\":");
    out.push_str(&json_string(&shift.contract_id));
    out.push_str(",\"date\":");
    out.push_str(&json_string(&shift.date));
    out.push_str(",\"type\":");
    out.push_str(&json_string(&shift.shift_type));
    out.push_str(",\"worked_hours\":");
    out.push_str(&decimal_hours(shift.hundredths));
    out.push_str(",\"timezone\":");
    out.push_str(&json_string(timezone));
    out.push_str(",\"status\":\"APPROVED\",\"description\":");
    out.push_str(&json_string(&shift_description(shift)));
    out.push_str("}}");
    out
}

fn render_artifact_with_limit(
    plan: &[PlannedShift],
    period_from: &str,
    period_to: &str,
    timezone: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, ProviderError> {
    if plan.len() > MAX_SHIFTS {
        return Err(validation(format!(
            "Deel export has {} shifts, above the {MAX_SHIFTS}-shift cap",
            plan.len()
        )));
    }
    let mut out = String::new();
    out.push_str("{\"provider\":\"deel\",\"api_version\":\"");
    out.push_str(DEEL_API_VERSION);
    out.push_str("\",\"period\":{\"from\":");
    out.push_str(&json_string(period_from));
    out.push_str(",\"to\":");
    out.push_str(&json_string(period_to));
    out.push_str(",\"timezone\":");
    out.push_str(&json_string(timezone));
    out.push_str("},\"requests\":[");
    for (index, shift) in plan.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&render_shift_body(shift, timezone));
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
    let digest = hasher.finalize();
    let hex = hex_lower(&digest[..]);
    let prefix: String = hex.chars().take(48).collect();
    format!("deel-{prefix}")
}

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

// --- period validation ---------------------------------------------------------

fn parse_digits(bytes: &[u8]) -> Option<u32> {
    let mut value = 0u32;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Some(value)
}

fn is_leap_year(year: u32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn valid_iso_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Some(year) = parse_digits(&bytes[0..4]) else {
        return false;
    };
    let Some(month) = parse_digits(&bytes[5..7]) else {
        return false;
    };
    let Some(day) = parse_digits(&bytes[8..10]) else {
        return false;
    };
    (1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month)
}

fn validate_period(
    period_from: &str,
    period_to: &str,
    timezone: &str,
) -> Result<(), ProviderError> {
    if !valid_iso_date(period_from) {
        return Err(validation(format!(
            "invalid payroll period: invalid date {period_from}"
        )));
    }
    if !valid_iso_date(period_to) {
        return Err(validation(format!(
            "invalid payroll period: invalid date {period_to}"
        )));
    }
    if timezone.is_empty()
        || timezone
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(validation(format!(
            "invalid payroll period: unknown timezone: {timezone}"
        )));
    }
    if period_from > period_to {
        return Err(validation(
            "invalid payroll period: period_from must not be after period_to",
        ));
    }
    Ok(())
}

// --- method handlers -----------------------------------------------------------

fn handle_test_connection(root: &Value, transport: &mut dyn Transport) -> String {
    let target = match resolve_target(root) {
        Ok(target) => target,
        Err(error) => return error_reply(&error),
    };
    let response = match send_target(
        &target,
        transport,
        Method::Get,
        "/contracts?limit=1",
        None,
        None,
    ) {
        Ok(response) => response,
        Err(error) => return error_reply(&error),
    };
    let response = match ensure_success(response) {
        Ok(response) => response,
        Err(error) => return error_reply(&error),
    };
    let value = match decode_json_object(&response, "contracts") {
        Ok(value) => value,
        Err(error) => return error_reply(&error),
    };
    let account = extract_account(&value);
    let detail = match &account {
        Some(account) => format!("Deel API accepted api_token for account {account}"),
        None => "Deel API accepted api_token".to_string(),
    };
    let detail = bound_detail(&detail, MAX_ERROR_DETAIL_CHARS);
    ok_test_connection(&detail, account.as_deref())
}

fn handle_validate_mappings(root: &Value, transport: &mut dyn Transport) -> String {
    let workers = match parse_workers(root) {
        Ok(workers) => workers,
        Err(error) => return error_reply(&error),
    };
    let pay_codes = match parse_pay_codes(root) {
        Ok(codes) => codes,
        Err(error) => return error_reply(&error),
    };
    let local_issues = local_mapping_issues(&workers, &pay_codes);
    if !local_issues.is_empty() {
        return ok_issues(&local_issues);
    }
    let target = match resolve_target(root) {
        Ok(target) => target,
        Err(error) => return error_reply(&error),
    };
    let mut contract_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for worker in &workers {
        contract_map
            .entry(worker.provider_worker_id.trim().to_string())
            .or_default()
            .push(worker_label(worker));
    }
    let contracts: Vec<(String, String)> = contract_map
        .into_iter()
        .map(|(contract_id, labels)| (contract_id, labels.join(", ")))
        .collect();
    let cursor = root.get("cursor").filter(|value| !value.is_null());
    let (mut next, mut collector) = match cursor {
        Some(cursor) => {
            if cursor.get("kind").and_then(Value::as_str) != Some("validate_mappings") {
                return error_reply(&cursor_invalid());
            }
            let next = match cursor_usize(cursor, "next") {
                Ok(next) => next,
                Err(error) => return error_reply(&error),
            };
            let issues = match cursor_string_array(cursor, "issues") {
                Ok(issues) => issues,
                Err(error) => return error_reply(&error),
            };
            let dropped = match cursor_usize(cursor, "dropped") {
                Ok(dropped) => dropped,
                Err(error) => return error_reply(&error),
            };
            let total = match cursor_usize(cursor, "total") {
                Ok(total) => total,
                Err(error) => return error_reply(&error),
            };
            (next, IssueCollector::from_cursor(issues, dropped, total))
        }
        None => (0, IssueCollector::new()),
    };
    if next > contracts.len() {
        return error_reply(&cursor_invalid());
    }
    let end = core::cmp::min(next.saturating_add(VALIDATE_BATCH), contracts.len());
    for (contract_id, workers) in &contracts[next..end] {
        let path = format!("/contracts/{contract_id}");
        let response = match send_target(&target, transport, Method::Get, &path, None, None) {
            Ok(response) => response,
            Err(error) => return error_reply(&error),
        };
        if response.status == 404 {
            let vendor = deel_error_detail(&response);
            let message = if vendor.is_empty() {
                format!("Deel contract {contract_id} for worker {workers} was not found (HTTP 404)")
            } else {
                format!(
                    "Deel contract {contract_id} for worker {workers} was not found (HTTP 404): {vendor}"
                )
            };
            collector.add(message);
            continue;
        }
        let response = match ensure_success(response) {
            Ok(response) => response,
            Err(error) => return error_reply(&error),
        };
        let value = match decode_json_object(&response, "contract") {
            Ok(value) => value,
            Err(error) => return error_reply(&error),
        };
        let data = match value.get("data").and_then(Value::as_object) {
            Some(data) => data,
            None => {
                return error_reply(&unavailable(format!(
                    "Deel contract response for {contract_id} is missing the data object"
                )))
            }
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
            None => collector.add(format!(
                "Deel contract {contract_id} for worker {workers} has no status in the Deel contract response"
            )),
        }
        match data.get("type").and_then(Value::as_str) {
            None => collector.add(format!(
                "Deel contract {contract_id} for worker {workers} has no contract type in the Deel contract response"
            )),
            Some(kind) if contract_type_supported(kind) => {}
            Some(kind) if kind.eq_ignore_ascii_case("pay_as_you_go_time_based") => collector.add(
                format!(
                    "Deel contract {contract_id} for worker {workers} has type pay_as_you_go_time_based, which is read-only: the Time Tracking Shifts API cannot record, correct or remove shifts on a pay-as-you-go contract"
                ),
            ),
            Some(kind) => collector.add(format!(
                "Deel contract {contract_id} for worker {workers} has unsupported contract type {:?}; supported contract types: {}",
                bound_detail(kind, 80),
                SUPPORTED_CONTRACT_TYPES.join(", ")
            )),
        }
    }
    next = end;
    if next < contracts.len() {
        return ok_continue(&cursor_validate(
            next,
            &collector.issues,
            collector.dropped,
            collector.total,
        ));
    }
    let issues = collector.finish();
    ok_issues(&issues)
}

fn handle_generate_artifact(root: &Value) -> String {
    let dataset = match parse_dataset(root) {
        Ok(dataset) => dataset,
        Err(error) => return error_reply(&error),
    };
    if let Err(error) = validate_period(&dataset.period_from, &dataset.period_to, &dataset.timezone)
    {
        return error_reply(&error);
    }
    let workers = match parse_workers(root) {
        Ok(workers) => workers,
        Err(error) => return error_reply(&error),
    };
    let pay_codes = match parse_pay_codes(root) {
        Ok(pay_codes) => pay_codes,
        Err(error) => return error_reply(&error),
    };
    let plan = match build_plan(&workers, &pay_codes, &dataset) {
        Ok(plan) => plan,
        Err(error) => return error_reply(&error),
    };
    let bytes = match render_artifact_with_limit(
        &plan,
        &dataset.period_from,
        &dataset.period_to,
        &dataset.timezone,
        MAX_ARTIFACT_BYTES,
    ) {
        Ok(bytes) => bytes,
        Err(error) => return error_reply(&error),
    };
    let content = match String::from_utf8(bytes.clone()) {
        Ok(content) => content,
        Err(_) => return error_reply(&validation("Deel artifact is not valid UTF-8")),
    };
    let filename = format!(
        "deel-payroll-{}-to-{}.json",
        dataset.period_from, dataset.period_to
    );
    ok_artifact(&filename, &content, bytes.len())
}

fn submit_success_reply(created: &[String]) -> String {
    let reference = created.join(",");
    if reference.len() > MAX_PROVIDER_REFERENCE_BYTES {
        return error_reply(&unavailable(format!(
            "Deel shift reference is {} bytes, above the {MAX_PROVIDER_REFERENCE_BYTES}-byte cap",
            reference.len()
        )));
    }
    let detail = format!("recorded {} approved Deel shift(s)", created.len());
    ok_submit(&reference, &detail)
}

fn fail_after_reply(
    context: &str,
    original: ProviderError,
    force_uncertain: bool,
    created: &[String],
) -> String {
    let uncertain = force_uncertain || original.acceptance_unknown();
    let context = bound_detail(context, 800);
    if uncertain {
        let detail = bound_detail(
            &format!("{context}; {}", provider_error_text(&original)),
            MAX_ERROR_DETAIL_CHARS,
        );
        let final_error = match original {
            ProviderError::Network { .. } => ProviderError::Network { detail },
            _ => ProviderError::Unavailable {
                detail: Some(detail),
            },
        };
        return error_reply(&final_error);
    }
    if created.is_empty() {
        return error_reply(&original);
    }
    let remaining: Vec<String> = created.iter().rev().cloned().collect();
    let original_code = original.code().to_string();
    let original_detail = original.detail();
    let original_retry_after = original.retry_after_secs();
    let cursor = cursor_compensate(
        &remaining,
        &original_code,
        original_detail.as_deref(),
        original_retry_after,
        &context,
        &[],
    );
    ok_continue(&cursor)
}

fn push_failure(failures: &mut Vec<String>, text: String) {
    let current: usize = failures.iter().map(|failure| failure.len() + 2).sum();
    if current < 4000 {
        failures.push(bound_detail(&text, MAX_ERROR_DETAIL_CHARS));
    }
}

fn handle_compensate(cursor: &Value, target: &Target, transport: &mut dyn Transport) -> String {
    let mut remaining = match cursor_string_array(cursor, "remaining") {
        Ok(remaining) => remaining,
        Err(error) => return error_reply(&error),
    };
    for shift_id in &remaining {
        if validate_shift_id(shift_id).is_err() {
            return error_reply(&cursor_invalid());
        }
    }
    let original_code = match cursor.get("original_code").and_then(Value::as_str) {
        Some(code) => code.to_string(),
        None => return error_reply(&cursor_invalid()),
    };
    let original_detail = match cursor.get("original_detail") {
        None | Some(Value::Null) => None,
        Some(Value::String(detail)) => Some(detail.clone()),
        Some(_) => return error_reply(&cursor_invalid()),
    };
    let original_retry_after = match cursor.get("original_retry_after") {
        None | Some(Value::Null) => None,
        Some(value) => match value.as_u64() {
            Some(secs) => Some(secs),
            None => return error_reply(&cursor_invalid()),
        },
    };
    let context = match cursor.get("context").and_then(Value::as_str) {
        Some(context) => context.to_string(),
        None => return error_reply(&cursor_invalid()),
    };
    let mut failures = match cursor_string_array(cursor, "failures") {
        Ok(failures) => failures,
        Err(error) => return error_reply(&error),
    };
    let batch_count = core::cmp::min(DELETE_BATCH, remaining.len());
    let batch: Vec<String> = remaining.drain(0..batch_count).collect();
    for shift_id in &batch {
        let path = format!("/time-tracking/shifts/{shift_id}");
        match send_target(target, transport, Method::Delete, &path, None, None) {
            Ok(response) => match response.status {
                200 | 204 | 404 => {}
                202 => push_failure(
                    &mut failures,
                    format!(
                        "delete {shift_id} returned HTTP 202 (deletion pending, not confirmed)"
                    ),
                ),
                _ => {
                    let summary = response_summary(&response);
                    push_failure(
                        &mut failures,
                        format!("delete {shift_id} failed: {summary}"),
                    );
                }
            },
            Err(error) => push_failure(
                &mut failures,
                format!("delete {shift_id} failed: {}", provider_error_text(&error)),
            ),
        }
    }
    if !remaining.is_empty() {
        let cursor = cursor_compensate(
            &remaining,
            &original_code,
            original_detail.as_deref(),
            original_retry_after,
            &context,
            &failures,
        );
        return ok_continue(&cursor);
    }
    if failures.is_empty() {
        return error_reply_fields(
            &original_code,
            original_detail.as_deref(),
            original_retry_after,
        );
    }
    let original_text = provider_error_text_parts(&original_code, original_detail.as_deref());
    let detail = bound_detail(
        &format!(
            "{context}; original failure {original_text}; compensation failed: {}",
            failures.join("; ")
        ),
        MAX_ERROR_DETAIL_CHARS,
    );
    error_reply(&unavailable(detail))
}

fn parse_submit_cursor(
    cursor: &Value,
    plan_len: usize,
) -> Result<(usize, Vec<String>), ProviderError> {
    let next = cursor_usize(cursor, "next")?;
    if next > plan_len {
        return Err(cursor_invalid());
    }
    let created = cursor_string_array(cursor, "created")?;
    for shift_id in &created {
        validate_shift_id(shift_id).map_err(|_| cursor_invalid())?;
    }
    if created.len() != next {
        return Err(cursor_invalid());
    }
    Ok((next, created))
}

fn handle_submit(root: &Value, transport: &mut dyn Transport) -> String {
    let cursor = root.get("cursor").filter(|value| !value.is_null());
    if let Some(cursor) = cursor {
        match cursor.get("kind").and_then(Value::as_str) {
            Some("compensate") => {
                let target = match resolve_target(root) {
                    Ok(target) => target,
                    Err(error) => return error_reply(&error),
                };
                return handle_compensate(cursor, &target, transport);
            }
            Some("submit") => {}
            _ => return error_reply(&cursor_invalid()),
        }
    }
    let idempotency_key = match root.get("idempotency_key").and_then(Value::as_str) {
        Some(key) if !key.trim().is_empty() => key,
        _ => {
            return error_reply(&validation(
                "a Deel submission requires a non-empty idempotency key",
            ))
        }
    };
    let target = match resolve_target(root) {
        Ok(target) => target,
        Err(error) => return error_reply(&error),
    };
    let workers = match parse_workers(root) {
        Ok(workers) => workers,
        Err(error) => return error_reply(&error),
    };
    let pay_codes = match parse_pay_codes(root) {
        Ok(pay_codes) => pay_codes,
        Err(error) => return error_reply(&error),
    };
    let dataset = match parse_dataset(root) {
        Ok(dataset) => dataset,
        Err(error) => return error_reply(&error),
    };
    let plan = match build_plan(&workers, &pay_codes, &dataset) {
        Ok(plan) => plan,
        Err(error) => return error_reply(&error),
    };
    if plan.is_empty() {
        return error_reply(&validation(
            "the Deel export contains no approved shifts to submit",
        ));
    }
    let (mut next, mut created) = match cursor {
        Some(cursor) => match parse_submit_cursor(cursor, plan.len()) {
            Ok(state) => state,
            Err(error) => return error_reply(&error),
        },
        None => (0, Vec::new()),
    };
    let total = plan.len();
    if next == total {
        return submit_success_reply(&created);
    }
    let end = core::cmp::min(next.saturating_add(SUBMIT_BATCH), total);
    for index in next..end {
        let shift = &plan[index];
        let shift_context = format!(
            "Deel submission failed at shift {}/{} (contract {}, date {}, type {})",
            index + 1,
            total,
            shift.contract_id,
            shift.date,
            shift.shift_type
        );
        let key = shift_key(shift);
        let post_key = derive_idempotency_key(idempotency_key, &key, "post");
        let body = render_shift_body(shift, &dataset.timezone);
        let response = match send_target(
            &target,
            transport,
            Method::Post,
            "/time-tracking/shifts",
            Some(&body),
            Some(&post_key),
        ) {
            Ok(response) => response,
            Err(error) => return fail_after_reply(&shift_context, error, false, &created),
        };
        if !(200..300).contains(&response.status) {
            let idempotency_conflict = response.status == 409
                && response_error_codes(&response)
                    .iter()
                    .any(|code| code == "IDEMPOTENCY_CONFLICT" || code == "IDEMPOTENCY_KEY_REUSED");
            let error = map_deel_error(&response);
            return fail_after_reply(&shift_context, error, idempotency_conflict, &created);
        }
        let value = match decode_json_object(&response, "created shift") {
            Ok(value) => value,
            Err(error) => return fail_after_reply(&shift_context, error, true, &created),
        };
        let data = match value.get("data").and_then(Value::as_object) {
            Some(data) => data,
            None => {
                return fail_after_reply(
                    &shift_context,
                    unavailable("Deel returned a created shift response without a data object"),
                    true,
                    &created,
                )
            }
        };
        let shift_id = match data.get("id").and_then(Value::as_str) {
            Some(id) => match validate_shift_id(id) {
                Ok(()) => id.to_string(),
                Err(_) => {
                    return fail_after_reply(
                        &shift_context,
                        unavailable("Deel returned a created shift ID that is not path-safe"),
                        true,
                        &created,
                    )
                }
            },
            None => {
                return fail_after_reply(
                    &shift_context,
                    unavailable("Deel returned a created shift response without a shift ID"),
                    true,
                    &created,
                )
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
            let patch_key = derive_idempotency_key(idempotency_key, &key, "approve");
            let patch_context = format!(
                "Deel approval failed for shift {}/{} (shift ID {shift_id}, contract {}, date {}, type {})",
                index + 1,
                total,
                shift.contract_id,
                shift.date,
                shift.shift_type
            );
            let path = format!("/time-tracking/shifts/{shift_id}");
            let patch_body = "{\"data\":{\"status\":\"APPROVED\"}}";
            let patch_response = match send_target(
                &target,
                transport,
                Method::Patch,
                &path,
                Some(patch_body),
                Some(&patch_key),
            ) {
                Ok(response) => response,
                Err(error) => return fail_after_reply(&patch_context, error, true, &created),
            };
            if !(200..300).contains(&patch_response.status) {
                let error = map_deel_error(&patch_response);
                return fail_after_reply(&patch_context, error, true, &created);
            }
            let patch_value = match decode_json_object(&patch_response, "approved shift") {
                Ok(value) => value,
                Err(error) => return fail_after_reply(&patch_context, error, true, &created),
            };
            let patch_status = patch_value
                .get("data")
                .and_then(Value::as_object)
                .and_then(|data| data.get("status"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !patch_status.eq_ignore_ascii_case("APPROVED") {
                let verify_response =
                    match send_target(&target, transport, Method::Get, &path, None, None) {
                        Ok(response) => response,
                        Err(error) => {
                            return fail_after_reply(&patch_context, error, true, &created)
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
                return fail_after_reply(&patch_context, error, true, &created);
            }
            continue;
        }
        let error = unavailable(format!(
            "Deel returned unexpected shift status {:?} after creation",
            bound_detail(status, 80)
        ));
        return fail_after_reply(&shift_context, error, true, &created);
    }
    next = end;
    if next < total {
        return ok_continue(&cursor_submit(next, &created));
    }
    submit_success_reply(&created)
}

fn handle_fetch_status(root: &Value, transport: &mut dyn Transport) -> String {
    let provider_reference = root
        .get("provider_reference")
        .and_then(Value::as_str)
        .unwrap_or("");
    let ids = match parse_provider_reference(provider_reference) {
        Ok(ids) => ids,
        Err(error) => return error_reply(&error),
    };
    let target = match resolve_target(root) {
        Ok(target) => target,
        Err(error) => return error_reply(&error),
    };
    let cursor = root.get("cursor").filter(|value| !value.is_null());
    let (mut next, mut pending, mut failed, mut missing) = match cursor {
        Some(cursor) => {
            if cursor.get("kind").and_then(Value::as_str) != Some("fetch_status") {
                return error_reply(&cursor_invalid());
            }
            let next = match cursor_usize(cursor, "next") {
                Ok(next) => next,
                Err(error) => return error_reply(&error),
            };
            let pending = match cursor_usize(cursor, "pending") {
                Ok(pending) => pending,
                Err(error) => return error_reply(&error),
            };
            let failed = match cursor_string_array(cursor, "failed") {
                Ok(failed) => failed,
                Err(error) => return error_reply(&error),
            };
            let missing = match cursor_string_array(cursor, "missing") {
                Ok(missing) => missing,
                Err(error) => return error_reply(&error),
            };
            (next, pending, failed, missing)
        }
        None => (0, 0, Vec::new(), Vec::new()),
    };
    let total = ids.len();
    if next > total {
        return error_reply(&cursor_invalid());
    }
    let end = core::cmp::min(next.saturating_add(FETCH_BATCH), total);
    for id in &ids[next..end] {
        let path = format!("/time-tracking/shifts/{id}");
        let response = match send_target(&target, transport, Method::Get, &path, None, None) {
            Ok(response) => response,
            Err(error) => return error_reply(&error),
        };
        if response.status == 404 {
            missing.push(id.clone());
            continue;
        }
        let response = match ensure_success(response) {
            Ok(response) => response,
            Err(error) => return error_reply(&error),
        };
        let value = match decode_json_object(&response, "shift") {
            Ok(value) => value,
            Err(error) => return error_reply(&error),
        };
        let data = match value.get("data").and_then(Value::as_object) {
            Some(data) => data,
            None => {
                return error_reply(&unavailable(format!(
                    "Deel shift response for {id} is missing the data object"
                )))
            }
        };
        let Some(status) = data.get("status").and_then(Value::as_str).map(str::trim) else {
            return error_reply(&unavailable(format!(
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
    next = end;
    if next < total {
        return ok_continue(&cursor_fetch(next, pending, &failed, &missing));
    }
    let (state, detail) = if !failed.is_empty() {
        (
            "failed",
            Some(bound_detail(&failed.join("; "), MAX_ERROR_DETAIL_CHARS)),
        )
    } else if !missing.is_empty() {
        (
            "unknown",
            Some(bound_detail(
                &format!("Deel shift(s) not found: {}", missing.join(", ")),
                MAX_ERROR_DETAIL_CHARS,
            )),
        )
    } else if pending > 0 {
        (
            "submitted",
            Some(format!(
                "{pending} of {total} Deel shift(s) are still pending approval"
            )),
        )
    } else {
        ("succeeded", None)
    };
    ok_status(provider_reference, state, detail.as_deref())
}

// --- entry point ---------------------------------------------------------------

fn handle_value(root: &Value, transport: &mut dyn Transport) -> String {
    let method = root.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "test_connection" => handle_test_connection(root, transport),
        "validate_mappings" => handle_validate_mappings(root, transport),
        "generate_artifact" => handle_generate_artifact(root),
        "submit" => handle_submit(root, transport),
        "fetch_status" => handle_fetch_status(root, transport),
        other => error_reply(&configuration(format!("unknown method `{other}`"))),
    }
}

fn handle_with_transport(input: &[u8], transport: &mut dyn Transport) -> Vec<u8> {
    let output = match parse_json(input) {
        Ok(root) => handle_value(&root, transport),
        Err(()) => error_reply(&configuration("request is not valid JSON")),
    };
    if output.len() > MAX_REPLY_BYTES {
        return error_reply(&validation(format!(
            "generated Deel reply is {} bytes, above the {MAX_REPLY_BYTES}-byte plugin reply limit; nothing was generated or truncated",
            output.len()
        )))
        .into_bytes();
    }
    output.into_bytes()
}

#[allow(dead_code)]
fn handle(input: &[u8]) -> Vec<u8> {
    let mut transport = HostTransport;
    handle_with_transport(input, &mut transport)
}

#[cfg(target_arch = "wasm32")]
marula_pdk::plugin!(handle);
