//! Deterministic fixture/mock payroll provider: an in-memory API-submission
//! adapter used by tests and the dev/e2e stack to prove the foundation
//! contract without any network call.

use crate::artifact::{artifact_sha256, render_generic_csv};
use crate::error::ProviderError;
use crate::provider::{
    ArtifactRequest, ConnectionTestResult, GeneratedArtifact, HandoffMode,
    MappingValidationRequest, MappingValidationResult, PayrollProvider, ProviderCapabilities,
    ProviderContext, ProviderStatus, ProviderStatusState, SubmissionReceipt, SubmissionRequest,
};
use async_trait::async_trait;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// Provider key stored on connections.
pub const PROVIDER_KEY: &str = "stub_api";

/// What the fixture does with the next `submit` call. Tests switch this to
/// exercise the ledger's failed path without any network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureMode {
    Succeed,
    FailTransient,
    FailRejected,
    FailValidation,
    FailAuth,
    FailNetwork,
}

/// Per-connection fixture mode from `settings.fixture_mode`, so an API test
/// can drive each failure branch without mutating the shared provider. An
/// unknown or absent setting falls back to the provider's global mode.
fn mode_from_settings(settings: &serde_json::Value) -> Option<FixtureMode> {
    match settings.get("fixture_mode").and_then(|v| v.as_str())? {
        "succeed" => Some(FixtureMode::Succeed),
        "fail_transient" => Some(FixtureMode::FailTransient),
        "fail_rejected" => Some(FixtureMode::FailRejected),
        "fail_validation" => Some(FixtureMode::FailValidation),
        "fail_auth" => Some(FixtureMode::FailAuth),
        "fail_network" => Some(FixtureMode::FailNetwork),
        _ => None,
    }
}

struct SubmissionRecord {
    provider_reference: String,
    mode: FixtureMode,
}

/// A one-shot test-controlled barrier for one provider submission. The flow
/// test registers it by the provider idempotency key (the run id), waits for
/// `wait_entered`, runs its assertions, then calls `release`.
pub struct FixtureSubmitGate {
    entered: tokio::sync::Semaphore,
    release: tokio::sync::Semaphore,
}

impl FixtureSubmitGate {
    fn new() -> Self {
        Self {
            entered: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
        }
    }

    /// Wait until the provider call has reached this gate.
    pub async fn wait_entered(&self) {
        if let Ok(permit) = self.entered.acquire().await {
            permit.forget();
        }
    }

    /// Let the held provider call continue.
    pub fn release(&self) {
        self.release.add_permits(1);
    }

    async fn pass(&self) {
        self.entered.add_permits(1);
        let _permit = self.release.acquire().await.ok();
    }
}

/// In-memory fixture adapter. Holds the submission ledger keyed by the
/// ledger's `idempotency_key`; a repeated submit with the same key returns
/// the first receipt and does not count as a second call.
pub struct FixturePayrollProvider {
    mode: Mutex<FixtureMode>,
    submissions: Mutex<HashMap<String, SubmissionRecord>>,
    calls: Mutex<Vec<String>>,
    gates: Mutex<HashMap<String, Arc<FixtureSubmitGate>>>,
}

impl Default for FixturePayrollProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FixturePayrollProvider {
    pub fn new() -> Self {
        Self {
            mode: Mutex::new(FixtureMode::Succeed),
            submissions: Mutex::new(HashMap::new()),
            calls: Mutex::new(Vec::new()),
            gates: Mutex::new(HashMap::new()),
        }
    }

    /// Hold the next `submit` call for this provider idempotency key (the run
    /// id) behind a test-controlled barrier.
    pub fn hold_submit(&self, idempotency_key: &str) -> Arc<FixtureSubmitGate> {
        let gate = Arc::new(FixtureSubmitGate::new());
        if let Ok(mut gates) = self.gates.lock() {
            gates.insert(idempotency_key.to_string(), gate.clone());
        }
        gate
    }

    /// Switch what `submit` does next (succeed by default).
    pub fn set_mode(&self, mode: FixtureMode) {
        if let Ok(mut guard) = self.mode.lock() {
            *guard = mode;
        }
    }

    /// How many submit calls were made (including idempotent replays).
    pub fn call_count(&self) -> usize {
        self.calls.lock().map(|c| c.len()).unwrap_or(0)
    }

