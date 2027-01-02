//! First-party Dropbox Sign e-signature provider plugin (issue #406).
//!
//! Surfaces ONE esign provider declaration (`id: dropbox_sign`) built on the
//! additive v1 host entries:
//!
//! * credentials never enter this guest — `api_key` is injected parent-side as
//!   `Authorization: Basic base64(api_key:)` on the `dropbox_sign` egress
//!   profile, and `hmac_verify("dropbox_sign_webhook", ...)` checks webhook
//!   signatures against the stored event hash key;
//! * the snapshot PDF travels through an invocation-bound SLOT: `http_upload`
//!   streams it as multipart form data and `http_download` streams the signed
//!   copy into an output slot, so document bytes never cross guest memory.
//!
//! Methods: `test_connection`, `create_envelope`, `void_envelope`,
//! `fetch_status`, `download_signed_copy`, `verify_webhook`. Replies are
//! `{"ok":true,...}` or `{"ok":false,"error":{"code","detail"}}` using the
//! `core-esign` provider error codes.
//!
//! Boundary: Dropbox Sign captures the signature and owns the legal envelope.
//! This plugin does not send Marula email, mutate quote/contract status or
//! touch the ticket `sign_offs` witness feature.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

/// ABI output cap: the complete JSON reply must fit in 1 MiB.
pub const MAX_REPLY_BYTES: usize = 1024 * 1024;
/// Default Dropbox Sign API base; a connection may override it within the
/// manifest's consented egress allowlist.
pub const DEFAULT_BASE_URL: &str = "https://api.hellosign.com/v3";
const API_PROFILE: &str = "dropbox_sign";
const WEBHOOK_PROFILE: &str = "dropbox_sign_webhook";

// --- minimal JSON reader/writer (no serde in the guest) -----------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Num(text) => text.parse().ok(),
            _ => None,
        }
    }

    /// String or numeric scalar as text (Dropbox Sign sends some ids and
    /// timestamps as JSON numbers).
    fn as_text(&self) -> Option<&str> {
        match self {
            Json::Str(text) | Json::Num(text) => Some(text),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(items) => Some(items),
            _ => None,
        }
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn parse(mut self) -> Result<Json, ()> {
        let value = self.value()?;
        self.skip_ws();
        if self.pos == self.bytes.len() {
            Ok(value)
        } else {
            Err(())
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn value(&mut self) -> Result<Json, ()> {
        self.skip_ws();
        match self.peek().ok_or(())? {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.literal(b"true", Json::Bool(true)),
            b'f' => self.literal(b"false", Json::Bool(false)),
            b'n' => self.literal(b"null", Json::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(()),
        }
    }

    fn literal(&mut self, text: &[u8], value: Json) -> Result<Json, ()> {
        if self.bytes.get(self.pos..self.pos + text.len()) == Some(text) {
            self.pos += text.len();
            Ok(value)
        } else {
            Err(())
        }
    }

    fn number(&mut self) -> Result<Json, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(());
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(());
            }
        }
        let text = core::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| ())?;
        Ok(Json::Num(text.to_string()))
    }

    fn string(&mut self) -> Result<String, ()> {
        if self.peek() != Some(b'"') {
            return Err(());
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let b = self.peek().ok_or(())?;
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.peek().ok_or(())?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                if self.peek() != Some(b'\\') {
                                    return Err(());
                                }
                                self.pos += 1;
                                if self.peek() != Some(b'u') {
                                    return Err(());
                                }
                                self.pos += 1;
                                let low = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(());
                                }
                                let scalar = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                out.push(char::from_u32(scalar).ok_or(())?);
                            } else {
                                out.push(char::from_u32(code).ok_or(())?);
                            }
                        }
                        _ => return Err(()),
                    }
                }
                b if b < 0x20 => return Err(()),
                _ => {
                    let start = self.pos - 1;
                    let width = match b {
                        0x00..=0x7F => 1,
                        0xC2..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        0xF0..=0xF4 => 4,
                        _ => return Err(()),
                    };
                    if start + width > self.bytes.len() {
                        return Err(());
                    }
                    let chunk = &self.bytes[start..start + width];
                    out.push_str(core::str::from_utf8(chunk).map_err(|_| ())?);
                    self.pos = start + width;
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, ()> {
        let mut value = 0u32;
        for _ in 0..4 {
            let b = self.peek().ok_or(())?;
            self.pos += 1;
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u32,
                b'a'..=b'f' => (b - b'a' + 10) as u32,
                b'A'..=b'F' => (b - b'A' + 10) as u32,
                _ => return Err(()),
            };
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn array(&mut self) -> Result<Json, ()> {
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(()),
            }
        }
    }

    fn object(&mut self) -> Result<Json, ()> {
        self.pos += 1;
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(pairs));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(());
            }
            self.pos += 1;
            let value = self.value()?;
            pairs.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(pairs));
                }
                _ => return Err(()),
            }
        }
    }
}

fn parse_json(input: &[u8]) -> Result<Json, ()> {
    Parser::new(input).parse()
}

fn write_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn field_str(out: &mut String, key: &str, value: &str, comma: bool) {
    if comma {
        out.push(',');
    }
    write_json_string(out, key);
    out.push(':');
    write_json_string(out, value);
}

fn err(code: &str, detail: &str) -> String {
    let mut out = String::from("{\"ok\":false,\"error\":{\"code\":");
    write_json_string(&mut out, code);
    out.push_str(",\"detail\":");
    write_json_string(&mut out, detail);
    out.push_str("}}");
    out
}

fn truncate(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    value.chars().take(max_chars).collect()
}

// --- host calls ----------------------------------------------------------------

trait HostCalls {
    fn http_request(&self, profile: &str, request: &str) -> Result<Vec<u8>, &'static str>;
    fn http_upload(
        &self,
        profile: &str,
        request: &str,
        slot: &str,
    ) -> Result<Vec<u8>, &'static str>;
    fn http_download(
        &self,
        profile: &str,
        request: &str,
        slot: &str,
    ) -> Result<Vec<u8>, &'static str>;
    fn hmac_verify(
        &self,
        profile: &str,
        message: &str,
        signature: &str,
    ) -> Result<Vec<u8>, &'static str>;
}

#[cfg(target_arch = "wasm32")]
struct WasmCalls;

#[cfg(target_arch = "wasm32")]
impl HostCalls for WasmCalls {
    fn http_request(&self, profile: &str, request: &str) -> Result<Vec<u8>, &'static str> {
        marula_pdk::host::http_request(profile, request).map_err(|r| r.as_str())
    }

    fn http_upload(
        &self,
        profile: &str,
        request: &str,
        slot: &str,
    ) -> Result<Vec<u8>, &'static str> {
        marula_pdk::host::http_upload(profile, request, slot).map_err(|r| r.as_str())
    }

    fn http_download(
        &self,
        profile: &str,
        request: &str,
        slot: &str,
    ) -> Result<Vec<u8>, &'static str> {
        marula_pdk::host::http_download(profile, request, slot).map_err(|r| r.as_str())
    }

    fn hmac_verify(
        &self,
        profile: &str,
        message: &str,
        signature: &str,
    ) -> Result<Vec<u8>, &'static str> {
        marula_pdk::host::hmac_verify(profile, message, signature).map_err(|r| r.as_str())
    }
}

