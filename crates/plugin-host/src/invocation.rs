//! Parent-side invocation context for e-signature surfaces (issue #406).
//!
//! Two things a guest of the `esign_providers` surface needs from the parent
//! without ever holding them itself:
//!
//! 1. **Invocation-bound slots.** A signature flow moves PDFs (the snapshot
//!    the sender chose and the signed copy the provider returns). Neither
//!    belongs in guest memory — the ABI caps output at 1 MiB and the guest is
//!    untrusted. The parent binds a named INPUT slot (immutable bytes) and
//!    mints named OUTPUT slots before dispatch; the guest names a slot id in
//!    `http_upload` / `http_download`, the parent streams the bytes, and the
//!    guest only ever sees metadata. A slot id that was not bound for THIS
//!    invocation is refused, so a guest can never reach an arbitrary object
//!    or another invocation's bytes.
//!
//! 2. **Sealed invocation credentials.** The e-signature connection stores its
//!    secrets AAD-bound in the org's database. The parent resolves each secret
//!    into a [`SealedCredential`] (ciphertext + AAD + declared injection) and
//!    presents it itself: `http_request`/`http_upload` inject the header,
//!    `hmac_verify` checks the webhook signature. Neither the guest nor the
//!    worker ever sees a plaintext secret.
//!
//! The context is created by core-api per invocation and borrowed mutably for
//! the call, so the caller can read a downloaded signed copy out of its output
//! slot as soon as `invoke_surface_with_context` returns.

use std::collections::BTreeMap;

use crate::abi::{self, Refusal};
use crate::egress::{CredentialAad, CredentialInjection, SealedCredential};

/// Longest slot identifier, matching [`abi::SLOT_ID_MAX_BYTES`].
pub const SLOT_ID_MAX_BYTES: usize = abi::SLOT_ID_MAX_BYTES;
/// Most slots one invocation may carry (inputs + outputs).
pub const MAX_SLOTS_PER_INVOCATION: usize = 8;

