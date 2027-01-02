//! E-signature host entries (issue #406): `hmac_verify`, `http_upload` and
//! `http_download`.
//!
//! All three exist so an e-signature provider plugin can run without ever
//! holding a credential or a PDF:
//!
//! * `hmac_verify(profile, message, signature) -> data` asks the parent to
//!   check a webhook signature against the profile's verify-only sealed secret
//!   in constant time. The guest gets one boolean, never the secret.
//! * `http_upload(profile, request, slot) -> data` streams an invocation-bound
//!   INPUT slot as multipart form data through the parent transport. The file
//!   bytes never cross the worker pipe or enter guest memory.
//! * `http_download(profile, request, slot) -> data` streams the response body
//!   into a minted invocation-bound OUTPUT slot and returns metadata only
//!   (status, headers, slot id, bytes, sha256).
//!
//! The gates run here before any bytes are read for transport, the parent
//! re-checks the capability and egress allowlist against its own record, and
//! slots are bound per invocation — a guest can only name a slot the parent
//! bound for this call.

use super::{
    AbiParam, AbiReturn, GuestMemory, HostEntry, HostGate, HostReturn, ImplStatus, Registry,
};
use crate::abi::{self, Refusal};
use crate::egress::current as current_transport;
use crate::invocation::slot_id_is_legal;

const PARAMS: &[AbiParam] = &[
    AbiParam::I32,
    AbiParam::I32,
    AbiParam::I32,
    AbiParam::I32,
    AbiParam::I32,
    AbiParam::I32,
];

const MAX_URL_BYTES: usize = core_domain::egress::MAX_URL_BYTES;
const MAX_FILENAME_BYTES: usize = 255;
const MAX_CONTENT_TYPE_BYTES: usize = 160;
const MAX_FORM_FIELDS: usize = 64;

pub(super) fn register(registry: &mut Registry) {
    registry.register(HostEntry::new(
        "hmac_verify",
        PARAMS,
        AbiReturn::Data,
        HostGate::Hmac,
        ImplStatus::Shipped,
        hmac_verify_call,
    ));
    registry.register(HostEntry::new(
        "http_upload",
        PARAMS,
        AbiReturn::Data,
        HostGate::EgressUpload,
        ImplStatus::Shipped,
        upload_call,
    ));
    registry.register(HostEntry::new(
        "http_download",
        PARAMS,
        AbiReturn::Data,
        HostGate::EgressDownload,
        ImplStatus::Shipped,
        download_call,
    ));
}

fn reply_json<T: serde::Serialize>(value: &T) -> Result<HostReturn, Refusal> {
    let bytes = serde_json::to_vec(value).map_err(|_| Refusal::FrameInvalid)?;
    Ok(HostReturn::Data(abi::ok_frame(&bytes)))
}

fn hmac_verify_call(
    _state: &mut crate::host_fns::InvocationState,
    memory: &dyn GuestMemory,
    args: &[i32],
) -> Result<HostReturn, Refusal> {
    let profile = memory.read_str(args[0] as u32, args[1] as u32)?;
    let message = memory.read_str(args[2] as u32, args[3] as u32)?;
    let signature = memory.read_str(args[4] as u32, args[5] as u32)?;
    if message.len() > abi::HMAC_MESSAGE_MAX_BYTES
        || signature.len() > abi::HMAC_SIGNATURE_MAX_BYTES
    {
        return Err(Refusal::FrameInvalid);
    }
    let transport = current_transport().ok_or(Refusal::NotImplemented)?;
    let valid = transport.verify_hmac(&profile, &message, &signature)?;
    reply_json(&abi::HmacVerifyResult { valid })
}

