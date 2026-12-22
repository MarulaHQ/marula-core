//! One test binary for the serial-only DB flows (#323, state class `serial`).
//!
//! Cargo treats `tests/serial_flows/main.rs` as a single target named
//! `serial_flows`. Both modules annotate every test `#[serial_test::serial]`:
//! `service_accounts_flow` drives the loopback certificate-auth lifecycle and
//! `oidc_connection_hold_flow` samples a whole-database `pg_stat_activity`
//! property, which requires no neighbouring OIDC callback or transaction to
//! overlap the measurement. Because every test in this binary takes the same
//! process-wide default serial lock, the sampler cannot overlap a sibling
//! flow even though the two suites now share one binary.
//!
//! Neither module resets the schema, overrides the environment or relies on
//! process-global state that another module writes. No test was renamed, so
//! `cargo test --test serial_flows [filter]` selects the same functions as the
//! former targets.

mod oidc_connection_hold_flow;
mod service_accounts_flow;
