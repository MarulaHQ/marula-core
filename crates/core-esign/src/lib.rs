//! E-signature provider foundation (issue #406).
//!
//! Purpose: one canonical, pure definition of the e-signature seam — the
//! [`EsignProvider`] adapter trait (mirroring `core-billing`'s
//! `PaymentProvider`), the request/recipient/status model, validation, the
//! monotonic status state machine and typed provider errors. A provider
//! implementation (the bundled Dropbox Sign WASM plugin, a future DocuSign
//! plugin, or the deterministic test fixture) plugs into this seam.
//!
//! Boundary: signature capture and the legal envelope stay with the provider.
//! This crate never renders a signature pad, never mutates quote or contract
//! lifecycle state, and never touches the ticket `sign_offs` witness feature.
//!
//! Non-purpose: no database, no HTTP, no encryption, no host clock reads. Every
//! function here is deterministic so the same event sequence always produces
//! the same state decision.

pub mod error;
pub mod fixture;
pub mod model;
pub mod provider;
pub mod state;

pub use error::{ProviderError, ValidationError};
pub use fixture::FixtureEsignProvider;
pub use model::{
    idempotency_key, normalize_email, validate_message, validate_recipients,
    validate_snapshot_bytes, validate_snapshot_content_type, validate_snapshot_filename,
    validate_subject, EsignRequestStatus, RecipientInput, RecipientRole, RecipientStatus,
    RecipientUpdate, MAX_EMAIL_CHARS, MAX_MESSAGE_CHARS, MAX_RECIPIENTS, MAX_RECIPIENT_NAME_CHARS,
    MAX_SNAPSHOT_BYTES, MAX_SUBJECT_CHARS,
};
pub use provider::{
    ConnectionTestResult, CreateEnvelopeRequest, CreatedEnvelope, EnvelopeStatus, EsignProvider,
    ProviderEvent, SignedCopy, WebhookHeaders, WebhookParseResult,
};
pub use state::{apply_status, merge_recipient_status, StatusDecision};
