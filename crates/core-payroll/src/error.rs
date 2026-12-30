//! Typed errors for the pure payroll domain and the provider seam.

use serde::{Deserialize, Serialize};

/// A validation or assembly failure in the pure domain (bad period, unknown
/// timezone, malformed entry, missing mapping while rendering an artifact).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PayrollError {
    #[error("unknown timezone: {0}")]
    UnknownTimezone(String),
    #[error("period_from must not be after period_to")]
    InvertedPeriod,
    #[error("unknown approval status: {0}")]
    UnknownApprovalStatus(String),
    #[error("unknown employee status: {0}")]
    UnknownEmployeeStatus(String),
    #[error("entry {entry_id} has negative minutes ({minutes})")]
    NegativeMinutes { entry_id: uuid::Uuid, minutes: i64 },
    #[error("entry {entry_id} ends before it starts")]
    InvertedEntry { entry_id: uuid::Uuid },
    #[error("mapping missing for {kind} {key}")]
    MissingMapping { kind: &'static str, key: String },
    #[error("validation: {0}")]
    Validation(String),
}

/// The provider error taxonomy every adapter maps its own failures onto.
///
/// `code()` is the stable wire value stored on an export run as
/// `error_code`. `vendor_detail` carries the provider's own words verbatim
/// — never paraphrased, never invented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderError {
    /// Credential missing, rejected, or expired.
    Auth {
        #[serde(default)]
        detail: Option<String>,
    },
    /// The connection configuration itself is unusable (bad base URL, missing
    /// credential field, unreadable sealed payload).
    Configuration { detail: String },
    /// The provider refused the payload as invalid.
    Validation { detail: Option<String> },
    /// The provider understood the payload and rejected it.
    Rejected { detail: Option<String> },
    /// Rate limited by the provider; retry after the window.
    RateLimited {
        retry_after_secs: Option<u64>,
        #[serde(default)]
        detail: Option<String>,
    },
    /// The provider is reachable but unavailable (5xx, maintenance).
    Unavailable {
        #[serde(default)]
        detail: Option<String>,
    },
    /// The provider could not be reached (DNS, connect, TLS, timeout).
    Network { detail: String },
}

impl ProviderError {
    /// The stable reason code recorded on a failed run.
    pub const fn code(&self) -> &'static str {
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

    /// Whether a retry may legitimately succeed without the operator changing
    /// anything. Validation/rejected/auth/configuration never do.
    pub const fn retryable(&self) -> bool {
        matches!(
            self,
            ProviderError::RateLimited { .. }
                | ProviderError::Unavailable { .. }
                | ProviderError::Network { .. }
        )
    }

    /// Whether the provider may have accepted the submission before this
    /// error surfaced. Timeouts, dropped connections and an unavailable
    /// response are ambiguous: the ledger keeps the run `submitted` so an
    /// explicit resend reuses the same run id as the provider idempotency
    /// key. Definitive rejections are the only errors that mark a run
    /// `failed`.
    pub const fn acceptance_unknown(&self) -> bool {
        matches!(
            self,
            ProviderError::Unavailable { .. } | ProviderError::Network { .. }
        )
    }

    /// The provider's own words verbatim, when there are any.
    pub fn detail(&self) -> Option<String> {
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
}
