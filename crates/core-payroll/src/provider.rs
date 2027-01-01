//! The `PayrollProvider` adapter seam.
//!
//! Mirrors `core-billing`'s `PaymentProvider` seam: one trait every provider
//! implementation satisfies, with typed capabilities and one shared error
//! taxonomy. Adapters own vendor-specific serialization, HTTP, and mapping
//! details; they never own the dataset, the ledger, or permission decisions.

use crate::dataset::PayrollDataset;
use crate::error::ProviderError;
use crate::mappings::{PayCodeMapping, WorkerMapping};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use uuid::Uuid;

/// Timeout contract adapters honour (seconds).
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 10;
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
/// Retry contract for transient failures (rate-limited / unavailable /
/// network) when an operator or retry action re-attempts a run.
pub const MAX_SUBMIT_ATTEMPTS: u32 = 3;
pub const RETRY_BACKOFF_BASE_MS: u64 = 500;

/// How a provider receives an export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffMode {
    /// Deterministic file bytes the operator downloads.
    FileArtifact,
    /// The adapter submits to the provider API and returns a reference.
    ApiSubmission,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub handoff: HandoffMode,
    pub supports_connection_test: bool,
    pub supports_mapping_validation: bool,
    pub supports_status_reconciliation: bool,
    pub supports_worker_refresh: bool,
}

/// Decrypted credential fields passed to an adapter. Deliberately opaque:
/// `Debug` redacts, there is no `Serialize`, and callers only reach values
/// through [`ProviderContextCreds::get`].
#[derive(Clone, Default)]
pub struct ProviderContextCreds {
    fields: BTreeMap<String, String>,
}

impl ProviderContextCreds {
    pub fn new(fields: BTreeMap<String, String>) -> Self {
        Self { fields }
    }

    pub fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        let fields = pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        Self { fields }
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }

    /// Names only — never values. Safe to log or return as `secrets_set`.
    pub fn field_names(&self) -> Vec<String> {
        self.fields
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, _)| k.clone())
            .collect()
    }
}

impl fmt::Debug for ProviderContextCreds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderContextCreds")
            .field("fields", &self.field_names())
            .finish()
    }
}

/// Everything an adapter needs to talk to one connection. The credentials
/// are already decrypted by the caller; the adapter never sees sealed bytes
/// or the master key.
#[derive(Clone)]
pub struct ProviderContext {
    pub connection_id: Uuid,
    pub provider_key: String,
    pub base_url: Option<String>,
    pub settings: serde_json::Value,
    pub credentials: ProviderContextCreds,
}