// --- request helpers -----------------------------------------------------------

struct Context {
    base_url: String,
    test_mode: bool,
}

fn parse_context(root: &Json) -> Context {
    let context = root.get("context");
    let base_url = context
        .and_then(|c| c.get("base_url"))
        .and_then(Json::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_BASE_URL)
        .trim_end_matches('/')
        .to_string();
    let test_mode = context
        .and_then(|c| c.get("settings"))
        .and_then(|s| s.get("test_mode"))
        .map(|v| match v {
            Json::Bool(b) => *b,
            Json::Str(s) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
            _ => false,
        })
        .unwrap_or(false);
    Context {
        base_url,
        test_mode,
    }
}

/// The HTTP envelope a host call returns: status + body text.
struct RawResponse {
    status: u16,
    body: String,
}

fn parse_host_response(bytes: &[u8]) -> Result<RawResponse, String> {
    let json = parse_json(bytes).map_err(|_| err("invalid_response", "host reply was not JSON"))?;
    let status = json
        .get("status")
        .and_then(Json::as_i64)
        .and_then(|v| u16::try_from(v).ok())
        .ok_or_else(|| err("invalid_response", "host reply has no status"))?;
    let body = json
        .get("body")
        .and_then(Json::as_str)
        .unwrap_or("")
        .to_string();
    Ok(RawResponse { status, body })
}

fn provider_detail(body: &str) -> String {
    if let Ok(json) = parse_json(body.as_bytes()) {
        let error = json.get("error").unwrap_or(&json);
        let name = error
            .get("name")
            .and_then(Json::as_str)
            .or_else(|| error.get("error_name").and_then(Json::as_str))
            .or_else(|| json.get("error_name").and_then(Json::as_str))
            .unwrap_or("");
        let message = error
            .get("message")
            .and_then(Json::as_str)
            .or_else(|| error.get("error_msg").and_then(Json::as_str))
            .or_else(|| error.get("error_message").and_then(Json::as_str))
            .or_else(|| json.get("error_msg").and_then(Json::as_str))
            .unwrap_or("");
        if !message.is_empty() {
            if name.is_empty() {
                return truncate(message, 400);
            }
            return truncate(&format!("{name}: {message}"), 400);
        }
    }
    truncate(body.trim(), 400)
}

/// Maps a Dropbox Sign HTTP status + body onto the seam's typed error codes.
fn status_error(status: u16, body: &str) -> String {
    let detail = provider_detail(body);
    match status {
        400 | 422 => {
            let lowered = detail.to_ascii_lowercase();
            if lowered.contains("email")
                || lowered.contains("signer")
                || lowered.contains("recipient")
            {
                err("recipient_rejected", &detail)
            } else {
                err("document_rejected", &detail)
            }
        }
        401 | 403 => err("auth_failed", &detail),
        408 => err("timeout_ambiguous", &detail),
        429 => err("rate_limited", &detail),
        500..=599 => err("provider_unavailable", &detail),
        _ => err("invalid_response", &format!("HTTP {status}: {detail}")),
    }
}

fn host_refusal_error(
    refusal: &str,
    ambiguous_on_transport: bool,
) -> String {
    if refusal.contains("credential_refused") {
        return err("auth_failed", "the stored API key could not be presented");
    }
    if refusal.contains("egress_profile_missing") || refusal.contains("slot_") {
        return err("configuration_error", "the invocation context is missing a required profile or slot");
    }
    if refusal.contains("capability_not_granted") {
        return err("configuration_error", "the ingress provider grant is missing");
    }
    if refusal.contains("egress_transport_failed") {
        return if ambiguous_on_transport {
            err(
                "timeout_ambiguous",
                "the provider call did not complete; the outcome is unknown",
            )
        } else {
            err("network_confirmed", refusal)
        };
    }
    if refusal.contains("egress_host_denied") || refusal.contains("egress_scheme_denied") {
        // The parent refused the URL before any socket existed: a confirmed
        // configuration error, never an ambiguous send.
        return err("configuration_error", refusal);
    }
    if refusal.contains("egress_response_too_large") {
        return if ambiguous_on_transport {
            err(
                "timeout_ambiguous",
                "the provider call did not complete; the outcome is unknown",
            )
        } else {
            err("network_confirmed", refusal)
        };
    }
    if refusal.contains("egress_response_refused") {
        return if ambiguous_on_transport {
            err(
                "timeout_ambiguous",
                "the provider call returned an unreadable body; the outcome is unknown",
            )
        } else {
            err("invalid_response", refusal)
        };
    }
    if refusal.contains("not_implemented") {
        return err("unsupported_operation", refusal);
    }
    if ambiguous_on_transport {
        err("timeout_ambiguous", refusal)
    } else {
        err("network_error", refusal)
    }
}

fn signature_request_from_body(body: &str) -> Result<Json, String> {
    let json = parse_json(body.as_bytes())
        .map_err(|_| err("invalid_response", "provider response was not JSON"))?;
    json.get("signature_request")
        .cloned()
        .ok_or_else(|| err("invalid_response", "provider response has no signature_request"))
}

/// Whether a Dropbox Sign signature status still accepts a reminder. Closed
/// states (`signed`, `completed`, `success`, `declined`, `expired`, `error`)
/// are never reminded; only outstanding signers are.
fn pending_signature(code: &str) -> bool {
    matches!(
        code.trim().to_ascii_lowercase().as_str(),
        "awaiting_signature" | "sent" | "viewed" | "awaiting"
    )
}

fn recipient_status(code: &str, last_viewed_at: Option<&str>) -> &'static str {
    match code.trim().to_ascii_lowercase().as_str() {
        "signed" | "completed" | "success" => "signed",
        "declined" => "declined",
        "viewed" => "viewed",
        "sent" | "awaiting_signature" | "awaiting" => {
            if last_viewed_at.is_some_and(|value| !value.trim().is_empty()) {
                "viewed"
            } else {
                "sent"
            }
        }
        _ => "pending",
    }
}

