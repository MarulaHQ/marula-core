//! Built-in generic CSV provider: file-artifact handoff that works before
//! any vendor adapter lands.

use crate::artifact::{artifact_sha256, render_generic_csv};
use crate::error::ProviderError;
use crate::period::PayPeriod;
use crate::provider::{
    ArtifactRequest, ConnectionTestResult, GeneratedArtifact, HandoffMode,
    MappingValidationRequest, MappingValidationResult, PayrollProvider, ProviderCapabilities,
    ProviderContext, ProviderStatus, ProviderStatusState, SubmissionReceipt, SubmissionRequest,
};
use async_trait::async_trait;

/// Provider key stored on connections.
pub const PROVIDER_KEY: &str = "generic_csv";

#[derive(Debug, Default, Clone, Copy)]
pub struct GenericCsvProvider;

impl GenericCsvProvider {
    pub fn new() -> Self {
        Self
    }
}

fn artifact_filename(dataset: &crate::dataset::PayrollDataset) -> String {
    let PayPeriod {
        from,
        to,
        timezone: _,
    } = &dataset.period;
    format!("payroll-{from}-to-{to}.csv")
}

#[async_trait]
impl PayrollProvider for GenericCsvProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    fn display_name(&self) -> &'static str {
        "Generic CSV file"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            handoff: HandoffMode::FileArtifact,
            supports_connection_test: true,
            supports_mapping_validation: true,
            supports_status_reconciliation: false,
            supports_worker_refresh: false,
        }
    }

    async fn test_connection(
        &self,
        ctx: &ProviderContext,
    ) -> Result<ConnectionTestResult, ProviderError> {
        if let Some(base_url) = ctx.base_url.as_deref() {
            if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
                return Err(ProviderError::Configuration {
                    detail: "base_url must be an http(s) URL".into(),
                });
            }
        }
        Ok(ConnectionTestResult {
            ok: true,
            detail:
                "the generic CSV provider needs no remote connection; files are generated locally"
                    .into(),
            account: None,
        })
    }

    async fn validate_mappings(
        &self,
        _ctx: &ProviderContext,
        req: &MappingValidationRequest,
    ) -> Result<MappingValidationResult, ProviderError> {
        let mut issues = Vec::new();
        for worker in &req.workers {
            if worker.provider_worker_id.trim().is_empty() {
                issues.push(format!(
                    "worker {} has an empty provider id",
                    worker.user_id
                ));
            }
        }
        for code in &req.pay_codes {
            if code.provider_pay_code.trim().is_empty() {
                issues.push(format!(
                    "pay code `{}` has an empty provider code",
                    code.source_key
                ));
            }
        }
        Ok(MappingValidationResult {
            ok: issues.is_empty(),
            issues,
        })
    }

    async fn generate_artifact(
        &self,
        _ctx: &ProviderContext,
        req: &ArtifactRequest<'_>,
    ) -> Result<GeneratedArtifact, ProviderError> {
        let bytes = render_generic_csv(req.dataset, req.workers, req.pay_codes).map_err(|e| {
            ProviderError::Validation {
                detail: Some(e.to_string()),
            }
        })?;
        Ok(GeneratedArtifact {
            filename: artifact_filename(req.dataset),
            content_type: "text/csv; charset=utf-8".into(),
            sha256: artifact_sha256(&bytes),
            bytes,
        })
    }

    async fn submit(
        &self,
        _ctx: &ProviderContext,
        _req: &SubmissionRequest<'_>,
    ) -> Result<SubmissionReceipt, ProviderError> {
        Err(ProviderError::Configuration {
            detail: "the generic CSV provider produces a downloadable file and does not accept API submission"
                .into(),
        })
    }

    async fn fetch_status(
        &self,
        _ctx: &ProviderContext,
        _provider_reference: &str,
    ) -> Result<ProviderStatus, ProviderError> {
        Err(ProviderError::Configuration {
            detail: "the generic CSV provider has no provider-side status; download the artifact instead"
                .into(),
        })
    }
}

/// Helper for status-unknown responses from stub providers.
pub fn unknown_status(provider_reference: &str) -> ProviderStatus {
    ProviderStatus {
        provider_reference: provider_reference.to_string(),
        state: ProviderStatusState::Unknown,
        detail: None,
    }
}