impl fmt::Debug for ProviderContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderContext")
            .field("connection_id", &self.connection_id)
            .field("provider_key", &self.provider_key)
            .field("base_url", &self.base_url)
            .field("settings", &self.settings)
            .field("credentials", &self.credentials)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionTestResult {
    pub ok: bool,
    pub detail: String,
    /// Optional provider-side account identity (never a credential).
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappingValidationRequest {
    pub workers: Vec<WorkerMapping>,
    pub pay_codes: Vec<PayCodeMapping>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappingValidationResult {
    pub ok: bool,
    pub issues: Vec<String>,
}

/// Deterministic artifact bytes plus their SHA-256 hex digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedArtifact {
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct ArtifactRequest<'a> {
    pub dataset: &'a PayrollDataset,
    pub workers: &'a [WorkerMapping],
    pub pay_codes: &'a [PayCodeMapping],
}

#[derive(Debug, Clone)]
pub struct SubmissionRequest<'a> {
    pub dataset: &'a PayrollDataset,
    pub workers: &'a [WorkerMapping],
    pub pay_codes: &'a [PayCodeMapping],
    /// Artifact generated at run creation, when the provider accepts a file.
    pub artifact: Option<&'a GeneratedArtifact>,
    /// Stable key the provider can use to deduplicate a retried submission.
    /// The ledger passes the run id.
    pub idempotency_key: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubmissionReceipt {
    pub provider_reference: String,
    pub status: String,
    /// The provider's own words, when it said anything.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatusState {
    Submitted,
    Succeeded,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub provider_reference: String,
    pub state: ProviderStatusState,
    pub detail: Option<String>,
}

/// The adapter contract. Every method is async because real adapters call
/// the network; the foundation's built-in providers and tests return
/// immediately and never open a socket.
#[async_trait]
pub trait PayrollProvider: Send + Sync {
    /// Stable key stored on the connection (`generic_csv`, `stub_api`, `adp`,
    /// `gusto`, `deel`). Provider plugins read the key from their declared
    /// manifest surface, so this borrows from the provider rather than
    /// requiring a `'static` literal.
    fn key(&self) -> &str;
    fn display_name(&self) -> &str;
    fn capabilities(&self) -> ProviderCapabilities;

    /// Verify credentials/configuration without exporting anything.
    async fn test_connection(
        &self,
        ctx: &ProviderContext,
    ) -> Result<ConnectionTestResult, ProviderError>;

    /// Provider-side validation of a connection's mappings (for example a
    /// pay code the provider no longer recognises).
    async fn validate_mappings(
        &self,
        ctx: &ProviderContext,
        req: &MappingValidationRequest,
    ) -> Result<MappingValidationResult, ProviderError>;

    /// Deterministic file artifact for the dataset. Required for
    /// `HandoffMode::FileArtifact` providers and allowed for API providers
    /// that submit a generated file.
    async fn generate_artifact(
        &self,
        ctx: &ProviderContext,
        req: &ArtifactRequest<'_>,
    ) -> Result<GeneratedArtifact, ProviderError>;

    /// Submit the dataset/artifact. Must be idempotent on
    /// `req.idempotency_key`: repeating a successful submission returns the
    /// same receipt and creates nothing new.
    async fn submit(
        &self,
        ctx: &ProviderContext,
        req: &SubmissionRequest<'_>,
    ) -> Result<SubmissionReceipt, ProviderError>;

    /// Reconcile a prior submission by its provider reference.
    async fn fetch_status(
        &self,
        ctx: &ProviderContext,
        provider_reference: &str,
    ) -> Result<ProviderStatus, ProviderError>;
}

/// Retry backoff in milliseconds for a 1-based attempt number: exponential
/// from [`RETRY_BACKOFF_BASE_MS`], capped at 8 seconds.
pub fn retry_backoff_ms(attempt: u32) -> u64 {
    let exp = attempt.saturating_sub(1).min(4);
    (RETRY_BACKOFF_BASE_MS * (1_u64 << exp)).min(8_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_redact_in_debug_and_report_only_field_names() {
        let creds =
            ProviderContextCreds::from_pairs(&[("api_key", "super-secret"), ("tenant", "")]);
        let rendered = format!("{creds:?}");
        assert!(!rendered.contains("super-secret"));
        assert!(rendered.contains("api_key"));
        assert_eq!(creds.field_names(), vec!["api_key".to_string()]);
        assert_eq!(creds.get("api_key"), Some("super-secret"));
    }

    #[test]
    fn backoff_is_bounded_and_monotonic() {
        let values: Vec<u64> = (1..=6).map(retry_backoff_ms).collect();
        assert_eq!(values[0], 500);
        assert!(values.windows(2).all(|w| w[0] <= w[1]));
        assert!(values.iter().all(|v| *v <= 8_000));
    }

    #[test]
    fn error_taxonomy_maps_to_stable_codes_and_retryability() {
        assert_eq!(ProviderError::Auth { detail: None }.code(), "auth_failed");
        assert_eq!(
            ProviderError::Configuration {
                detail: "missing".into()
            }
            .code(),
            "configuration_error"
        );
        assert_eq!(
            ProviderError::Validation { detail: None }.code(),
            "validation_rejected"
        );
        assert_eq!(
            ProviderError::Rejected {
                detail: Some("vendor said no".into())
            }
            .code(),
            "provider_rejected"
        );
        assert_eq!(
            ProviderError::RateLimited {
                retry_after_secs: Some(30),
                detail: None
            }
            .code(),
            "rate_limited"
        );
        assert_eq!(
            ProviderError::Unavailable { detail: None }.code(),
            "provider_unavailable"
        );
        assert_eq!(
            ProviderError::Network {
                detail: "connect timeout".into()
            }
            .code(),
            "network_failed"
        );
        assert!(!ProviderError::Auth { detail: None }.retryable());
        assert!(!ProviderError::Rejected { detail: None }.retryable());
        assert!(ProviderError::Unavailable { detail: None }.retryable());
        assert!(ProviderError::Unavailable { detail: None }.acceptance_unknown());
        assert!(ProviderError::Network {
            detail: "timeout".into()
        }
        .acceptance_unknown());
        assert!(!ProviderError::RateLimited {
            retry_after_secs: None,
            detail: None
        }
        .acceptance_unknown());
        assert!(!ProviderError::Rejected { detail: None }.acceptance_unknown());
        assert!(!ProviderError::Validation { detail: None }.acceptance_unknown());
        assert!(!ProviderError::Auth { detail: None }.acceptance_unknown());
        assert!(!ProviderError::Configuration {
            detail: "bad".into()
        }
        .acceptance_unknown());
        assert_eq!(
            ProviderError::Rejected {
                detail: Some("vendor words".into())
            }
            .detail()
            .as_deref(),
            Some("vendor words")
        );
    }
}
