//! Typed e-signature errors. Every provider failure maps onto one variant;
//! callers branch on the variant rather than parsing prose.

/// A validation refusal from the pure request model. The message is safe to
/// show a staff member: it names the field, never a secret.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ValidationError(pub String);

/// A typed provider error. `ambiguous` marks a network/timeout failure where
/// the provider MAY have accepted a create/send request — the caller must mark
/// the request `submission_uncertain` and never automatically retry create.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderError {
    #[error("provider configuration is invalid: {detail}")]
    Configuration { detail: String },
    #[error("provider authentication failed: {detail}")]
    Authentication { detail: String },
    #[error("provider rejected the document: {detail}")]
    DocumentRejected { detail: String },
    #[error("provider rejected a recipient: {detail}")]
    RecipientRejected { detail: String },
    #[error("provider rate limited the request")]
    RateLimited { retry_after_secs: Option<u64> },
    #[error("provider is unavailable: {detail}")]
    Unavailable { detail: String },
    #[error("provider request timed out: {detail}")]
    Timeout { detail: String, ambiguous: bool },
    #[error("network failure talking to the provider: {detail}")]
    Network { detail: String, ambiguous: bool },
    #[error("provider returned an unexpected response: {detail}")]
    InvalidResponse { detail: String },
    #[error("webhook signature is invalid")]
    WebhookSignatureInvalid,
    #[error("webhook payload could not be parsed: {detail}")]
    WebhookMalformed { detail: String },
    #[error("stored provider secrets could not be read: {detail}")]
    SecretsUnreadable { detail: String },
    #[error("provider does not support {operation}")]
    Unsupported { operation: String },
}

impl ProviderError {
    /// The stable error code recorded in `esign_requests.error_code`, audit
    /// detail and API envelopes. Never prose to parse.
    pub fn code(&self) -> &'static str {
        match self {
            ProviderError::Configuration { .. } => "configuration_error",
            ProviderError::Authentication { .. } => "auth_failed",
            ProviderError::DocumentRejected { .. } => "document_rejected",
            ProviderError::RecipientRejected { .. } => "recipient_rejected",
            ProviderError::RateLimited { .. } => "rate_limited",
            ProviderError::Unavailable { .. } => "provider_unavailable",
            ProviderError::Timeout { .. } => "timeout",
            ProviderError::Network { .. } => "network_error",
            ProviderError::InvalidResponse { .. } => "invalid_response",
            ProviderError::WebhookSignatureInvalid => "webhook_signature_invalid",
            ProviderError::WebhookMalformed { .. } => "webhook_malformed",
            ProviderError::SecretsUnreadable { .. } => "secrets_unreadable",
            ProviderError::Unsupported { .. } => "unsupported_operation",
        }
    }

    /// True when the provider may have accepted a create/send request and the
    /// outcome is unknown. The request must become `submission_uncertain` and
    /// must never be automatically recreated.
    pub fn is_ambiguous(&self) -> bool {
        match self {
            ProviderError::Timeout { ambiguous, .. } | ProviderError::Network { ambiguous, .. } => {
                *ambiguous
            }
            _ => false,
        }
    }

    /// Whether a later attempt could reasonably succeed (rate limits,
    /// transient unavailability, and transport timeouts/network failures).
    /// Ambiguous failures are classified as `Ambiguous` before this is
    /// consulted; a confirmed transport failure may retry the same
    /// idempotency key. Validation and authentication failures are terminal.
    pub fn is_retryable(&self) -> bool {
        match self {
            ProviderError::RateLimited { .. }
            | ProviderError::Unavailable { .. }
            | ProviderError::Timeout { .. }
            | ProviderError::Network { .. } => true,
            _ => false,
        }
    }

    /// Maps an HTTP status and a short provider detail onto a typed error. A
    /// 400/422 body that names a recipient is recipient-rejected; one that
    /// names the document is document-rejected.
    pub fn from_http_status(status: u16, detail: &str) -> Self {
        // Classify from the raw provider text before redacting what is shown.
        let lowered = detail.to_ascii_lowercase();
        let detail = sanitize_detail(detail, 600);
        match status {
            400 | 422 => {
                if lowered.contains("email")
                    || lowered.contains("recipient")
                    || lowered.contains("signer")
                {
                    ProviderError::RecipientRejected { detail }
                } else if lowered.contains("pdf")
                    || lowered.contains("file")
                    || lowered.contains("document")
                {
                    ProviderError::DocumentRejected { detail }
                } else {
                    ProviderError::RecipientRejected { detail }
                }
            }
            401 | 403 => ProviderError::Authentication { detail },
            408 => ProviderError::Timeout {
                detail,
                ambiguous: true,
            },
            409 => ProviderError::Unavailable { detail },
            429 => ProviderError::RateLimited {
                retry_after_secs: None,
            },
            // A 5xx after a provider call may have been returned after the
            // provider accepted a create/envelope (Dropbox Sign documents a
            // completed HTTP 500 as indeterminate), so it is ambiguous rather
            // than an automatic retry.
            500..=599 => ProviderError::Timeout {
                detail,
                ambiguous: true,
            },
            _ => ProviderError::InvalidResponse { detail },
        }
    }

    /// Maps a guest's typed error code and detail onto the seam's vocabulary.
    /// Unknown codes fail closed as `InvalidResponse`, never as success.
    pub fn from_guest_code(code: &str, detail: &str) -> Self {
        let detail = sanitize_detail(detail, 600);
        match code {
            "configuration_error" => ProviderError::Configuration { detail },
            "auth_failed" => ProviderError::Authentication { detail },
            "document_rejected" => ProviderError::DocumentRejected { detail },
            "recipient_rejected" => ProviderError::RecipientRejected { detail },
            "rate_limited" => ProviderError::RateLimited {
                retry_after_secs: None,
            },
            "provider_unavailable" | "unavailable" => ProviderError::Unavailable { detail },
            "timeout" | "timeout_ambiguous" => ProviderError::Timeout {
                detail,
                ambiguous: true,
            },
            "timeout_confirmed" => ProviderError::Timeout {
                detail,
                ambiguous: false,
            },
            "network_error" | "network_ambiguous" => ProviderError::Network {
                detail,
                ambiguous: true,
            },
            "network_confirmed" => ProviderError::Network {
                detail,
                ambiguous: false,
            },
            // Defense in depth if a guest returns the host refusal code
            // directly after an upload/create: the provider may already have
            // accepted the envelope, so never classify it as a mere invalid
            // response.
            "plugin_egress_transport_failed"
            | "plugin_egress_response_refused"
            | "plugin_egress_response_too_large" => ProviderError::Network {
                detail,
                ambiguous: true,
            },
            "webhook_signature_invalid" => ProviderError::WebhookSignatureInvalid,
            "webhook_malformed" => ProviderError::WebhookMalformed { detail },
            "secrets_unreadable" => ProviderError::SecretsUnreadable { detail },
            "unsupported_operation" => ProviderError::Unsupported { operation: detail },
            _ => ProviderError::InvalidResponse { detail },
        }
    }
}

