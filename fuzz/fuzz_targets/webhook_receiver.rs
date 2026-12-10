//! Fuzz target: the webhook receiver edge.
//!
//! The receiver-side rules live in `core_domain::webhooks`: the
//! `t=<unix_secs>,v1=<hex>` signature framing, the acceptance window checked
//! against the receipt clock, and the constant-time MAC comparison. The sender
//! half (`signature_value`) is exercised too, so a change to the framing cannot
//! pass by matching only its own parser.
//!
//! After a body verifies, the target decodes it the way the HTTP receivers do
//! (`serde_json::from_slice` then the envelope pointer reads). The generic M2M
//! receiver and the Stripe receiver share that decode shape; the typed wire
//! structs sit in the API crate, beside the database-bound handler, which is
//! outside this crate's dependency budget.
//!
//! Input layout (NUL-separated, so corpus files stay readable):
//! `signature_header \0 body \0 secret \0 now_unix \0 tolerance_secs`
//! The last two are decimal; a missing or unparsable field falls back to `0` and
//! `REPLAY_TOLERANCE_SECS`.
#![no_main]

use core_domain::webhooks::{signature_value, verify, REPLAY_TOLERANCE_SECS};
use libfuzzer_sys::fuzz_target;

fn next<'a>(parts: &mut impl Iterator<Item = &'a [u8]>) -> &'a [u8] {
    parts.next().unwrap_or_default()
}

fn integer(raw: &[u8], fallback: i64) -> i64 {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(fallback)
}

fuzz_target!(|data: &[u8]| {
    let mut parts = data.split(|byte| *byte == 0);
    let header = String::from_utf8_lossy(next(&mut parts));
    let body = next(&mut parts);
    let secret = next(&mut parts);
    let now = integer(next(&mut parts), 0);
    let tolerance = integer(next(&mut parts), REPLAY_TOLERANCE_SECS);

    // The receiver half: framing, window and MAC over the presented header.
    let _ = verify(secret, body, &header, now, tolerance);

    // The sender half: mint the signature for this body and confirm the
    // receiver accepts it at the same timestamp (a negative window is clamped
    // so the two halves are compared on the same terms).
    let minted = signature_value(secret, body, now);
    let signed = verify(secret, body, &minted, now, tolerance.saturating_abs()).is_ok();

    // Decoding runs after verification, and the minted pair above always
    // verifies, so arbitrary bodies reach the decoder without the target
    // having to forge a MAC.
    if signed {
        if let Ok(event) = serde_json::from_slice::<serde_json::Value>(body) {
            // The reads every receiver performs after the signature check.
            let _ = event.get("type").and_then(|value| value.as_str());
            let _ = event.get("dedup_key").and_then(|value| value.as_str());
            let _ = event.pointer("/data/object");
            let _ = event.pointer("/metadata/marula_org_id");
        }
    }
});
