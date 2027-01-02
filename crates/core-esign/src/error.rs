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
fn sanitize_detail(value: &str, max_bytes: usize) -> String {
    let truncated = truncate(value, max_bytes);
    let mut out = String::new();
    let mut token = String::new();
    let mut pending = String::new();
    let mut redact_next = false;

    let is_separator = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '{' | '}' | '[' | ']' | '(' | ')' | '<' | '>' | ',' | ';' | '"' | '\''
            )
    };

    fn flush(token: &mut String, pending: &mut String, _out: &mut String, redact_next: &mut bool) {
        if token.is_empty() {
            return;
        }
        let lowered = token.to_ascii_lowercase();
        let is_auth_scheme = matches!(lowered.as_str(), "bearer" | "basic");
        let is_sensitive_key = lowered.contains("api_key")
            || lowered.contains("api-key")
            || lowered.contains("apikey")
            || lowered.contains("authorization")
            || lowered.contains("password")
            || lowered.contains("secret")
            || lowered.contains("token")
            || lowered.contains("signature");
        let credential_chars = token.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=' | ':')
        });
        let token_like = token.chars().count() >= 16 && credential_chars;
        let email_like = token.contains('@');
        let known_prefix = lowered.starts_with("sk_")
            || lowered.starts_with("sk-")
            || lowered.starts_with("whsec_");
        let keyed = !is_sensitive_key && (token.contains('=') || token.contains(':')) && {
            let key = token
                .split(['=', ':'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            key.contains("key")
                || key.contains("secret")
                || key.contains("token")
                || key.contains("password")
                || key.contains("authorization")
        };
        if *redact_next || token_like || email_like || known_prefix || keyed {
            if is_auth_scheme && *redact_next {
                pending.push_str(token);
                pending.push(' ');
            } else if keyed {
                if let Some((key, _)) = token.split_once(['=', ':']) {
                    pending.push_str(key);
                    pending.push_str("=[redacted] ");
                } else {
                    pending.push_str("[redacted] ");
                }
            } else {
                pending.push_str("[redacted] ");
            }
            *redact_next = is_auth_scheme;
        } else if is_sensitive_key {
            pending.push_str(token);
            pending.push(' ');
            *redact_next = true;
        } else {
            pending.push_str(token);
            pending.push(' ');
        }
        token.clear();
    }

    for ch in truncated.chars() {
        if is_separator(ch) {
            flush(&mut token, &mut pending, &mut out, &mut redact_next);
            if ch == ':' || ch == '=' {
                // A JSON key/value separator keeps the pending prompt (the
                // key was just emitted) and starts the value next.
                pending.push(ch);
                pending.push(' ');
            } else if !pending.is_empty() {
                out.push_str(pending.trim_end());
                out.push(' ');
                pending.clear();
            }
        } else if ch == ':' || ch == '=' {
            flush(&mut token, &mut pending, &mut out, &mut redact_next);
            pending.push(ch);
            pending.push(' ');
        } else {
            token.push(ch);
        }
    }
    flush(&mut token, &mut pending, &mut out, &mut redact_next);
    if !pending.is_empty() {
        out.push_str(pending.trim_end());
    }
    let joined = out.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate(&joined, max_bytes)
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
}
