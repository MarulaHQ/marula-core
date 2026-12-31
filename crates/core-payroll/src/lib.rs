//! Payroll export foundation (issue #526).
//!
//! Purpose: one canonical, pure definition of what Marula exports to a
//! payroll provider — the pay period, the approved-time dataset, the
//! integer-only totals, the mapping validation, the deterministic file
//! artifact, and the [`PayrollProvider`] adapter seam every provider
//! implementation (ADP, Gusto, Deel, the built-in CSV handoff and the test
//! fixture) plugs into.
//!
//! Boundary: Marula exports APPROVED TIME. It does not run payroll, calculate
//! withholding or taxes, make direct deposits, or file payroll returns. That
//! sentence is part of the product contract, not just the documentation.
//!
//! Non-purpose: no database, no HTTP, no encryption, no host clock reads in
//! the dataset or artifact code. Every input is injected so the same period
//! and the same approved entries always produce the same bytes and the same
//! hash.
//!
//! All time amounts are whole minutes in `i64`; no floating point appears in
//! this crate's public data shapes.

pub mod artifact;
pub mod dataset;
pub mod error;
pub mod fixture;
pub mod generic_csv;
pub mod mappings;
pub mod period;
pub mod provider;

pub use artifact::{artifact_sha256, render_generic_csv, GENERIC_CSV_COLUMNS};
pub use dataset::{
    assemble_dataset, dataset_diff, pay_code_key_for, DatasetDiff, EmployeeStatus, EntryChange,
    ExcludedCounts, ExcludedStatus, PayCodeTotal, PayrollDataset, PayrollEntry, SourceTimeEntry,
    WorkerTotal, DATASET_SCHEMA_VERSION, STANDARD_PAY_CODE_KEYS,
};
pub use error::{PayrollError, ProviderError};
pub use fixture::{FixtureMode, FixturePayrollProvider, FixtureSubmitGate};
pub use generic_csv::GenericCsvProvider;
pub use mappings::{
    offered_pay_code_keys, validate_mappings, MappingRefusal, PayCodeMapping, UnmappedPayCode,
    UnmappedWorker, WorkerMapping,
};
pub use period::{local_midnight_utc, PayPeriod};
pub use provider::{
    retry_backoff_ms, ArtifactRequest, ConnectionTestResult, GeneratedArtifact, HandoffMode,
    MappingValidationRequest, MappingValidationResult, PayrollProvider, ProviderCapabilities,
    ProviderContext, ProviderContextCreds, ProviderStatus, ProviderStatusState, SubmissionReceipt,
    SubmissionRequest, DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_REQUEST_TIMEOUT_SECS,
    MAX_SUBMIT_ATTEMPTS, RETRY_BACKOFF_BASE_MS,
};
