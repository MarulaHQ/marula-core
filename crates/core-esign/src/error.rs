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
        let detail = sanitize_detail(detail, 600);
        match status {
            400 | 422 => {
                let lowered = detail.to_ascii_lowercase();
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
            500..=599 => ProviderError::Unavailable { detail },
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
    let mut out: Vec<String> = Vec::new();
    let mut redact_next = false;
    for word in truncated.split_whitespace() {
        let lowered = word.to_ascii_lowercase();
        let trimmed = word
            .trim_matches(|c: char| matches!(c, ',' | ';' | '"' | '\'' | '(' | ')' | '[' | ']'));
        let trimmed_lower = trimmed.to_ascii_lowercase();
        if redact_next {
            out.push("[redacted]".to_string());
            redact_next = false;
            continue;
        }
        let is_auth_scheme = matches!(trimmed_lower.as_str(), "bearer" | "basic");
        let is_sensitive_field = trimmed_lower.contains("api_key")
            || trimmed_lower.contains("api-key")
            || trimmed_lower.contains("apikey")
            || trimmed_lower.contains("authorization")
            || trimmed_lower.contains("password")
            || trimmed_lower.contains("secret")
            || trimmed_lower.contains("token");
        let token_like = trimmed.len() >= 16
            && trimmed.chars().all(|c| {
                c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=' | ':')
            });
        let email_like = trimmed.contains('@');
        let known_prefix = trimmed_lower.starts_with("sk_")
            || trimmed_lower.starts_with("sk-")
            || trimmed_lower.starts_with("whsec_");
        if is_auth_scheme {
            out.push(word.to_string());
            redact_next = true;
        } else if is_sensitive_field || token_like || email_like || known_prefix {
            // Keep a short key name when the word is `key=value`, else redact.
            if let Some((key, _)) = word.split_once('=') {
                if key.len() <= 32
                    && (key.to_ascii_lowercase().contains("key")
                        || key.to_ascii_lowercase().contains("secret")
                        || key.to_ascii_lowercase().contains("token")
                        || key.to_ascii_lowercase().contains("password"))
                {
                    out.push(format!("{key}=[redacted]"));
                    continue;
                }
            }
            out.push("[redacted]".to_string());
        } else {
            out.push(word.to_string());
        }
        let _ = lowered;
    }
    out.join(" ")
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
            ProviderError::Unavailable { .. }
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
