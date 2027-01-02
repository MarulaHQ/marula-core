//! The [`EsignProvider`] adapter seam. Mirrors `core-billing`'s
//! `PaymentProvider`: one trait every provider implementation (the bundled
//! Dropbox Sign WASM plugin through its bridge, a future DocuSign plugin, the
//! deterministic test fixture) implements behind typed errors and bounds.
//!
//! The provider captures the signature and owns the legal envelope. Marula
//! stores the immutable snapshot it sent, records the provider's events, and
//! fetches the signed copy when the envelope completes.

use std::collections::BTreeMap;

use async_trait::async_trait;
use uuid::Uuid;

use crate::error::ProviderError;
use crate::model::{EsignRequestStatus, RecipientInput, RecipientUpdate};

/// Provider capabilities the UI and bridge branch on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProviderCapabilities {
    pub connection_test: bool,
    pub webhooks: bool,
    pub resend: bool,
    pub signed_copy: bool,
    pub certificate: bool,
}

/// Result of a connection test. `ok` is false with a typed detail when the
/// provider rejected the credential or was unreachable; transport failures are
/// `Err(ProviderError)` instead so the caller can keep them apart.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ConnectionTestResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// What to send. `snapshot` holds the immutable PDF bytes in the caller's
/// process; the plugin bridge binds them to an invocation slot and never puts
/// them in guest params or worker frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateEnvelopeRequest {
    pub request_id: Uuid,
    /// Stable idempotency key (`esign-request-{request_id}`).
    pub idempotency_key: String,
    pub filename: String,
    pub snapshot: Vec<u8>,
    pub recipients: Vec<RecipientInput>,
    pub subject: String,
    pub message: String,
    pub metadata: BTreeMap<String, String>,
}

/// The provider's answer to create/send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedEnvelope {
    pub envelope_id: String,
    pub status: EsignRequestStatus,
    pub detail: Option<String>,
}

/// A status snapshot fetched from the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvelopeStatus {
    pub envelope_id: String,
    pub status: EsignRequestStatus,
    pub recipients: Vec<RecipientUpdate>,
    /// Provider event id, when the status fetch carries one, for dedupe.
    pub provider_event_id: Option<String>,
    pub detail: Option<String>,
}

/// The completed signed-copy bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedCopy {
    pub pdf: Vec<u8>,
    pub pdf_filename: String,
    pub certificate: Option<Vec<u8>>,
    pub certificate_filename: Option<String>,
}

/// The webhook headers a provider adapter may inspect. Names are lowercased.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebhookHeaders {
    pub values: BTreeMap<String, String>,
}

impl WebhookHeaders {
    pub fn new(values: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut map = BTreeMap::new();
        for (name, value) in values {
            map.insert(name.to_ascii_lowercase(), value);
        }
        Self { values: map }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.values
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// One canonical provider event after signature verification and adaption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderEvent {
    /// Stable provider event id (dedupe/replay fence).
    pub event_id: String,
    pub envelope_id: String,
    pub status: EsignRequestStatus,
    pub recipients: Vec<RecipientUpdate>,
    /// Provider-supplied timestamp string, when present.
    pub occurred_at: Option<String>,
    pub detail: Option<String>,
}

/// Outcome of verifying and parsing one webhook delivery. A bad signature is
/// `Err(ProviderError::WebhookSignatureInvalid)`; a valid delivery that carries
/// no actionable event is `Accepted(vec![])`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookParseResult {
    Accepted(Vec<ProviderEvent>),
}

/// The adapter seam. Implementations must be safe to call concurrently.
#[async_trait]
pub trait EsignProvider: Send + Sync {
    /// Stable provider key recorded on connections and requests.
    fn name(&self) -> &str;

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::default()
    }

    /// Verifies the stored credentials and reaches the provider.
    async fn test_connection(&self) -> Result<ConnectionTestResult, ProviderError>;

    /// Creates and sends one envelope. Must honour `idempotency_key`: a retry
    /// of the same request returns the same envelope instead of creating a
    /// second one.
    async fn create_envelope(
        &self,
        request: &CreateEnvelopeRequest,
    ) -> Result<CreatedEnvelope, ProviderError>;

    /// Voids/cancels an in-flight envelope.
    async fn void_envelope(
        &self,
        envelope_id: &str,
        reason: Option<&str>,
    ) -> Result<(), ProviderError>;

    /// Fetches the current envelope status for reconciliation.
    async fn fetch_status(&self, envelope_id: &str) -> Result<EnvelopeStatus, ProviderError>;

    /// Asks the provider to resend the signing notification to recipients who
    /// have not signed yet. Only valid on an in-flight envelope.
    async fn resend_envelope(&self, _envelope_id: &str) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported {
            operation: "resend".into(),
        })
    }

    /// Downloads the completed signed PDF (and audit certificate when the
    /// provider offers one).
    async fn download_signed_copy(&self, envelope_id: &str) -> Result<SignedCopy, ProviderError>;

    /// Verifies the provider signature in constant time and parses the event.
    async fn verify_and_parse_webhook(
        &self,
        headers: &WebhookHeaders,
        raw_body: &[u8],
    ) -> Result<WebhookParseResult, ProviderError>;
}