/// A multipart field name: plain identifier, optionally with one indexed or
/// empty bracket suffix (`files[0]`, `files[]`, `file[0]`, `file`). This admits
/// Dropbox Sign's documented `files[0]` part without admitting separators,
/// quotes or control characters.
fn legal_file_field(name: &str) -> bool {
    if name.is_empty() || name.len() > 64 {
        return false;
    }
    let (base, suffix) = match name.split_once('[') {
        Some((base, rest)) => {
            let Some(index) = rest.strip_suffix(']') else {
                return false;
            };
            if index.contains('[') || index.contains(']') {
                return false;
            }
            if !index.is_empty() && !index.chars().all(|c| c.is_ascii_digit()) {
                return false;
            }
            (base, true)
        }
        None => (name, false),
    };
    let _ = suffix;
    !base.is_empty()
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn upload_call(
    _state: &mut crate::host_fns::InvocationState,
    memory: &dyn GuestMemory,
    args: &[i32],
) -> Result<HostReturn, Refusal> {
    let profile = memory.read_str(args[0] as u32, args[1] as u32)?;
    let raw = memory.read(args[2] as u32, args[3] as u32)?;
    let slot = memory.read_str(args[4] as u32, args[5] as u32)?;
    if !slot_id_is_legal(&slot) {
        return Err(Refusal::FrameInvalid);
    }
    let mut request: abi::HttpUploadRequest =
        serde_json::from_slice(&raw).map_err(|_| Refusal::FrameInvalid)?;
    if request.url.len() > MAX_URL_BYTES || request.method.trim().is_empty() {
        return Err(Refusal::FrameInvalid);
    }
    if request.filename.is_empty()
        || request.filename.len() > MAX_FILENAME_BYTES
        || request.filename.chars().any(char::is_control)
        || request.content_type.len() > MAX_CONTENT_TYPE_BYTES
        || request.content_type.chars().any(char::is_control)
        || !legal_file_field(&request.file_field)
        || request.fields.len() > MAX_FORM_FIELDS
    {
        return Err(Refusal::FrameInvalid);
    }
    if !request.slot.is_empty() && request.slot != slot {
        return Err(Refusal::FrameInvalid);
    }
    request.slot = slot;
    let transport = current_transport().ok_or(Refusal::NotImplemented)?;
    let response = transport.upload(&profile, &request)?;
    reply_json(&response)
}

fn download_call(
    _state: &mut crate::host_fns::InvocationState,
    memory: &dyn GuestMemory,
    args: &[i32],
) -> Result<HostReturn, Refusal> {
    let profile = memory.read_str(args[0] as u32, args[1] as u32)?;
    let raw = memory.read(args[2] as u32, args[3] as u32)?;
    let slot = memory.read_str(args[4] as u32, args[5] as u32)?;
    if !slot_id_is_legal(&slot) {
        return Err(Refusal::FrameInvalid);
    }
    let mut request: abi::HttpDownloadRequest =
        serde_json::from_slice(&raw).map_err(|_| Refusal::FrameInvalid)?;
    if request.url.len() > MAX_URL_BYTES || request.method.trim().is_empty() {
        return Err(Refusal::FrameInvalid);
    }
    if !request.slot.is_empty() && request.slot != slot {
        return Err(Refusal::FrameInvalid);
    }
    request.slot = slot;
    let transport = current_transport().ok_or(Refusal::NotImplemented)?;
    let reply = transport.download(&profile, &request)?;
    reply_json(&reply)
}

#[cfg(test)]
mod tests {
    use super::legal_file_field;

    #[test]
    fn indexed_multipart_field_names_are_admitted_and_hostile_ones_refused() {
        for legal in [
            "file",
            "files",
            "files[0]",
            "files[]",
            "file[0]",
            "files[12]",
        ] {
            assert!(legal_file_field(legal), "{legal}");
        }
        for illegal in [
            "",
            "a b",
            "files[0][1]",
            "files[-1]",
            "files[abc]",
            "files[0",
            "files]0[",
            "files\"x",
            "files\r\nx",
        ] {
            assert!(!legal_file_field(illegal), "{illegal}");
        }
    }
}