    /// How many distinct submissions were accepted (excludes replays that
    /// failed before recording).
    pub fn submission_count(&self) -> usize {
        self.submissions.lock().map(|s| s.len()).unwrap_or(0)
    }

    /// Recorded provider references, in insertion order by key.
    pub fn references(&self) -> BTreeMap<String, String> {
        let guard = self.submissions.lock().ok();
        let mut out = BTreeMap::new();
        if let Some(map) = guard {
            for (key, record) in map.iter() {
                out.insert(key.clone(), record.provider_reference.clone());
            }
        }
        out
    }

    pub fn reset(&self) {
        if let Ok(mut guard) = self.mode.lock() {
            *guard = FixtureMode::Succeed;
        }
        if let Ok(mut guard) = self.submissions.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.calls.lock() {
            guard.clear();
        }
        if let Ok(mut guard) = self.gates.lock() {
            guard.clear();
        }
    }
}

fn idempotency_record(
    provider: &FixturePayrollProvider,
    key: &str,
) -> Result<Option<SubmissionReceipt>, ProviderError> {
    let map = provider
        .submissions
        .lock()
        .map_err(|_| ProviderError::Unavailable {
            detail: Some("fixture submission store is poisoned".into()),
        })?;
    Ok(map.get(key).map(|record| SubmissionReceipt {
        provider_reference: record.provider_reference.clone(),
        status: "submitted".into(),
        detail: None,
    }))
}

