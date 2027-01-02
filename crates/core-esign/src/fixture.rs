//! A deterministic in-memory [`EsignProvider`] for tests. It makes no network
//! call and models the provider contract (idempotent create by request id,
//! typed failures, status script, signed copy download and HMAC webhook
//! verification) so core-api tests can exercise the request pipeline without a
//! stub server or live credentials.

use std::collections::BTreeMap;
use std::sync::Mutex;

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use uuid::Uuid;

use crate::error::ProviderError;
use crate::model::{EsignRequestStatus, RecipientStatus, RecipientUpdate};
use crate::provider::{
    ConnectionTestResult, CreateEnvelopeRequest, CreatedEnvelope, EnvelopeStatus, EsignProvider,
    ProviderCapabilities, ProviderEvent, SignedCopy, WebhookHeaders, WebhookParseResult,
};

type HmacSha256 = Hmac<Sha256>;

#[derive(Default)]
struct State {
    envelopes: BTreeMap<String, (String, EsignRequestStatus)>,
    create_calls: usize,
    void_calls: usize,
    next_error: Option<ProviderError>,
    status_override: Option<EsignRequestStatus>,
    recipient_override: Vec<RecipientUpdate>,
    webhook_secret: Option<String>,
}

/// Deterministic test provider.
pub struct FixtureEsignProvider {
    state: Mutex<State>,
}

impl Default for FixtureEsignProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FixtureEsignProvider {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub fn with_webhook_secret(secret: &str) -> Self {
        let provider = Self::new();
        provider.lock_state().webhook_secret = Some(secret.to_string());
        provider
    }

    /// Makes the next provider call fail with `error`.
    pub fn fail_next(&self, error: ProviderError) {
        self.lock_state().next_error = Some(error);
    }

    pub fn set_status(&self, status: EsignRequestStatus) {
        self.lock_state().status_override = Some(status);
    }

    pub fn create_calls(&self) -> usize {
        self.lock_state().create_calls
    }

    pub fn void_calls(&self) -> usize {
        self.lock_state().void_calls
    }

    fn take_error(&self) -> Option<ProviderError> {
        self.lock_state().next_error.take()
    }

    /// Builds a signed webhook payload + signature for tests.
    pub fn signed_webhook(secret: &str, body: &str) -> (WebhookHeaders, Vec<u8>) {
        let signature = match HmacSha256::new_from_slice(secret.as_bytes()) {
            Ok(mut mac) => {
                mac.update(body.as_bytes());
                hex::encode(mac.finalize().into_bytes())
            }
            Err(_) => String::new(),
        };
        let headers = WebhookHeaders::new([("x-marula-fixture-signature".to_string(), signature)]);
        (headers, body.as_bytes().to_vec())
    }
}