/// Slot identifiers are a closed lowercase shape so a log line or an audit
/// detail can print one without escaping.
pub fn slot_id_is_legal(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= SLOT_ID_MAX_BYTES
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The invocation-bound slots for one call.
#[derive(Debug, Clone, Default)]
pub struct InvocationSlots {
    inputs: BTreeMap<String, Vec<u8>>,
    outputs: BTreeMap<String, Option<Vec<u8>>>,
}

impl InvocationSlots {
    pub fn new() -> Self {
        Self::default()
    }

    fn slot_count(&self) -> usize {
        self.inputs.len() + self.outputs.len()
    }

    /// Binds a read-only input slot. The bytes are capped at
    /// [`abi::SLOT_MAX_BYTES`] here as well as at the transport.
    pub fn bind_input(&mut self, id: impl Into<String>, bytes: Vec<u8>) -> Result<(), String> {
        let id = id.into();
        if !slot_id_is_legal(&id) {
            return Err(format!("slot id {id:?} must match [a-z][a-z0-9_]{{0,31}}"));
        }
        if bytes.len() > abi::SLOT_MAX_BYTES {
            return Err(format!(
                "slot {id:?} holds {} bytes, above the {} byte slot limit",
                bytes.len(),
                abi::SLOT_MAX_BYTES
            ));
        }
        if self.outputs.contains_key(&id) {
            return Err(format!("slot {id:?} is already an output slot"));
        }
        if !self.inputs.contains_key(&id) && self.slot_count() >= MAX_SLOTS_PER_INVOCATION {
            return Err(format!(
                "invocation already holds {MAX_SLOTS_PER_INVOCATION} slots"
            ));
        }
        self.inputs.insert(id, bytes);
        Ok(())
    }

    /// Mints an output slot the guest may write exactly one download into.
    pub fn mint_output(&mut self, id: impl Into<String>) -> Result<(), String> {
        let id = id.into();
        if !slot_id_is_legal(&id) {
            return Err(format!("slot id {id:?} must match [a-z][a-z0-9_]{{0,31}}"));
        }
        if self.inputs.contains_key(&id) {
            return Err(format!("slot {id:?} is already an input slot"));
        }
        if !self.outputs.contains_key(&id) && self.slot_count() >= MAX_SLOTS_PER_INVOCATION {
            return Err(format!(
                "invocation already holds {MAX_SLOTS_PER_INVOCATION} slots"
            ));
        }
        self.outputs.insert(id, None);
        Ok(())
    }

    pub fn input(&self, id: &str) -> Option<&[u8]> {
        self.inputs.get(id).map(Vec::as_slice)
    }

    pub fn output(&self, id: &str) -> Option<&[u8]> {
        self.outputs.get(id).and_then(|slot| slot.as_deref())
    }

    /// Whether `id` names a slot this invocation bound for writing.
    pub fn is_output(&self, id: &str) -> bool {
        self.outputs.contains_key(id)
    }

    /// Stores a downloaded body in a minted output slot. The cap is enforced
    /// before the bytes are kept; an unminted slot, a slot already written in
    /// this invocation, or an oversized payload is a typed refusal.
    pub(crate) fn write_output(&mut self, id: &str, bytes: Vec<u8>) -> Result<(), Refusal> {
        let Some(existing) = self.outputs.get(id) else {
            return Err(Refusal::SlotUnavailable);
        };
        if existing.is_some() {
            return Err(Refusal::SlotUnavailable);
        }
        if bytes.len() > abi::SLOT_MAX_BYTES {
            return Err(Refusal::SlotTooLarge);
        }
        self.outputs.insert(id.to_string(), Some(bytes));
        Ok(())
    }

    /// Whether an output slot is still empty, so a download may write it once.
    pub fn output_available(&self, id: &str) -> bool {
        matches!(self.outputs.get(id), Some(None))
    }
}

/// One sealed credential the parent resolved for this invocation. The profile
/// is the egress profile (HTTP) or verify profile (`hmac_verify`) the guest
/// names; the parent is the only side that decrypts it.
#[derive(Clone)]
pub struct InvocationCredential {
    pub profile: String,
    /// The manifest-declared secret field name. For logging/audit only.
    pub secret_field: String,
    /// How the parent injects the secret into an HTTP request. `None` means
    /// verify-only: usable by `hmac_verify`, never sent in a header.
    pub injection: Option<CredentialInjection>,
    pub header_name: Option<String>,
    /// AAD the ciphertext was sealed against.
    pub aad: Vec<u8>,
    /// Ciphertext.
    pub sealed: Vec<u8>,
}

impl std::fmt::Debug for InvocationCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InvocationCredential")
            .field("profile", &self.profile)
            .field("secret_field", &self.secret_field)
            .field("injection", &self.injection)
            .field("header_name", &self.header_name)
            .field(
                "sealed",
                &format_args!("<{} sealed bytes>", self.sealed.len()),
            )
            .finish()
    }
}

impl InvocationCredential {
    /// The parent's presentation shape for this credential. A verify-only
    /// credential has none, so an HTTP call naming its profile is refused
    /// rather than sending a secret that was never meant to be a header.
    pub fn as_sealed_credential(&self) -> Result<SealedCredential, Refusal> {
        let injection = self.injection.ok_or(Refusal::CredentialRefused)?;
        let header_name = match injection {
            CredentialInjection::Raw => self
                .header_name
                .clone()
                .ok_or(Refusal::CredentialRefused)?
                .to_ascii_lowercase(),
            CredentialInjection::Bearer | CredentialInjection::Basic => "authorization".to_string(),
        };
        Ok(SealedCredential {
            aad: CredentialAad::Explicit(self.aad.clone()),
            header_name,
            injection,
            sealed: self.sealed.clone(),
        })
    }
}

/// Everything core-api binds to one e-signature surface invocation.
#[derive(Debug, Clone, Default)]
pub struct InvocationContext {
    pub slots: InvocationSlots,
    credentials: Vec<InvocationCredential>,
}

