//! One test binary for the HTTP-surface flows (pilot for consolidating the
//! `tests/*_flow.rs` targets).
//!
//! Cargo treats `tests/<dir>/main.rs` as a single target named `<dir>`, so the
//! `mod` lines below compile and link into one binary instead of many.
//! Each module is one former `tests/<name>_flow.rs` target, moved unchanged
//! apart from importing the harness from `common`; no test function was
//! renamed. Ordinary substring filters select the same tests, while `--exact`
//! callers use the module-qualified path (for example,
//! `http_flows`' `authz_matrix::authorization_matrix`).
//!
//! What a merged binary shares that separate ones did not: one process, one
//! tracing subscriber, one connection to the test database per `test_state()`
//! call, and one set of process-global statics for the whole group. The four
//! flows here were picked because they touch none of those globals themselves
//! (no env overrides, no fixed ports, no `serial`). Test functions still run
//! concurrently within the binary, exactly as they did within each old one.
//!
//! The harness in `common/mod.rs` is a copy of the four identical copies that
//! lived in the separate targets, not a rewrite.
//!
//! `authz_matrix` joined this group in #323: it already imported this group's
//! `common` harness and, like the others, needs only the shared lane DB with no
//! schema reset, env override or process-global state.

mod common;

mod analytics_history_flow;
mod analytics_marts_flow;
mod authz_matrix;
mod change_order_cas_flow;
mod conditional_read_flow;
mod connector_actions_flow;
mod connector_write_flow;

// The inbound connector contract (G7/G8/G9). It installs two process-wide test
// doubles (the card transport and the Bot Framework verifier) through their
// traits, which is exactly the seam that keeps it off the network — see the
// module's header.
mod connector_inbound_flow;
mod connector_install_flow;
mod fx_flow;
mod scorecards_flow;
mod tax_flow;
mod workspace_bootstrap_flow;
