//! One test binary for the process-global auth admission suites (#323, state
//! class `serial`).
//!
//! Cargo treats `tests/auth_bounds/main.rs` as a single target named
//! `auth_bounds`. All four modules drive either
//! `core_api::auth::hash_gate::global` (a process-wide `OnceLock` whose first
//! caller fixes the slot count) or `core_api::auth::password::dummy_verify_count`
//! (a process-wide counter asserted as an exact delta). Every test here is
//! `#[serial_test::serial]`: the default serial key is process-wide across
//! modules, so no two tests in this binary overlap.
//!
//! The former standalone targets could not share a parallel binary:
//! - `auth_hash_bound_flow`, `mfa_hash_bound_flow` and `portal_hash_bound_flow`
//!   drain every hash slot to force a 503; the shared gate must be the
//!   one-slot gate before the first hash, so every ordinary test installs it
//!   at its start (including `auth_hash_bound_flow`, whose first case used to
//!   seed through the default gate before calling `one_slot_gate`).
//! - `auth_timing_flow` asserts exact dummy-verify deltas; the serial lock
//!   keeps a sibling verify out of its window, and it also installs the
//!   one-slot gate before hashing so the slot-count assertion in
//!   `mfa_hash_bound_flow` holds regardless of test order.
//!
//! The `caller` fixture is declared once at the crate root (`../support/caller.rs`)
//! so every auth flow in this binary mints from the same process-wide address
//! block, matching the portal group's contract; no two cases share an address.
//!
//! The ignored burst/timing measurements remain ignored and serial; when run
//! alone with `--ignored` they still install the configured shipped gate
//! through their first hashing request. No test was renamed, so
//! No test function was renamed. Ordinary substring filters still select the
//! same tests; libtest's full test names now carry the module segment, so
//! `--exact` callers use the qualified path — for example,
//! `cargo test --test auth_bounds auth_hash_bound_flow::login_answers_503_with_retry_after_when_the_hash_slots_are_taken -- --exact`.

#[path = "../support/caller.rs"]
mod caller;

mod auth_hash_bound_flow;
mod auth_timing_flow;
mod mfa_hash_bound_flow;
mod portal_hash_bound_flow;