fn truncate(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

/// Removes likely credentials and personal data from a provider-supplied
/// detail string before it is stored, audited or returned. Provider error
/// bodies can echo a key, an Authorization header or a recipient email; the
/// detail keeps enough shape to debug, never those values.
fn sensitive_key_name(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    lowered.contains("api_key")
        || lowered.contains("api-key")
        || lowered.contains("apikey")
        || lowered.contains("authorization")
        || lowered.contains("password")
        || lowered.contains("secret")
        || lowered.contains("token")
        || lowered.contains("signature")
        || (lowered.contains("key")
            && !matches!(
                lowered.as_str(),
                "key" | "monkey" | "keyboard" | "hotkey" | "shortcut"
            )
            && lowered
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
}

fn credential_like(word: &str) -> bool {
    let lowered = word.to_ascii_lowercase();
    let all_allowed = word
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=' | ':'));
    let url_or_query = (word.contains("://") || word.contains('?') || word.contains('&'))
        && (word.contains('@')
            || lowered.contains("key")
            || lowered.contains("token")
            || lowered.contains("secret")
            || lowered.contains("password")
            || lowered.contains("authorization")
            || lowered.contains("signature"));
    (word.chars().count() >= 16 && all_allowed)
        || word.contains('@')
        || url_or_query
        || lowered.starts_with("sk_")
        || lowered.starts_with("sk-")
        || lowered.starts_with("whsec_")
}

fn redact_json_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, entry) in map.iter_mut() {
                if sensitive_key_name(key) {
                    *entry = serde_json::Value::String("[redacted]".into());
                } else {
                    redact_json_value(entry);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        serde_json::Value::String(text) => {
            if credential_like(text) {
                *text = "[redacted]".into();
            } else {
                *text = redact_plain(text);
            }
        }
        _ => {}
    }
}

fn redact_plain(input: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut redact_next = false;
    let mut word = String::new();

    let flush = |word: &mut String, out: &mut Vec<String>, redact_next: &mut bool| {
        if word.is_empty() {
            return;
        }
        let lowered = word.to_ascii_lowercase();
        let is_auth_scheme = matches!(lowered.as_str(), "bearer" | "basic");
        // A standalone assignment separator after a sensitive key
        // (`password = hunter2`) is part of the assignment, not a value:
        // keep redaction pending for the token that follows.
        if *redact_next && matches!(word.as_str(), "=" | ":") {
            out.push(word.clone());
            word.clear();
            return;
        }
        let split = word.find([':', '=']).map(|idx| {
            let (key, rest) = word.split_at(idx);
            (
                key.to_string(),
                rest.chars().next().unwrap_or('='),
                rest.chars().skip(1).collect::<String>(),
            )
        });
        if let Some((key, sep, value)) = split {
            if sensitive_key_name(&key) {
                out.push(format!("{key}{sep}[redacted]"));
                // `Authorization:Bearer <token>` carries the credential in
                // the next token; keep redaction pending for a scheme value.
                let scheme = matches!(value.to_ascii_lowercase().as_str(), "bearer" | "basic");
                *redact_next = value.is_empty() || scheme;
                word.clear();
                return;
            }
            if *redact_next || credential_like(word) {
                out.push("[redacted]".into());
                *redact_next = false;
                word.clear();
                return;
            }
            out.push(word.clone());
            word.clear();
            return;
        }
        if is_auth_scheme {
            // A standalone `Bearer`/`Basic` still introduces a credential;
            // keep redacting the token that follows it.
            out.push(word.clone());
            *redact_next = true;
        } else if *redact_next || credential_like(word) {
            out.push("[redacted]".into());
            *redact_next = false;
        } else if sensitive_key_name(word) {
            out.push(word.clone());
            *redact_next = true;
        } else {
            out.push(word.clone());
        }
        word.clear();
    };

    for ch in input.chars() {
        let boundary = ch.is_whitespace()
            || matches!(
                ch,
                '{' | '}' | '[' | ']' | '(' | ')' | '<' | '>' | ',' | ';' | '"' | '\''
            );
        if boundary {
            flush(&mut word, &mut out, &mut redact_next);
        } else {
            word.push(ch);
        }
    }
    flush(&mut word, &mut out, &mut redact_next);
    out.join(" ")
}

fn sanitize_detail(value: &str, max_bytes: usize) -> String {
    if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(value) {
        redact_json_value(&mut parsed);
        return truncate(&parsed.to_string(), max_bytes);
    }
    // Redact complete tokens before truncating: a cut token must not slip
    // below the credential heuristic and survive the byte cap.
    truncate(&redact_plain(value), max_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_statuses_map_to_typed_errors() {
        assert!(matches!(
            ProviderError::from_http_status(401, "bad key"),
            ProviderError::Authentication { .. }
        ));
        assert!(matches!(
            ProviderError::from_http_status(429, "slow down"),
            ProviderError::RateLimited { .. }
        ));
        assert!(matches!(
            ProviderError::from_http_status(503, "down"),
            ProviderError::Timeout {
                ambiguous: true,
                ..
            }
        ));
        assert!(matches!(
            ProviderError::from_http_status(408, "timeout"),
            ProviderError::Timeout {
                ambiguous: true,
                ..
            }
        ));
        assert!(matches!(
            ProviderError::from_http_status(400, "invalid signer email"),
            ProviderError::RecipientRejected { .. }
        ));
        assert!(matches!(
            ProviderError::from_http_status(400, "pdf file missing"),
            ProviderError::DocumentRejected { .. }
        ));
    }

    #[test]
    fn ambiguity_and_retry_are_distinct() {
        let ambiguous = ProviderError::Timeout {
            detail: "read timed out".into(),
            ambiguous: true,
        };
        assert!(ambiguous.is_ambiguous());
        assert!(ambiguous.is_retryable());
        let rejected = ProviderError::RecipientRejected {
            detail: "bad email".into(),
        };
        assert!(!rejected.is_ambiguous());
        assert!(!rejected.is_retryable());
        let auth = ProviderError::Authentication {
            detail: "401".into(),
        };
        assert!(!auth.is_retryable());
    }

    #[test]
    fn retryable_covers_confirmed_transport_failures_but_ambiguity_stays_distinct() {
        let confirmed_timeout = ProviderError::Timeout {
            detail: "connect timed out".into(),
            ambiguous: false,
        };
        assert!(!confirmed_timeout.is_ambiguous());
        assert!(confirmed_timeout.is_retryable());
        let confirmed_network = ProviderError::Network {
            detail: "dns failed".into(),
            ambiguous: false,
        };
        assert!(!confirmed_network.is_ambiguous());
        assert!(confirmed_network.is_retryable());
        let ambiguous = ProviderError::Network {
            detail: "read failed".into(),
            ambiguous: true,
        };
        assert!(ambiguous.is_ambiguous());
    }

    #[test]
    fn provider_detail_redacts_credentials_and_emails() {
        let sentinel = "sk-live-SENTINEL-credential-12345";
        let mapped = ProviderError::from_http_status(
            401,
            &format!("bad key {sentinel} for signer@example.com Authorization: Bearer {sentinel}"),
        );
        let rendered = mapped.to_string();
        assert!(!rendered.contains(sentinel), "{rendered}");
        assert!(!rendered.contains("signer@example.com"), "{rendered}");
        assert!(rendered.contains("[redacted]"), "{rendered}");
        let guest = ProviderError::from_guest_code(
            "auth_failed",
            &format!("error api_key={sentinel} recipient=signer@example.com"),
        );
        let rendered = guest.to_string();
        assert!(!rendered.contains(sentinel), "{rendered}");
        assert!(!rendered.contains("signer@example.com"), "{rendered}");

        // JSON-shaped bodies with no whitespace around key and value leak
        // nothing either.
        let json = ProviderError::from_http_status(
            401,
            &format!(
                "{{\"error\":{{\"message\":\"bad key\",\"api_key\":\"{sentinel}\",\"email\":\"signer@example.com\"}}}}"
            ),
        );
        let rendered = json.to_string();
        assert!(!rendered.contains(sentinel), "{rendered}");
        assert!(!rendered.contains("signer@example.com"), "{rendered}");
        let classified = ProviderError::from_http_status(
            400,
            &format!("{{\"message\":\"invalid signer email for {sentinel}\"}}"),
        );
        assert!(matches!(
            classified,
            ProviderError::RecipientRejected { .. }
        ));
        assert!(!classified.to_string().contains(sentinel));

        // A long sensitive field name keeps its value redacted, and a
        // credential containing embedded separators is redacted whole.
        let long_key = ProviderError::from_guest_code(
            "auth_failed",
            "x_client_authorization_header: short-secret-value",
        );
        let rendered = long_key.to_string();
        assert!(!rendered.contains("short-secret-value"), "{rendered}");
        let embedded =
            ProviderError::from_http_status(401, "token=abcdefghijklmnop:qrstuvwxyz123456 failed");
        let rendered = embedded.to_string();
        assert!(!rendered.contains("abcdefghijklmnop"), "{rendered}");
        assert!(!rendered.contains("qrstuvwxyz123456"), "{rendered}");
        let url = ProviderError::from_guest_code(
            "auth_failed",
            "failed GET https://api.example.test/v3/call?api_key=shorturlsecret",
        );
        let rendered = url.to_string();
        assert!(!rendered.contains("shorturlsecret"), "{rendered}");

        // Spaced assignments and inline authorization schemes both keep the
        // credential out of the printable detail.
        for raw in [
            ProviderError::from_guest_code("auth_failed", "password = hunter2"),
            ProviderError::from_guest_code("auth_failed", "password: hunter2"),
            ProviderError::from_guest_code(
                "auth_failed",
                "Authorization:Bearer abcdefghijklmnop~qrstuv",
            ),
        ] {
            let rendered = raw.to_string();
            let detail = match &raw {
                ProviderError::Authentication { detail } => detail.as_str(),
                _ => "",
            };
            assert!(
                !rendered.contains("hunter2")
                    && !rendered.contains("abcdefghijklmnop")
                    && !rendered.contains("qrstuv"),
                "credential leaked: {rendered}"
            );
            assert!(!detail.contains("hunter2"), "detail leaked: {detail}");
        }
    }

    #[test]
    fn guest_codes_round_trip_and_unknown_codes_fail_closed() {
        assert_eq!(
            ProviderError::from_guest_code("auth_failed", "401").code(),
            "auth_failed"
        );
        assert_eq!(
            ProviderError::from_guest_code("totally_new_code", "x").code(),
            "invalid_response"
        );
        assert!(ProviderError::from_guest_code("timeout", "x").is_ambiguous());
    }

    #[test]
    fn redaction_handles_spaced_and_standalone_schemes_and_cut_tokens() {
        for input in [
            "password = hunter2",
            "Authorization:Bearer abcdefghijklmnop~qrstuv",
            "Bearer abcdefghijklmnop~qrstuv",
            "Basic abcdefghijklmnop~qrstuv",
        ] {
            let cleaned = sanitize_detail(input, 600);
            assert!(
                !cleaned.contains("hunter2") && !cleaned.contains("abcdefghijklmnop~qrstuv"),
                "credential leaked for {input:?}: {cleaned}"
            );
        }
        let padded = format!("{}{}", "error ".repeat(98), "abcdefghijklmnopqrst");
        let cleaned = sanitize_detail(&padded, 600);
        assert!(
            !cleaned.contains("abcdefghijkl"),
            "cut credential leaked: {cleaned}"
        );
    }

    #[test]
    fn raw_egress_transport_refusals_are_ambiguous() {
        for code in [
            "plugin_egress_transport_failed",
            "plugin_egress_response_refused",
            "plugin_egress_response_too_large",
        ] {
            let error = ProviderError::from_guest_code(code, "after upload");
            assert!(error.is_ambiguous(), "{code} must be ambiguous: {error:?}");
        }
    }
}