impl InvocationContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one sealed credential. Profiles are unique per invocation: a
    /// second credential for the same profile is a programming error and is
    /// rejected rather than shadowing the first.
    pub fn add_credential(&mut self, credential: InvocationCredential) -> Result<(), String> {
        if credential.profile.is_empty() || credential.profile.len() > 64 {
            return Err("credential profile must be 1..=64 bytes".into());
        }
        if self
            .credentials
            .iter()
            .any(|existing| existing.profile == credential.profile)
        {
            return Err(format!(
                "credential profile {:?} is declared twice for one invocation",
                credential.profile
            ));
        }
        self.credentials.push(credential);
        Ok(())
    }

    pub fn credential_for(&self, profile: &str) -> Option<&InvocationCredential> {
        self.credentials
            .iter()
            .find(|credential| credential.profile == profile)
    }

    pub fn credentials(&self) -> &[InvocationCredential] {
        &self.credentials
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_ids_are_closed_and_bound_per_invocation() {
        let mut slots = InvocationSlots::new();
        assert!(slots.bind_input("document", b"%PDF-1.7".to_vec()).is_ok());
        assert!(slots.bind_input("Bad-Id", b"x".to_vec()).is_err());
        assert!(slots.mint_output("signed_copy").is_ok());
        assert!(slots.is_output("signed_copy"));
        assert!(!slots.is_output("document"));
        assert_eq!(slots.input("document"), Some(&b"%PDF-1.7"[..]));
        assert_eq!(slots.input("signed_copy"), None);

        // An unminted output slot is refused, not created on demand.
        assert_eq!(
            slots.write_output("other", vec![1]),
            Err(Refusal::SlotUnavailable)
        );
        assert!(slots.write_output("signed_copy", vec![1, 2, 3]).is_ok());
        assert_eq!(slots.output("signed_copy"), Some(&[1u8, 2, 3][..]));

        // An output slot accepts exactly one write per invocation.
        assert_eq!(
            slots.write_output("signed_copy", vec![9]),
            Err(Refusal::SlotUnavailable)
        );
        assert_eq!(slots.output("signed_copy"), Some(&[1u8, 2, 3][..]));

        // Oversized input and output payloads are refused by the slot cap.
        assert!(slots
            .bind_input("huge", vec![0; abi::SLOT_MAX_BYTES + 1])
            .is_err());
        assert!(slots.mint_output("huge_out").is_ok());
        assert_eq!(
            slots.write_output("huge_out", vec![0; abi::SLOT_MAX_BYTES + 1]),
            Err(Refusal::SlotTooLarge)
        );
    }

    #[test]
    fn verify_only_credentials_never_become_http_headers() {
        let verify = InvocationCredential {
            profile: "webhook".into(),
            secret_field: "webhook_secret".into(),
            injection: None,
            header_name: None,
            aad: b"aad".to_vec(),
            sealed: vec![1, 2, 3],
        };
        assert_eq!(
            verify.as_sealed_credential().err(),
            Some(Refusal::CredentialRefused)
        );
        let api = InvocationCredential {
            profile: "api".into(),
            secret_field: "api_key".into(),
            injection: Some(CredentialInjection::Basic),
            header_name: None,
            aad: b"aad".to_vec(),
            sealed: vec![1, 2, 3],
        };
        let sealed = api.as_sealed_credential().expect("http credential");
        assert_eq!(sealed.header_name, "authorization");
        assert_eq!(sealed.injection, CredentialInjection::Basic);
    }

    #[test]
    fn duplicate_credential_profiles_are_rejected() {
        let credential = || InvocationCredential {
            profile: "api".into(),
            secret_field: "api_key".into(),
            injection: Some(CredentialInjection::Bearer),
            header_name: None,
            aad: b"aad".to_vec(),
            sealed: vec![1],
        };
        let mut context = InvocationContext::new();
        assert!(context.add_credential(credential()).is_ok());
        assert!(context.add_credential(credential()).is_err());
        assert_eq!(context.credentials().len(), 1);
    }
}

#[cfg(test)]
mod ownership_tests {
    use super::*;

    #[test]
    fn write_output_only_succeeds_once() {
        let mut slots = InvocationSlots::new();
        slots.mint_output("signed_pdf").expect("mint");
        assert!(slots.output_available("signed_pdf"));
        slots
            .write_output("signed_pdf", b"first".to_vec())
            .expect("first write");
        assert!(!slots.output_available("signed_pdf"));
        assert_eq!(
            slots.write_output("signed_pdf", b"second".to_vec()),
            Err(Refusal::SlotUnavailable),
            "a second download cannot replace the first"
        );
        assert_eq!(slots.output("signed_pdf"), Some(b"first".as_slice()));
    }
}
