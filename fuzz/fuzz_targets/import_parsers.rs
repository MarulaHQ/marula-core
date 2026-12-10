//! Fuzz target: the core-domain import edge.
//!
//! Two decoders feed one validator. `parse_csv_chunk` sees text (the wire is
//! already UTF-8, so the target decodes lossily to reach the parser with every
//! byte sequence), `parse_json_chunk` sees a parsed JSON value, and both hand
//! their rows to `build_specs`, which is the row-validator surface behind every
//! import family. The target walks all eight entity kinds because the catalog
//! and the required-field rules differ per kind.
//!
//! The target itself asserts nothing: a panic here is the finding, and the
//! input that caused it is saved under `fuzz/artifacts/import_parsers/`.
#![no_main]

use core_domain::import_core::{
    build_specs, parse_csv_chunk, parse_json_chunk, EntityKind, MAX_ROWS_PER_CHUNK,
};
use libfuzzer_sys::fuzz_target;

const KINDS: [EntityKind; 8] = [
    EntityKind::Client,
    EntityKind::Site,
    EntityKind::Contact,
    EntityKind::Board,
    EntityKind::Ticket,
    EntityKind::TimeEntry,
    EntityKind::KbCategory,
    EntityKind::KbArticle,
];

fn validate(rows: &[core_domain::import_core::RawRow]) {
    // The API rejects an oversized chunk before validation, so an enormous
    // parsed row set is not a shape the validator ever sees.
    if rows.len() > MAX_ROWS_PER_CHUNK {
        return;
    }
    for kind in KINDS {
        let _ = build_specs(kind, rows);
    }
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Ok(rows) = parse_csv_chunk(&text) {
        validate(&rows);
    }

    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(data) {
        if let Ok(rows) = parse_json_chunk(&value) {
            validate(&rows);
        }
    }
});
