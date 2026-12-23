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
//! No test function was renamed. Ordinary substring filters still select the
//! same tests; libtest's full test names now carry the module segment, so
//! `--exact` callers use the qualified path — for example,
//! `cargo test --test serial_flows oidc_connection_hold_flow::anonymous_callback_holds_no_pooled_connection_across_provider_round_trips -- --exact`.

mod oidc_connection_hold_flow;
mod service_accounts_flow;
