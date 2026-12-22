//! One test binary for the pure contract checks (#323, state class `pure`).
//!
//! Cargo treats `tests/contracts/main.rs` as a single target named `contracts`,
//! so the four `mod` lines below compile and link into one binary instead of
//! four. Targeted by state, not topic: none of these needs the database, an env
//! override, a process-global gate or a schema reset.
//!
//! - `authz_coverage` is the source/OpenAPI authorization ratchet.
//! - `billing_release_view_contract` checks nullable money in the published
//!   OpenAPI document.
//! - `egress_dev_loopback` measures the typed loopback allowance against a
//!   real localhost listener.
//! - `error_envelope_snapshots` pins the error envelope; because insta names
//!   snapshots from the target and module path, its snapshots live in
//!   `tests/contracts/snapshots/contracts__error_envelope_snapshots__*.snap`.
//!
//! No test was renamed, so `cargo test --test contracts [filter]` selects the
//! same functions as the former targets.

mod authz_coverage;
mod billing_release_view_contract;
mod egress_dev_loopback;
mod error_envelope_snapshots;