#[async_trait]
impl EsignProvider for FixtureEsignProvider {
    fn name(&self) -> &str {
        "fixture"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            connection_test: true,
            webhooks: true,
            resend: true,
            signed_copy: true,
            certificate: true,
        }
    }

    async fn test_connection(&self) -> Result<ConnectionTestResult, ProviderError> {
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        Ok(ConnectionTestResult {
            ok: true,
            account_label: Some("Fixture Sign".into()),
            detail: None,
        })
    }

    async fn create_envelope(
        &self,
        request: &CreateEnvelopeRequest,
    ) -> Result<CreatedEnvelope, ProviderError> {
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        let mut state = self.lock_state();
        state.create_calls += 1;
        // Idempotent by the stored idempotency key: a retry returns the same
        // envelope. Empty keys fall back to the request id.
        let key = if request.idempotency_key.is_empty() {
            request.request_id.to_string()
        } else {
            request.idempotency_key.clone()
        };
        if let Some((envelope_id, _)) = state.envelopes.get(&key) {
            return Ok(CreatedEnvelope {
                envelope_id: envelope_id.clone(),
                status: state.status_override.unwrap_or(EsignRequestStatus::Sent),
                detail: None,
            });
        }
        let envelope_id = format!("fixture-envelope-{}", request.request_id);
        let status = state.status_override.unwrap_or(EsignRequestStatus::Sent);
        state.envelopes.insert(key, (envelope_id.clone(), status));
        Ok(CreatedEnvelope {
            envelope_id,
            status,
            detail: None,
        })
    }

    async fn void_envelope(
        &self,
        _envelope_id: &str,
        _reason: Option<&str>,
    ) -> Result<(), ProviderError> {
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        self.lock_state().void_calls += 1;
        Ok(())
    }

    async fn resend_envelope(&self, _envelope_id: &str) -> Result<(), ProviderError> {
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        Ok(())
    }

    async fn fetch_status(&self, envelope_id: &str) -> Result<EnvelopeStatus, ProviderError> {
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        let state = self.lock_state();
        let status = state.status_override.unwrap_or(EsignRequestStatus::Viewed);
        Ok(EnvelopeStatus {
            envelope_id: envelope_id.to_string(),
            status,
            recipients: state.recipient_override.clone(),
            provider_event_id: None,
            detail: None,
        })
    }

    async fn download_signed_copy(&self, envelope_id: &str) -> Result<SignedCopy, ProviderError> {
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        Ok(SignedCopy {
            pdf: b"%PDF-1.7\n% fixture signed copy\n".to_vec(),
            pdf_filename: format!("{envelope_id}-signed.pdf"),
            certificate: Some(b"%PDF-1.7\n% fixture audit certificate\n".to_vec()),
            certificate_filename: Some(format!("{envelope_id}-certificate.pdf")),
        })
    }

    async fn verify_and_parse_webhook(
        &self,
        headers: &WebhookHeaders,
        raw_body: &[u8],
    ) -> Result<WebhookParseResult, ProviderError> {
        if let Some(error) = self.take_error() {
            return Err(error);
        }
        let secret = self.lock_state().webhook_secret.clone();
        if let Some(secret) = secret {
            let presented = headers
                .get("x-marula-fixture-signature")
                .ok_or(ProviderError::WebhookSignatureInvalid)?;
            let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
                .map_err(|_| ProviderError::WebhookSignatureInvalid)?;
            mac.update(raw_body);
            let expected = hex::encode(mac.finalize().into_bytes());
            if !constant_time_eq(
                expected.as_bytes(),
                presented.to_ascii_lowercase().as_bytes(),
            ) {
                return Err(ProviderError::WebhookSignatureInvalid);
            }
        }
        let value: serde_json::Value =
            serde_json::from_slice(raw_body).map_err(|e| ProviderError::WebhookMalformed {
                detail: e.to_string(),
            })?;
        let envelope_id = value
            .get("envelope_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| ProviderError::WebhookMalformed {
                detail: "envelope_id is required".into(),
            })?
            .to_string();
        let status = value
            .get("status")
            .and_then(serde_json::Value::as_str)
            .and_then(EsignRequestStatus::parse)
            .ok_or_else(|| ProviderError::WebhookMalformed {
                detail: "status is required".into(),
            })?;
        let event_id = value
            .get("event_id")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("fixture-event")
            .to_string();
        let mut recipients = Vec::new();
        if let Some(list) = value
            .get("recipients")
            .and_then(serde_json::Value::as_array)
        {
            for item in list {
                let email = item
                    .get("email")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let status = item
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .and_then(RecipientStatus::parse)
                    .unwrap_or(RecipientStatus::Pending);
                recipients.push(RecipientUpdate {
                    email: crate::model::normalize_email(&email),
                    status,
                });
            }
        }
        Ok(WebhookParseResult::Accepted(vec![ProviderEvent {
            event_id,
            envelope_id,
            status,
            recipients,
            occurred_at: value
                .get("occurred_at")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            detail: None,
        }]))
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// A helper for tests that need a fresh request id and key pair.
pub fn fixture_request(request_id: Uuid) -> CreateEnvelopeRequest {
    use crate::model::{idempotency_key, RecipientInput, RecipientRole};
    CreateEnvelopeRequest {
        request_id,
        idempotency_key: idempotency_key(request_id),
        filename: "quote.pdf".into(),
        snapshot: b"%PDF-1.7\n% fixture snapshot\n".to_vec(),
        recipients: vec![RecipientInput {
            name: "Client Signer".into(),
            email: "signer@example.com".into(),
            role: RecipientRole::Signer,
            routing_order: 1,
        }],
        subject: "Please sign".into(),
        message: "Please review and sign.".into(),
        metadata: BTreeMap::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn create_is_idempotent_by_request_id() {
        let provider = FixtureEsignProvider::new();
        let request = fixture_request(Uuid::now_v7());
        let first = provider.create_envelope(&request).await.expect("create");
        let second = provider.create_envelope(&request).await.expect("retry");
        assert_eq!(first.envelope_id, second.envelope_id);
        assert_eq!(provider.create_calls(), 2);
    }

    #[tokio::test]
    async fn typed_errors_are_injected_once() {
        let provider = FixtureEsignProvider::new();
        provider.fail_next(ProviderError::RateLimited {
            retry_after_secs: Some(5),
        });
        let request = fixture_request(Uuid::now_v7());
        assert!(matches!(
            provider.create_envelope(&request).await,
            Err(ProviderError::RateLimited { .. })
        ));
        assert!(provider.create_envelope(&request).await.is_ok());
    }

    #[tokio::test]
    async fn webhook_verification_is_constant_time_and_rejects_forgery() {
        let provider = FixtureEsignProvider::with_webhook_secret("s3cret");
        let body = r#"{"event_id":"e1","envelope_id":"env-1","status":"viewed"}"#;
        let (headers, bytes) = FixtureEsignProvider::signed_webhook("s3cret", body);
        let parsed = provider
            .verify_and_parse_webhook(&headers, &bytes)
            .await
            .expect("valid signature");
        match parsed {
            WebhookParseResult::Accepted(events) => {
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].envelope_id, "env-1");
                assert_eq!(events[0].status, EsignRequestStatus::Viewed);
            }
        }
        let (forged_headers, forged_bytes) = FixtureEsignProvider::signed_webhook("wrong", body);
        assert_eq!(
            provider
                .verify_and_parse_webhook(&forged_headers, &forged_bytes)
                .await,
            Err(ProviderError::WebhookSignatureInvalid)
        );
    }

    #[tokio::test]
    async fn webhook_failure_injection_is_one_shot() {
        let provider = FixtureEsignProvider::new();
        provider.fail_next(ProviderError::Unavailable {
            detail: "temporary".into(),
        });
        let body = r#"{"event_id":"e1","envelope_id":"env-1","status":"viewed"}"#;
        let (headers, bytes) = FixtureEsignProvider::signed_webhook("s3cret", body);
        assert!(matches!(
            provider.verify_and_parse_webhook(&headers, &bytes).await,
            Err(ProviderError::Unavailable { .. })
        ));
        assert!(provider
            .verify_and_parse_webhook(&headers, &bytes)
            .await
            .is_ok());
    }
}