fn recipients_json(out: &mut String, sr: &Json) {
    out.push_str(",\"recipients\":[");
    let mut first = true;
    if let Some(signatures) = sr.get("signatures").and_then(Json::as_array) {
        for signature in signatures {
            let email = signature
                .get("signer_email_address")
                .and_then(Json::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default();
            if email.is_empty() {
                continue;
            }
            let last_viewed = signature.get("last_viewed_at").and_then(Json::as_text);
            let status = recipient_status(
                signature
                    .get("status_code")
                    .and_then(Json::as_str)
                    .unwrap_or(""),
                last_viewed,
            );
            if !first {
                out.push(',');
            }
            first = false;
            out.push('{');
            field_str(out, "email", &email, false);
            field_str(out, "status", status, true);
            out.push('}');
        }
    }
    out.push(']');
}

fn sr_status(sr: &Json) -> &'static str {
    if sr.get("has_error").and_then(Json::as_bool) == Some(true) {
        return "error";
    }
    if sr.get("is_declined").and_then(Json::as_bool) == Some(true) {
        return "declined";
    }
    if sr.get("is_complete").and_then(Json::as_bool) == Some(true) {
        return "signed";
    }
    let mut saw_progress = false;
    if let Some(signatures) = sr.get("signatures").and_then(Json::as_array) {
        let mut saw_expired = false;
        for signature in signatures {
            let viewed_timestamp = signature
                .get("last_viewed_at")
                .and_then(Json::as_text)
                .is_some_and(|value| !value.trim().is_empty());
            match signature.get("status_code").and_then(Json::as_str).unwrap_or("") {
                "expired" => saw_expired = true,
                "viewed" | "signed" | "completed" | "success" | "declined" => {
                    saw_progress = true
                }
                _ if viewed_timestamp => saw_progress = true,
                _ => {}
            }
        }
        if saw_expired {
            return "expired";
        }
    }
    if saw_progress {
        "viewed"
    } else {
        "sent"
    }
}

fn sr_id(sr: &Json) -> Option<&str> {
    sr.get("signature_request_id").and_then(Json::as_str)
}

// --- methods -------------------------------------------------------------------

fn test_connection(root: &Json, host: &dyn HostCalls) -> String {
    let ctx = parse_context(root);
    let request = format!(
        "{{\"method\":\"GET\",\"url\":\"{}/account\",\"headers\":{{}},\"body\":null}}",
        escape_url_component_for_json(&ctx.base_url)
    );
    match host.http_request(API_PROFILE, &request) {
        Ok(bytes) => match parse_host_response(&bytes) {
            Ok(response) if response.status == 200 => {
                let label = parse_json(response.body.as_bytes())
                    .ok()
                    .and_then(|json| {
                        json.get("account")
                            .and_then(|a| a.get("email_address"))
                            .and_then(Json::as_str)
                            .map(str::to_string)
                    });
                let mut out = String::from("{\"ok\":true,\"detail\":null,\"account_label\":");
                match label {
                    Some(label) => write_json_string(&mut out, &label),
                    None => out.push_str("null"),
                }
                out.push('}');
                out
            }
            Ok(response) => status_error(response.status, &response.body),
            Err(e) => e,
        },
        Err(refusal) => host_refusal_error(refusal, false),
    }
}

/// The base URL is admin-configured (validated upstream to https); it is
/// emitted verbatim inside a JSON string after escaping.
fn escape_url_component_for_json(url: &str) -> String {
    let mut out = String::new();
    write_json_string(&mut out, url);
    out[1..out.len() - 1].to_string()
}

fn signers_fields(root: &Json, ctx: &Context, out: &mut Vec<(String, String)>) -> Result<(), String> {
    let recipients = root
        .get("recipients")
        .and_then(Json::as_array)
        .ok_or_else(|| err("recipient_rejected", "recipients is missing"))?;
    let mut signers = Vec::new();
    let mut ccs = Vec::new();
    for recipient in recipients {
        let email = recipient
            .get("email")
            .and_then(Json::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("recipient_rejected", "a recipient has no email address"))?;
        let name = recipient
            .get("name")
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let role = recipient.get("role").and_then(Json::as_str).unwrap_or("signer");
        if role == "cc" {
            ccs.push(email);
        } else {
            if name.is_empty() {
                return Err(err(
                    "recipient_rejected",
                    "a signer needs a name for Dropbox Sign",
                ));
            }
            let order = recipient
                .get("routing_order")
                .and_then(Json::as_i64)
                .unwrap_or(1);
            signers.push((email, name, order));
        }
    }
    if signers.is_empty() {
        return Err(err("recipient_rejected", "at least one signer is required"));
    }
    for (index, (email, name, order)) in signers.iter().enumerate() {
        out.push((
            format!("signers[{index}][email_address]"),
            email.clone(),
        ));
        out.push((format!("signers[{index}][name]"), name.clone()));
        out.push((format!("signers[{index}][order]"), order.to_string()));
    }
    for (index, email) in ccs.iter().enumerate() {
        out.push((format!("cc_email_addresses[{index}]"), email.clone()));
    }
    if ctx.test_mode {
        out.push(("test_mode".to_string(), "1".to_string()));
    }
    Ok(())
}

fn build_upload_request(
    root: &Json,
    ctx: &Context,
    filename: &str,
    idempotency_key: &str,
) -> Result<String, String> {
    let mut fields = Vec::new();
    let subject = root.get("subject").and_then(Json::as_str).unwrap_or("");
    let message = root.get("message").and_then(Json::as_str).unwrap_or("");
    fields.push(("subject".to_string(), subject.to_string()));
    if !message.is_empty() {
        fields.push(("message".to_string(), message.to_string()));
    }
    fields.push(("title".to_string(), truncate(subject, 200)));
    if let Some(Json::Obj(pairs)) = root.get("metadata") {
        for (key, value) in pairs {
            if key.is_empty() || key.chars().count() > 40 {
                continue;
            }
            if let Some(text) = value.as_str() {
                if text.chars().count() <= 1000 {
                    fields.push((format!("metadata[{key}]"), text.to_string()));
                }
            }
        }
    }
    signers_fields(root, ctx, &mut fields)?;

    let mut out = String::from("{\"method\":\"POST\",\"url\":\"");
    out.push_str(&escape_url_component_for_json(&format!(
        "{}/signature_request/send",
        ctx.base_url
    )));
    out.push_str("\",\"headers\":{");
    if !idempotency_key.is_empty() {
        write_json_string(&mut out, "Idempotency-Key");
        out.push(':');
        write_json_string(&mut out, idempotency_key);
    }
    out.push_str("},\"fields\":{");
    for (index, (key, value)) in fields.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write_json_string(&mut out, key);
        out.push(':');
        write_json_string(&mut out, value);
    }
    out.push('}');
    field_str(&mut out, "file_field", "files[0]", true);
    field_str(&mut out, "filename", filename, true);
    field_str(&mut out, "content_type", "application/pdf", true);
    out.push('}');
    Ok(out)
}