#[async_trait]
impl PayrollProvider for FixturePayrollProvider {
    fn key(&self) -> &'static str {
        PROVIDER_KEY
    }

    fn display_name(&self) -> &'static str {
        "Stub API (test provider)"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            handoff: HandoffMode::ApiSubmission,
            supports_connection_test: true,
            supports_mapping_validation: true,
            supports_status_reconciliation: true,
            supports_worker_refresh: false,
        }
    }

    async fn test_connection(
        &self,
        ctx: &ProviderContext,
    ) -> Result<ConnectionTestResult, ProviderError> {
        let api_key = ctx.credentials.get("api_key").unwrap_or("").trim();
        if api_key.is_empty() {
            return Err(ProviderError::Auth {
                detail: Some("stub_api requires an `api_key` credential".into()),
            });
        }
        if let Some(base_url) = ctx.base_url.as_deref() {
            if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
                return Err(ProviderError::Configuration {
                    detail: "base_url must be an http(s) URL".into(),
                });
            }
        }
        Ok(ConnectionTestResult {
            ok: true,
            detail: "stub provider accepted the credential".into(),
            account: Some("stub-account-1".into()),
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
        let from = &req.dataset.period.from;
        let to = &req.dataset.period.to;
        Ok(GeneratedArtifact {
            filename: format!("stub-payroll-{from}-to-{to}.csv"),
            content_type: "text/csv; charset=utf-8".into(),
            sha256: artifact_sha256(&bytes),
            bytes,
        })
    }

    async fn submit(
        &self,
        ctx: &ProviderContext,
        req: &SubmissionRequest<'_>,
    ) -> Result<SubmissionReceipt, ProviderError> {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(req.idempotency_key.to_string());
        }
        let digest = req
            .artifact
            .map(|a| a.sha256.clone())
            .unwrap_or_else(|| artifact_sha256(req.idempotency_key.as_bytes()));
        // Idempotent replay: the same ledger key returns the first receipt
        // and never creates a second submission.
        if let Some(existing) = idempotency_record(self, req.idempotency_key)? {
            return Ok(existing);
        }
        let gate = self
            .gates
            .lock()
            .ok()
            .and_then(|mut gates| gates.remove(req.idempotency_key));
        if let Some(gate) = gate {
            gate.pass().await;
        }
        let mode = mode_from_settings(&ctx.settings)
            .unwrap_or_else(|| self.mode.lock().map(|m| *m).unwrap_or(FixtureMode::Succeed));
        match mode {
            FixtureMode::Succeed => {
                let provider_reference = format!("stub-{}", &digest[..16.min(digest.len())]);
                {
                    let mut map =
                        self.submissions
                            .lock()
                            .map_err(|_| ProviderError::Unavailable {
                                detail: Some("fixture submission store is poisoned".into()),
                            })?;
                    map.insert(
                        req.idempotency_key.to_string(),
                        SubmissionRecord {
                            provider_reference: provider_reference.clone(),
                            mode,
                        },
                    );
                }
                Ok(SubmissionReceipt {
                    provider_reference,
                    status: "submitted".into(),
                    detail: None,
                })
            }
            FixtureMode::FailTransient => Err(ProviderError::Unavailable {
                detail: Some("stub provider is temporarily unavailable".into()),
            }),
            FixtureMode::FailRejected => Err(ProviderError::Rejected {
                detail: Some("stub provider rejected the export".into()),
            }),
            FixtureMode::FailValidation => Err(ProviderError::Validation {
                detail: Some("stub provider refused a line as invalid".into()),
            }),
            FixtureMode::FailAuth => Err(ProviderError::Auth {
                detail: Some("stub provider rejected the credential".into()),
            }),
            FixtureMode::FailNetwork => Err(ProviderError::Network {
                detail: "stub provider timed out after sending the request".into(),
            }),
        }
    }

    async fn fetch_status(
        &self,
        _ctx: &ProviderContext,
        provider_reference: &str,
    ) -> Result<ProviderStatus, ProviderError> {
        let map = self
            .submissions
            .lock()
            .map_err(|_| ProviderError::Unavailable {
                detail: Some("fixture submission store is poisoned".into()),
            })?;
        let found = map
            .values()
            .find(|r| r.provider_reference == provider_reference);
        Ok(match found {
            Some(record) => ProviderStatus {
                provider_reference: provider_reference.to_string(),
                state: match record.mode {
                    FixtureMode::Succeed => ProviderStatusState::Succeeded,
                    _ => ProviderStatusState::Failed,
                },
                detail: None,
            },
            None => ProviderStatus {
                provider_reference: provider_reference.to_string(),
                state: ProviderStatusState::Unknown,
                detail: Some("no submission with this reference".into()),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::{assemble_dataset, EmployeeStatus, PayEntryInput};
    use crate::mappings::{PayCodeMapping, WorkerMapping};
    use crate::period::PayPeriod;
    use crate::provider::ProviderContextCreds;
    use chrono::{NaiveDate, TimeZone as _, Utc};
    use uuid::Uuid;

    fn ctx() -> ProviderContext {
        ProviderContext {
            connection_id: Uuid::from_u128(1),
            provider_key: PROVIDER_KEY.into(),
            base_url: Some("http://stub.invalid".into()),
            settings: serde_json::json!({}),
            credentials: ProviderContextCreds::from_pairs(&[("api_key", "test-key")]),
        }
    }

    fn req<'a>(
        dataset: &'a crate::dataset::PayrollDataset,
        workers: &'a [WorkerMapping],
        codes: &'a [PayCodeMapping],
        artifact: &'a GeneratedArtifact,
    ) -> SubmissionRequest<'a> {
        SubmissionRequest {
            dataset,
            workers,
            pay_codes: codes,
            artifact: Some(artifact),
            idempotency_key: "run-1",
        }
    }

    fn data() -> (
        crate::dataset::PayrollDataset,
        Vec<WorkerMapping>,
        Vec<PayCodeMapping>,
    ) {
        let period = PayPeriod {
            from: NaiveDate::from_ymd_opt(2026, 3, 1).unwrap(),
            to: NaiveDate::from_ymd_opt(2026, 3, 7).unwrap(),
            timezone: "UTC".into(),
        };
        let started = Utc.with_ymd_and_hms(2026, 3, 2, 9, 0, 0).unwrap();
        let dataset = assemble_dataset(
            &period,
            vec![PayEntryInput {
                entry_id: Uuid::from_u128(1),
                worker_id: Uuid::from_u128(10),
                display_name: "Ada".into(),
                email: "ada@example.test".into(),
                employee_status: Some(EmployeeStatus::Employee),
                started_at: started,
                ended_at: started + chrono::Duration::minutes(60),
                minutes: 60,
                billable: true,
                approval_status: "approved".into(),
                work_type: Some("remote".into()),
                time_category_slug: Some("remote".into()),
                time_category_label: None,
                notes: None,
                reference: None,
            }],
        )
        .expect("dataset");
        (
            dataset,
            vec![WorkerMapping {
                user_id: Uuid::from_u128(10),
                provider_worker_id: "EMP-1".into(),
                provider_display_name: None,
                provider_status: None,
                mapping_version: 1,
                updated_at: None,
            }],
            vec![PayCodeMapping {
                source_key: "remote".into(),
                provider_pay_code: "PAY-1".into(),
                provider_label: None,
                mapping_version: 1,
                updated_at: None,
            }],
        )
    }

    #[tokio::test]
    async fn submit_is_idempotent_on_the_ledger_key_and_records_a_reference() {
        let provider = FixturePayrollProvider::new();
        let (dataset, workers, codes) = data();
        let artifact = provider
            .generate_artifact(
                &ctx(),
                &ArtifactRequest {
                    dataset: &dataset,
                    workers: &workers,
                    pay_codes: &codes,
                },
            )
            .await
            .expect("artifact");

        let first = provider
            .submit(&ctx(), &req(&dataset, &workers, &codes, &artifact))
            .await
            .expect("first submit");
        assert!(first.provider_reference.starts_with("stub-"));
        assert_eq!(provider.submission_count(), 1);

        // Replay with the same idempotency key returns the SAME receipt and
        // does not double-submit.
        let second = provider
            .submit(&ctx(), &req(&dataset, &workers, &codes, &artifact))
            .await
            .expect("replay");
        assert_eq!(second, first);
        assert_eq!(provider.submission_count(), 1);
        assert_eq!(provider.call_count(), 2);

        let status = provider
            .fetch_status(&ctx(), &first.provider_reference)
            .await
            .expect("status");
        assert_eq!(status.state, ProviderStatusState::Succeeded);
    }

    #[tokio::test]
    async fn provider_failures_use_the_shared_taxonomy() {
        let provider = FixturePayrollProvider::new();
        let (dataset, workers, codes) = data();
        let artifact = provider
            .generate_artifact(
                &ctx(),
                &ArtifactRequest {
                    dataset: &dataset,
                    workers: &workers,
                    pay_codes: &codes,
                },
            )
            .await
            .expect("artifact");
        provider.set_mode(FixtureMode::FailTransient);
        let err = provider
            .submit(&ctx(), &req(&dataset, &workers, &codes, &artifact))
            .await
            .expect_err("transient failure");
        assert_eq!(err.code(), "provider_unavailable");
        assert!(err.retryable());
        assert_eq!(provider.submission_count(), 0);

        provider.set_mode(FixtureMode::FailRejected);
        let err = provider
            .submit(&ctx(), &req(&dataset, &workers, &codes, &artifact))
            .await
            .expect_err("rejected");
        assert_eq!(err.code(), "provider_rejected");
        assert!(!err.retryable());
        assert!(!err.acceptance_unknown());

        provider.set_mode(FixtureMode::FailNetwork);
        let err = provider
            .submit(&ctx(), &req(&dataset, &workers, &codes, &artifact))
            .await
            .expect_err("network timeout");
        assert_eq!(err.code(), "network_failed");
        assert!(err.acceptance_unknown());
        assert_eq!(provider.submission_count(), 0);

        // A connection's `fixture_mode` setting overrides the global mode.
        provider.set_mode(FixtureMode::Succeed);
        let mut failing_ctx = ctx();
        failing_ctx.settings = serde_json::json!({ "fixture_mode": "fail_transient" });
        let err = provider
            .submit(&failing_ctx, &req(&dataset, &workers, &codes, &artifact))
            .await
            .expect_err("settings-driven transient failure");
        assert_eq!(err.code(), "provider_unavailable");
        assert!(err.acceptance_unknown());
    }

    #[tokio::test]
    async fn connection_test_requires_a_credential_and_never_leaks_it() {
        let provider = FixturePayrollProvider::new();
        let ok = provider.test_connection(&ctx()).await.expect("passes");
        assert!(ok.ok);
        let empty = ProviderContext {
            credentials: ProviderContextCreds::default(),
            ..ctx()
        };
        let err = provider.test_connection(&empty).await.expect_err("refused");
        assert_eq!(err.code(), "auth_failed");
        assert!(!format!("{:?}", ctx()).contains("test-key"));
        assert!(!format!("{err:?}").contains("test-key"));
    }
}
