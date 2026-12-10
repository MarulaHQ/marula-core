//! Fuzz target: attachment admission.
//!
//! `validate_upload` is the allowlist gate: it sniffs magic bytes, checks the
//! file extension against the sniffed family, and rejects a declared content
//! type that contradicts either. The interesting inputs are the disagreements
//! (a PNG head named `.pdf`, a PDF head declared `image/png`, an executable
//! head with an innocent name), so the target drives all three fields at once.
//!
//! Input layout (NUL-separated, so corpus files stay readable):
//! `filename \0 declared_content_type \0 total_size \0 head`
//! The size is decimal; when absent it is the input length. The head keeps
//! every byte, including embedded NULs, because a real upload's body can carry
//! them and the sniffer has to reject that class. The head is then truncated to
//! `MAGIC_HEAD_LEN`, matching every caller.
#![no_main]

use core_domain::attachments::{
    sanitize_filename, validate_upload, DEFAULT_MAX_UPLOAD_BYTES, MAGIC_HEAD_LEN,
};
use libfuzzer_sys::fuzz_target;

fn next<'a>(parts: &mut impl Iterator<Item = &'a [u8]>) -> &'a [u8] {
    parts.next().unwrap_or_default()
}

fuzz_target!(|data: &[u8]| {
    // Split into at most four fields: the head is the remainder, so NUL bytes
    // inside it survive to `validate_upload` instead of starting a fifth field.
    let mut parts = data.splitn(4, |byte| *byte == 0);
    let filename = String::from_utf8_lossy(next(&mut parts));
    let declared = String::from_utf8_lossy(next(&mut parts));
    let size_field = next(&mut parts);
    let head = next(&mut parts);

    let _ = sanitize_filename(&filename);

    let total_size = std::str::from_utf8(size_field)
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(data.len() as i64);
    let head = &head[..head.len().min(MAGIC_HEAD_LEN)];

    let _ = validate_upload(
        &filename,
        &declared,
        head,
        total_size,
        DEFAULT_MAX_UPLOAD_BYTES,
    );
});