fn create_envelope(root: &Json, host: &dyn HostCalls) -> String {
    let ctx = parse_context(root);
    let filename = match root.get("filename").and_then(Json::as_str) {
        Some(name) if !name.is_empty() => name,
        _ => return err("document_rejected", "snapshot filename is missing"),
    };
    let idempotency_key = root
        .get("idempotency_key")
        .and_then(Json::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    let slot = root
        .get("document_slot")
        .and_then(Json::as_str)
        .unwrap_or("document");
    let request = match build_upload_request(root, &ctx, filename, idempotency_key) {
        Ok(request) => request,
        Err(e) => return e,
    };
    match host.http_upload(API_PROFILE, &request, slot) {
        Ok(bytes) => match parse_host_response(&bytes) {
            Ok(response) if (200..300).contains(&response.status) => {
                let sr = match signature_request_from_body(&response.body) {
                    Ok(sr) => sr,
                    Err(_) => {
                        return err(
                            "timeout_ambiguous",
                            "the provider send response could not be read; the outcome is unknown",
                        )
                    }
                };
                let Some(envelope_id) = sr_id(&sr).filter(|id| !id.is_empty()) else {
                    return err(
                        "timeout_ambiguous",
                        "the provider send response carried no signature_request_id; the outcome is unknown",
                    );
                };
                let mut out = String::from("{\"ok\":true,\"envelope_id\":");
                write_json_string(&mut out, envelope_id);
                field_str(&mut out, "status", "sent", true);
                out.push('}');
                out
            }
            // Dropbox Sign documents a completed HTTP 500 as indeterminate for
            // send: the envelope may already exist. Never downgrade to a
            // retryable provider_unavailable for create.
            Ok(response) if response.status >= 500 => err(
                "timeout_ambiguous",
                &format!(
                    "provider send returned HTTP {}; the outcome is unknown",
                    response.status
                ),
            ),
            Ok(response) => status_error(response.status, &response.body),
            Err(e) => e,
        },
        Err(refusal) => host_refusal_error(refusal, true),
    }
}

fn envelope_from_path(root: &Json) -> Result<String, String> {
    root.get("envelope_id")
        .and_then(Json::as_str)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s.len() <= 200 && !s.contains('/') && !s.contains('?'))
        .ok_or_else(|| err("invalid_response", "envelope_id is missing or invalid"))
}

fn void_envelope(root: &Json, host: &dyn HostCalls) -> String {
    // Dropbox Sign's HTTP 200 accepts the cancellation into its queue; the
    // provider confirms the terminal cancellation later through the
    // `signature_request_canceled` callback (or a status fetch). The core
    // void flow records the accepted cancellation request.
    let ctx = parse_context(root);
    let envelope_id = match envelope_from_path(root) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let url = format!(
        "{}/signature_request/cancel/{envelope_id}",
        ctx.base_url
    );
    let request = format!(
        "{{\"method\":\"POST\",\"url\":\"{}\",\"headers\":{{}},\"body\":\"{{}}\"}}",
        escape_url_component_for_json(&url)
    );
    match host.http_request(API_PROFILE, &request) {
        Ok(bytes) => match parse_host_response(&bytes) {
            Ok(response) if (200..300).contains(&response.status) => {
                "{\"ok\":true}".to_string()
            }
            Ok(response) => status_error(response.status, &response.body),
            Err(e) => e,
        },
        Err(refusal) => host_refusal_error(refusal, false),
    }
}

fn resend_envelope(root: &Json, host: &dyn HostCalls) -> String {
    let ctx = parse_context(root);
    let envelope_id = match envelope_from_path(root) {
        Ok(id) => id,
        Err(e) => return e,
    };
    // Dropbox Sign requires the signer's email address on each reminder.
    // Resolve the outstanding signers from the current signature request first.
    let status_url = format!("{}/signature_request/{envelope_id}", ctx.base_url);
    let status_request = format!(
        "{{\"method\":\"GET\",\"url\":\"{}\",\"headers\":{{}},\"body\":null}}",
        escape_url_component_for_json(&status_url)
    );
    let sr = match host.http_request(API_PROFILE, &status_request) {
        Ok(bytes) => match parse_host_response(&bytes) {
            Ok(response) if response.status == 200 => match signature_request_from_body(&response.body) {
                Ok(sr) => sr,
                Err(e) => return e,
            },
            Ok(response) => return status_error(response.status, &response.body),
            Err(e) => return e,
        },
        Err(refusal) => return host_refusal_error(refusal, false),
    };
    let mut emails = Vec::new();
    if let Some(signatures) = sr.get("signatures").and_then(Json::as_array) {
        for signature in signatures {
            let code = signature
                .get("status_code")
                .and_then(Json::as_str)
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !pending_signature(&code) {
                continue;
            }
            if let Some(email) = signature
                .get("signer_email_address")
                .and_then(Json::as_str)
                .map(str::trim)
                .filter(|email| !email.is_empty())
            {
                emails.push(email.to_string());
            }
        }
    }
    let remind_url = format!("{}/signature_request/remind/{envelope_id}", ctx.base_url);
    let mut first_error: Option<String> = None;
    for email in emails {
        let mut body = String::from("{\"email_address\":");
        write_json_string(&mut body, &email);
        body.push('}');
        let mut request = String::from("{\"method\":\"POST\",\"url\":\"");
        request.push_str(&escape_url_component_for_json(&remind_url));
        request.push_str("\",\"headers\":{\"Content-Type\":\"application/json\"},\"body\":");
        write_json_string(&mut request, &body);
        request.push('}');
        let failure = match host.http_request(API_PROFILE, &request) {
            Ok(bytes) => match parse_host_response(&bytes) {
                Ok(response) if (200..300).contains(&response.status) => None,
                Ok(response) => Some(status_error(response.status, &response.body)),
                Err(e) => Some(e),
            },
            Err(refusal) => Some(host_refusal_error(refusal, false)),
        };
        // Keep reminding the remaining outstanding signers even if one call
        // fails; report the first failure after every signer was attempted.
        if let Some(failure) = failure {
            if first_error.is_none() {
                first_error = Some(failure);
            }
        }
    }
    match first_error {
        Some(failure) => failure,
        None => "{\"ok\":true}".to_string(),
    }
}

