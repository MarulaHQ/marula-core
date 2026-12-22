//! One test binary for the database-backed flows that need no special state
//! (#323, state class `db`).
//!
//! Cargo treats `tests/runtime_flows/main.rs` as a single target named
//! `runtime_flows`. The six modules moved here share the ordinary test
//! contract: `MARULA_TEST_DATABASE_URL` or `DATABASE_URL`, migrations per
//! `test_state`, no schema reset, no env override, no process-global gate or
//! counter, and dynamic `127.0.0.1:0` listeners when a flow needs a socket.
//! Each module keeps its own private harness, which Rust namespaces per module,
//! so fixture setup and assertions are unchanged.
//!
//! - `calendar_sync_flow`, `ci_feeder_gate`, `client_ip_flow`, `edge_flow`,
//!   `kb_rich_flow`, `oidc_flow`.
//!
//! No test was renamed, so `cargo test --test runtime_flows [filter]` selects
//! the same functions as the former targets.

mod calendar_sync_flow;
mod ci_feeder_gate;
mod client_ip_flow;
mod edge_flow;
mod kb_rich_flow;
mod oidc_flow;