fn fetch_status(root: &Json, host: &dyn HostCalls) -> String {
    let ctx = parse_context(root);
    let envelope_id = match envelope_from_path(root) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let url = format!("{}/signature_request/{envelope_id}", ctx.base_url);
    let request = format!(
        "{{\"method\":\"GET\",\"url\":\"{}\",\"headers\":{{}},\"body\":null}}",
        escape_url_component_for_json(&url)
    );
    match host.http_request(API_PROFILE, &request) {
        Ok(bytes) => match parse_host_response(&bytes) {
            Ok(response) if response.status == 200 => {
                let sr = match signature_request_from_body(&response.body) {
                    Ok(sr) => sr,
                    Err(e) => return e,
                };
                let status = sr_status(&sr);
                let mut out = String::from("{\"ok\":true,\"envelope_id\":");
                write_json_string(&mut out, &envelope_id);
                field_str(&mut out, "status", status, true);
                recipients_json(&mut out, &sr);
                out.push('}');
                out
            }
            // Dropbox Sign answers 410 (deleted) for a canceled or deleted
            // request; report the terminal voided state instead of a malformed
            // status error so reconciliation can close it out.
            Ok(response) if response.status == 410 => {
                let mut out = String::from("{\"ok\":true,\"envelope_id\":");
                write_json_string(&mut out, &envelope_id);
                field_str(&mut out, "status", "voided", true);
                out.push_str(",\"recipients\":[]}");
                out
            }
            Ok(response) => status_error(response.status, &response.body),
            Err(e) => e,
        },
        Err(refusal) => host_refusal_error(refusal, false),
    }
}

fn download_signed_copy(root: &Json, host: &dyn HostCalls) -> String {
    let ctx = parse_context(root);
    let envelope_id = match envelope_from_path(root) {
        Ok(id) => id,
        Err(e) => return e,
    };
    let pdf_slot = root
        .get("signed_pdf_slot")
        .and_then(Json::as_str)
        .unwrap_or("signed_pdf");
    let cert_slot = root
        .get("certificate_slot")
        .and_then(Json::as_str)
        .unwrap_or("");
    let pdf_url = format!(
        "{}/signature_request/files/{envelope_id}?file_type=pdf",
        ctx.base_url
    );
    let pdf_request = format!(
        "{{\"method\":\"GET\",\"url\":\"{}\",\"headers\":{{}}}}",
        escape_url_component_for_json(&pdf_url)
    );
    let pdf_meta = match host.http_download(API_PROFILE, &pdf_request, pdf_slot) {
        Ok(bytes) => match parse_json(&bytes) {
            Ok(meta) => meta,
            Err(()) => return err("invalid_response", "download metadata was not JSON"),
        },
        Err(refusal) => return host_refusal_error(refusal, false),
    };
    let pdf_status = pdf_meta
        .get("status")
        .and_then(Json::as_i64)
        .unwrap_or(0);
    match pdf_status {
        200 => {}
        // Dropbox Sign answers 409/425/503 while the completed PDF is still
        // being generated; that is a retryable wait, not a bad response.
        409 | 425 | 503 => {
            return err(
                "provider_unavailable",
                &format!("signed copy is not ready yet (HTTP {pdf_status})"),
            )
        }
        other => {
            let code = u16::try_from(other).unwrap_or(0);
            return status_error(code, "");
        }
    }
    let _ = cert_slot;

    let mut out = String::from("{\"ok\":true");
    field_str(&mut out, "signed_pdf_slot", pdf_slot, true);
    let pdf_bytes = pdf_meta
        .get("bytes")
        .and_then(Json::as_i64)
        .unwrap_or(0);
    out.push_str(&format!(",\"signed_pdf_bytes\":{pdf_bytes}"));
    out.push_str(",\"certificate_present\":false");
    out.push('}');
    out
}

fn webhook_status(event_type: &str, sr: &Json) -> Option<&'static str> {
    match event_type {
        "signature_request_sent" => Some("sent"),
        "signature_request_viewed" => Some("viewed"),
        "signature_request_signed" => {
            if sr.get("is_complete").and_then(Json::as_bool) == Some(true) {
                Some("signed")
            } else {
                Some("viewed")
            }
        }
        "signature_request_all_signed" => Some("signed"),
        "signature_request_downloadable" => {
            if sr.get("is_complete").and_then(Json::as_bool) == Some(true) {
                Some("signed")
            } else {
                None
            }
        }
        "signature_request_declined" => Some("declined"),
        "signature_request_canceled" | "signature_request_cancelled" => Some("voided"),
        "signature_request_expired" => Some("expired"),
        "signature_request_error"
        | "signature_request_invalid"
        | "file_error"
        | "unknown_error" => Some("error"),
        _ => None,
    }
}

fn verify_webhook(root: &Json, host: &dyn HostCalls) -> String {
    let raw_body = match root.get("raw_body").and_then(Json::as_str) {
        Some(body) if !body.is_empty() => body,
        _ => return err("webhook_malformed", "raw_body is missing"),
    };
    let payload = match parse_json(raw_body.as_bytes()) {
        Ok(payload) => payload,
        Err(()) => return err("webhook_malformed", "webhook body is not JSON"),
    };
    let Some(event) = payload.get("event") else {
        return err("webhook_malformed", "webhook body has no event object");
    };
    let event_type = event.get("event_type").and_then(Json::as_text).unwrap_or("");
    let event_time = event.get("event_time").and_then(Json::as_text).unwrap_or("");
    let event_hash = event.get("event_hash").and_then(Json::as_text).unwrap_or("");
    if event_type.is_empty() || event_time.is_empty() || event_hash.is_empty() {
        return err(
            "webhook_malformed",
            "event_type, event_time and event_hash are required",
        );
    }
    let message = format!("{event_time}{event_type}");
    let verified = match host.hmac_verify(WEBHOOK_PROFILE, &message, event_hash) {
        Ok(bytes) => parse_json(&bytes)
            .ok()
            .and_then(|json| json.get("valid").and_then(Json::as_bool))
            .unwrap_or(false),
        Err(refusal) => {
            if refusal.contains("credential_refused") {
                return err("secrets_unreadable", "webhook secret is not available");
            }
            return err("webhook_signature_invalid", refusal);
        }
    };
    if !verified {
        return err("webhook_signature_invalid", "signature did not match");
    }

    // Dropbox Sign places event and signature_request side by side at the
    // callback payload root; the JSON field is extracted from the multipart
    // body before this method runs.
    let sr = payload.get("signature_request").unwrap_or(&Json::Null);
    let Some(status) = webhook_status(event_type, sr) else {
        return "{\"ok\":true,\"events\":[]}".to_string();
    };
    let envelope_id = sr_id(sr).unwrap_or("");
    if envelope_id.is_empty() {
        return err("webhook_malformed", "signature_request_id is missing");
    }
    // Dropbox Sign's event_hash covers only the account key, event_time and
    // event_type, so two envelopes with the same event type in the same second
    // share it. Include the envelope id in the dedup key; a replay of the same
    // callback still produces the same id.
    let event_id = format!("{event_hash}:{event_type}:{envelope_id}");
    let mut out = String::from("{\"ok\":true,\"events\":[{");
    field_str(&mut out, "event_id", &event_id, false);
    field_str(&mut out, "envelope_id", envelope_id, true);
    field_str(&mut out, "status", status, true);
    recipients_json(&mut out, sr);
    field_str(&mut out, "occurred_at", event_time, true);
    field_str(&mut out, "detail", event_type, true);
    out.push_str("}]}");
    out
}

fn handle_value(root: &Json, host: &dyn HostCalls) -> String {
    let method = root.get("method").and_then(Json::as_str).unwrap_or("");
    match method {
        "test_connection" => test_connection(root, host),
        "create_envelope" => create_envelope(root, host),
        "void_envelope" => void_envelope(root, host),
        "resend_envelope" => resend_envelope(root, host),
        "fetch_status" => fetch_status(root, host),
        "download_signed_copy" => download_signed_copy(root, host),
        "verify_webhook" => verify_webhook(root, host),
        other => err("configuration_error", &format!("unknown method `{other}`")),
    }
}

fn handle_with(input: &[u8], host: &dyn HostCalls) -> Vec<u8> {
    let output = match parse_json(input) {
        Ok(root) => handle_value(&root, host),
        Err(()) => err("configuration_error", "request is not valid JSON"),
    };
    if output.len() > MAX_REPLY_BYTES {
        return err(
            "invalid_response",
            "provider plugin reply exceeds the 1 MiB ABI limit",
        )
        .into_bytes();
    }
    let _ = vec![0u8; 0];
    output.into_bytes()
}

#[cfg(target_arch = "wasm32")]
fn handle(input: &[u8]) -> Vec<u8> {
    handle_with(input, &WasmCalls)
}

#[cfg(target_arch = "wasm32")]
marula_pdk::plugin!(handle);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    /// Scripted host: `(profile, kind, slot) -> reply` with a recorded call log.
    #[derive(Default)]
    struct FakeCalls {
        http_request: Mutex<Vec<(String, String)>>,
        upload: Mutex<Vec<(String, String, String)>>,
        download: Mutex<Vec<(String, String, String)>>,
        hmac: Mutex<Vec<(String, String, String)>>,
        responses: Mutex<BTreeMap<String, Result<Vec<u8>, &'static str>>>,
        hmac_valid: Mutex<bool>,
    }

    impl FakeCalls {
        fn respond(&self, key: &str, value: serde_json::Value) {
            self.responses
                .lock()
                .unwrap()
                .insert(key.to_string(), Ok(serde_json::to_vec(&value).unwrap()));
        }

        fn respond_raw(&self, key: &str, value: &str) {
            let envelope = serde_json::json!({
                "status": 200,
                "headers": {},
                "body": value
            });
            self.respond(key, envelope);
        }

        fn refuse(&self, key: &str, refusal: &'static str) {
            self.responses
                .lock()
                .unwrap()
                .insert(key.to_string(), Err(refusal));
        }
    }

    impl HostCalls for FakeCalls {
        fn http_request(&self, profile: &str, request: &str) -> Result<Vec<u8>, &'static str> {
            self.http_request
                .lock()
                .unwrap()
                .push((profile.to_string(), request.to_string()));
            let key = serde_json::from_str::<serde_json::Value>(request)
                .ok()
                .and_then(|v| v["url"].as_str().map(str::to_string))
                .map(|url| url.replace("https://api.hellosign.com/v3", ""))
                .unwrap_or_default();
            self.responses
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .unwrap_or_else(|| Err("egress_host_denied"))
        }

        fn http_upload(
            &self,
            profile: &str,
            request: &str,
            slot: &str,
        ) -> Result<Vec<u8>, &'static str> {
            self.upload.lock().unwrap().push((
                profile.to_string(),
                request.to_string(),
                slot.to_string(),
            ));
            self.responses
                .lock()
                .unwrap()
                .get("/signature_request/send")
                .cloned()
                .unwrap_or_else(|| Err("egress_host_denied"))
        }

        fn http_download(
            &self,
            profile: &str,
            request: &str,
            slot: &str,
        ) -> Result<Vec<u8>, &'static str> {
            self.download.lock().unwrap().push((
                profile.to_string(),
                request.to_string(),
                slot.to_string(),
            ));
            let url = serde_json::from_str::<serde_json::Value>(request)
                .ok()
                .and_then(|v| v["url"].as_str().map(str::to_string))
                .unwrap_or_default();
            let key = if url.contains("files_as_pdf_with_certificate") {
                "/files_as_pdf_with_certificate".to_string()
            } else {
                "/files".to_string()
            };
            self.responses
                .lock()
                .unwrap()
                .get(&key)
                .cloned()
                .unwrap_or_else(|| Err("egress_host_denied"))
        }

        fn hmac_verify(
            &self,
            profile: &str,
            message: &str,
            signature: &str,
        ) -> Result<Vec<u8>, &'static str> {
            self.hmac.lock().unwrap().push((
                profile.to_string(),
                message.to_string(),
                signature.to_string(),
            ));
            Ok(serde_json::to_vec(&serde_json::json!({
                "valid": *self.hmac_valid.lock().unwrap()
            }))
            .unwrap())
        }
    }

    fn call(req: serde_json::Value, host: &FakeCalls) -> serde_json::Value {
        let bytes = handle_with(&serde_json::to_vec(&req).unwrap(), host);
        serde_json::from_slice(&bytes).expect("reply JSON")
    }

    fn create_params() -> serde_json::Value {
        serde_json::json!({
            "method": "create_envelope",
            "context": {
                "base_url": "https://api.hellosign.com/v3",
                "settings": {"test_mode": true}
            },
            "subject": "Sign quote Q-1001",
            "message": "Please review and sign.",
            "filename": "quote.pdf",
            "idempotency_key": "esign-request-abc",
            "metadata": {"custom_id": "1234"},
            "document_slot": "document",
            "recipients": [
                {"name": "Ana Signer", "email": "ana@example.com", "role": "signer", "routing_order": 1},
                {"name": "Copy", "email": "cc@example.com", "role": "cc", "routing_order": 0}
            ]
        })
    }

    #[test]
    fn connection_test_uses_basic_profile_and_reads_account_email() {
        let host = FakeCalls::default();
        let fixture = include_str!("../tests/golden/account.json");
        host.respond_raw("/account", fixture);
        let out = call(serde_json::json!({"method": "test_connection", "context": {}}), &host);
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["account_label"], "ops@example.com");
        let calls = host.http_request.lock().unwrap();
        assert_eq!(calls[0].0, "dropbox_sign");
        assert!(calls[0].1.contains("GET"));
        assert!(calls[0].1.contains("/account"));
    }

    #[test]
    fn create_envelope_streams_the_document_slot_and_builds_signers() {
        let host = FakeCalls::default();
        let fixture = include_str!("../tests/golden/send.json");
        host.respond_raw("/signature_request/send", fixture);
        let out = call(create_params(), &host);
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["envelope_id"], "0000000000000000000000000000000000000001");
        assert_eq!(out["status"], "sent");
        let uploads = host.upload.lock().unwrap();
        assert_eq!(uploads.len(), 1);
        assert_eq!(uploads[0].0, "dropbox_sign");
        assert_eq!(uploads[0].2, "document");
        let upload: serde_json::Value = serde_json::from_str(&uploads[0].1).unwrap();
        assert_eq!(upload["url"], "https://api.hellosign.com/v3/signature_request/send");
        assert_eq!(upload["fields"]["signers[0][email_address]"], "ana@example.com");
        assert_eq!(upload["fields"]["signers[0][order]"], "1");
        assert_eq!(upload["fields"]["cc_email_addresses[0]"], "cc@example.com");
        assert_eq!(upload["fields"]["metadata[custom_id]"], "1234");
        assert!(upload["fields"].get("client_id").is_none());
        assert_eq!(upload["headers"]["Idempotency-Key"], "esign-request-abc");
        assert_eq!(upload["fields"]["test_mode"], "1");
        assert_eq!(upload["file_field"], "files[0]");
        assert_eq!(upload["filename"], "quote.pdf");
        assert!(!uploads[0].1.contains("Authorization"));
    }

    #[test]
    fn create_envelope_is_ambiguous_on_transport_and_maps_rejections() {
        let host = FakeCalls::default();
        host.refuse("/signature_request/send", "plugin_worker_failed");
        let out = call(create_params(), &host);
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "timeout_ambiguous");

        let host = FakeCalls::default();
        host.refuse("/signature_request/send", "plugin_egress_host_denied");
        let out = call(create_params(), &host);
        assert_eq!(out["error"]["code"], "configuration_error");

        let host = FakeCalls::default();
        host.respond(
            "/signature_request/send",
            serde_json::json!({"status": 400, "headers": {}, "body": "{\"error\":{\"name\":\"bad_request\",\"message\":\"invalid email address\"}}"}),
        );
        let out = call(create_params(), &host);
        assert_eq!(out["error"]["code"], "recipient_rejected");

        let host = FakeCalls::default();
        host.respond(
            "/signature_request/send",
            serde_json::json!({"status": 401, "headers": {}, "body": "{\"error\":{\"message\":\"unauthorized\"}}"}),
        );
        let out = call(create_params(), &host);
        assert_eq!(out["error"]["code"], "auth_failed");

        let host = FakeCalls::default();
        host.respond(
            "/signature_request/send",
            serde_json::json!({"status": 429, "headers": {}, "body": "{}"}),
        );
        let out = call(create_params(), &host);
        assert_eq!(out["error"]["code"], "rate_limited");

        // A 500 or an unreadable success body after send may mean the
        // envelope exists already: both are ambiguous, never auto-retried.
        let host = FakeCalls::default();
        host.respond(
            "/signature_request/send",
            serde_json::json!({"status": 500, "headers": {}, "body": "{}"}),
        );
        let out = call(create_params(), &host);
        assert_eq!(out["error"]["code"], "timeout_ambiguous");

        let host = FakeCalls::default();
        host.respond(
            "/signature_request/send",
            serde_json::json!({"status": 200, "headers": {}, "body": "not json"}),
        );
        let out = call(create_params(), &host);
        assert_eq!(out["error"]["code"], "timeout_ambiguous");

        for refusal in [
            "plugin_egress_transport_failed",
            "plugin_egress_response_refused",
            "plugin_egress_response_too_large",
        ] {
            let host = FakeCalls::default();
            host.refuse("/signature_request/send", refusal);
            let out = call(create_params(), &host);
            assert_eq!(
                out["error"]["code"], "timeout_ambiguous",
                "{refusal}: {out}"
            );
        }
    }

    #[test]
    fn fetch_status_maps_provider_flags_and_recipient_statuses() {
        let host = FakeCalls::default();
        host.respond_raw("/signature_request/env-1", include_str!("../tests/golden/status-viewed.json"));
        let out = call(
            serde_json::json!({
                "method": "fetch_status",
                "context": {},
                "envelope_id": "env-1"
            }),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["status"], "viewed");
        assert_eq!(out["recipients"][0]["email"], "ana@example.com");
        assert_eq!(out["recipients"][0]["status"], "viewed");
        assert_eq!(out["recipients"][1]["status"], "sent");

        let host = FakeCalls::default();
        host.respond_raw(
            "/signature_request/env-complete",
            include_str!("../tests/golden/status-complete.json"),
        );
        let out = call(
            serde_json::json!({"method": "fetch_status", "context": {}, "envelope_id": "env-complete"}),
            &host,
        );
        assert_eq!(out["status"], "signed");
        assert_eq!(out["recipients"][0]["status"], "signed");
        assert_eq!(out["recipients"][1]["status"], "signed");

        // A signer who opened the document but has not signed yet reports
        // awaiting_signature with last_viewed_at; both the request and the
        // recipient advance to viewed.
        let host = FakeCalls::default();
        host.respond_raw(
            "/signature_request/env-view",
            r#"{"signature_request":{"signature_request_id":"env-view","signatures":[{"signer_email_address":"ana@example.com","status_code":"awaiting_signature","last_viewed_at":"1700000000"}]}}"#,
        );
        let out = call(
            serde_json::json!({"method": "fetch_status", "context": {}, "envelope_id": "env-view"}),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["status"], "viewed");
        assert_eq!(out["recipients"][0]["status"], "viewed");

        // An expired signer signature maps the request to expired even when
        // the top-level completion flags are false.
        let host = FakeCalls::default();
        host.respond_raw(
            "/signature_request/env-expired",
            r#"{"signature_request":{"signature_request_id":"env-expired","signatures":[{"signer_email_address":"ana@example.com","status_code":"expired","last_viewed_at":"1700000000"}]}}"#,
        );
        let out = call(
            serde_json::json!({"method": "fetch_status", "context": {}, "envelope_id": "env-expired"}),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["status"], "expired");

        // Dropbox Sign reports a canceled/deleted envelope as HTTP 410.
        let host = FakeCalls::default();
        host.respond(
            "/signature_request/env-canceled",
            serde_json::json!({"status": 410, "headers": {}, "body": "{}"}),
        );
        let out = call(
            serde_json::json!({"method": "fetch_status", "context": {}, "envelope_id": "env-canceled"}),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["status"], "voided");
    }

    #[test]
    fn void_and_download_use_the_documented_endpoints_and_slots() {
        let host = FakeCalls::default();
        host.respond("/signature_request/cancel/env-9", serde_json::json!({"status": 200, "headers": {}, "body": "{}"}));
        let out = call(
            serde_json::json!({"method": "void_envelope", "context": {}, "envelope_id": "env-9"}),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert!(host.http_request.lock().unwrap()[0].1.contains("signature_request/cancel/env-9"));

        let host = FakeCalls::default();
        host.respond_raw(
            "/signature_request/env-9",
            r#"{"signature_request":{"signature_request_id":"env-9","signatures":[{"signer_email_address":"ana@example.com","status_code":"awaiting_signature"},{"signer_email_address":"done@example.com","status_code":"signed"},{"signer_email_address":"completed@example.com","status_code":"completed"},{"signer_email_address":"success@example.com","status_code":"success"},{"signer_email_address":"expired@example.com","status_code":"expired"}]}}"#,
        );
        host.respond("/signature_request/remind/env-9", serde_json::json!({"status": 200, "headers": {}, "body": "{}"}));
        let out = call(
            serde_json::json!({"method": "resend_envelope", "context": {}, "envelope_id": "env-9"}),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        let calls = host.http_request.lock().unwrap();
        assert_eq!(calls.len(), 2, "one status read and one reminder: {calls:?}");
        assert!(calls[1].1.contains("signature_request/remind/env-9"));
        assert!(calls[1].1.contains("email_address"));
        assert!(calls[1].1.contains("ana@example.com"));
        assert!(!calls[1].1.contains("done@example.com"));
        assert!(!calls[1].1.contains("completed@example.com"));
        assert!(!calls[1].1.contains("success@example.com"));
        assert!(!calls[1].1.contains("expired@example.com"));
        drop(calls);

        let host = FakeCalls::default();
        host.respond("/files", serde_json::json!({"status": 200, "headers": {}, "slot": "signed_pdf", "bytes": 12, "sha256": "aa"}));
        let out = call(
            serde_json::json!({
                "method": "download_signed_copy",
                "context": {},
                "envelope_id": "env-9",
                "signed_pdf_slot": "signed_pdf",
                "certificate_slot": "certificate"
            }),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["signed_pdf_slot"], "signed_pdf");
        assert_eq!(out["certificate_present"], false);
        let downloads = host.download.lock().unwrap();
        assert_eq!(downloads.len(), 1, "no unsupported certificate endpoint");
        assert_eq!(downloads[0].2, "signed_pdf");
        assert!(downloads[0].1.contains("files/env-9?file_type=pdf"));

        // Dropbox Sign answers 409 while the final PDF is still being
        // prepared; that is a retryable wait, not an invalid response.
        let host = FakeCalls::default();
        host.respond(
            "/files",
            serde_json::json!({"status": 409, "headers": {}, "body": "{}"}),
        );
        let out = call(
            serde_json::json!({
                "method": "download_signed_copy",
                "context": {},
                "envelope_id": "env-9",
                "signed_pdf_slot": "signed_pdf",
                "certificate_slot": "certificate"
            }),
            &host,
        );
        assert_eq!(out["ok"], false, "{out}");
        assert_eq!(out["error"]["code"], "provider_unavailable");

        // Other HTTP statuses preserve their typed error (401 -> auth_failed).
        let host = FakeCalls::default();
        host.respond(
            "/files",
            serde_json::json!({"status": 401, "headers": {}, "body": "{\"error\":{\"message\":\"unauthorized\"}}"}),
        );
        let out = call(
            serde_json::json!({
                "method": "download_signed_copy",
                "context": {},
                "envelope_id": "env-9",
                "signed_pdf_slot": "signed_pdf",
                "certificate_slot": "certificate"
            }),
            &host,
        );
        assert_eq!(out["ok"], false, "{out}");
        assert_eq!(out["error"]["code"], "auth_failed");
    }

    #[test]
    fn webhook_verifies_hash_over_time_and_type_and_parses_completion() {
        let body = include_str!("../tests/golden/webhook-all-signed.json");
        let host = FakeCalls::default();
        *host.hmac_valid.lock().unwrap() = true;
        let out = call(
            serde_json::json!({"method": "verify_webhook", "raw_body": body}),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["events"][0]["status"], "signed");
        assert_eq!(out["events"][0]["envelope_id"], "env-complete");
        assert_eq!(
            out["events"][0]["event_id"],
            "event-hash-1:signature_request_all_signed:env-complete"
        );
        let hmac = host.hmac.lock().unwrap();
        assert_eq!(hmac[0].0, "dropbox_sign_webhook");
        assert_eq!(hmac[0].1, "1700000000signature_request_all_signed");
        drop(hmac);

        let downloadable = r#"{"event":{"event_type":"signature_request_downloadable","event_time":"1700000100","event_hash":"h2"},"signature_request":{"signature_request_id":"env-complete","is_complete":true,"signatures":[]}}"#;
        let host = FakeCalls::default();
        *host.hmac_valid.lock().unwrap() = true;
        let out = call(
            serde_json::json!({"method": "verify_webhook", "raw_body": downloadable}),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["events"][0]["status"], "signed");
        assert_eq!(out["events"][0]["envelope_id"], "env-complete");

        // Two envelopes with the same callback hash still get distinct ids.
        let other = r#"{"event":{"event_type":"signature_request_all_signed","event_time":"1700000000","event_hash":"event-hash-1"},"signature_request":{"signature_request_id":"env-other","is_complete":true,"signatures":[]}}"#;
        let host = FakeCalls::default();
        *host.hmac_valid.lock().unwrap() = true;
        let out = call(
            serde_json::json!({"method": "verify_webhook", "raw_body": other}),
            &host,
        );
        assert_eq!(out["ok"], true, "{out}");
        assert_ne!(out["events"][0]["event_id"], "event-hash-1:signature_request_all_signed:env-complete");
        assert_eq!(out["events"][0]["envelope_id"], "env-other");

        let host = FakeCalls::default();
        *host.hmac_valid.lock().unwrap() = false;
        let out = call(
            serde_json::json!({"method": "verify_webhook", "raw_body": body}),
            &host,
        );
        assert_eq!(out["ok"], false);
        assert_eq!(out["error"]["code"], "webhook_signature_invalid");
    }

    #[test]
    fn unknown_webhook_events_are_accepted_with_no_changes() {
        let body = r#"{"event":{"event_type":"team_joined","event_time":"t","event_hash":"h"}}"#;
        let host = FakeCalls::default();
        *host.hmac_valid.lock().unwrap() = true;
        let out = call(
            serde_json::json!({"method": "verify_webhook", "raw_body": body}),
            &host,
        );
        assert_eq!(out["ok"], true);
        assert_eq!(out["events"], serde_json::json!([]));
    }

    #[test]
    fn missing_or_bad_envelope_ids_are_refused_before_any_call() {
        let host = FakeCalls::default();
        for bad in ["", "../etc", "a/b", "a?b"] {
            let out = call(
                serde_json::json!({"method": "fetch_status", "context": {}, "envelope_id": bad}),
                &host,
            );
            assert_eq!(out["ok"], false);
            assert_eq!(out["error"]["code"], "invalid_response");
        }
        assert!(host.http_request.lock().unwrap().is_empty());
    }
}
