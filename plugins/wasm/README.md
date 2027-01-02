# wasm

First-party WASM plugins, built on `packages/plugin-kit` and installed through
the same signed lifecycle as every connector (ADR 0009). The guest ABI they
implement is ADR 0023's: a core WASM module with no WASI, three exports
(`marula_alloc`, `marula_entry`, `marula_free`) and one import namespace,
`marula`. It is not Extism — a component-model runtime cannot carry this
contract, and the ADR records why.

Every plugin here is written with `marula-pdk` (`packages/plugin-kit/pdk/rust`):

```rust
#![no_std]
extern crate alloc;

use alloc::{format, vec::Vec};
use marula_pdk::host;

fn handle(input: &[u8]) -> Vec<u8> { /* … */ }

marula_pdk::plugin!(handle);
```

The macro supplies the three exports, the panic handler (a trap, so a panic
burns no fuel) and the allocator; `host::*` supplies typed wrappers for the nine
host functions, each returning `Result<_, Refusal>` with the same reason strings
the audit row carries.

## Reference plugins (Wave 34 lane 4, §4.6)

Three real plugins prove the full chain — manifest declares a
`surface_profile` → consent renders the declarations → capability grant
(`ui.widgets` / `automation.actions` / `fields.validate`) registers the
entries → the core renders / executes them through its own components:

| Plugin | Contributes | Capability | Host calls |
| --- | --- | --- | --- |
| `escalation-widget/` | a read-only list widget on the ticket pane | `ui.widgets` | `log`, `now` |
| `triage-note-action/` | a typed automation action kind (internal-comment effect) | `automation.actions` | `log` |
| `asset-tag-validator/` | a JSON-Schema validator for custom fields | `fields.validate` | `log` |
| `gusto-payroll/` | the bundled Gusto Smart Import payroll-hours CSV provider | `payroll.providers` | none (pure JSON request/reply) |
| `adp-payroll/` | the bundled ADP Workforce Now paydata CSV provider, with manifest settings fields | `payroll.providers` | none (file artifact generated locally) |
| `deel-payroll/` | the bundled Deel Time Tracking Shifts provider, with host-injected credential egress | `payroll.providers` | `http_request` (declared egress profiles), JSON continuations |

The small UI plugins stay on `log` and `now` on purpose. The payroll plugins
show the two provider shapes: a local file artifact with declarative settings,
and an API provider whose `http_request` calls use allowlisted egress profiles,
host-injected connection credentials and bounded continuation batches. See
[Write a payroll provider plugin](../../docs/site/how-to/write-a-payroll-plugin.md).

## Build

```sh
# 1. Build the WASM artifact (detached crate; wasm32-unknown-unknown target,
#    its own target dir so the shared cargo cache stays clean).
cargo build --manifest-path plugins/wasm/escalation-widget/Cargo.toml \
  --target wasm32-unknown-unknown --release --target-dir plugins/wasm/target
cp plugins/wasm/target/wasm32-unknown-unknown/release/escalation_widget.wasm \
  plugins/wasm/escalation-widget/plugin.wasm

# 2. Validate the manifest and the module's ABI surface, then bundle.
node packages/plugin-kit/bin/build.mjs plugins/wasm/escalation-widget
```

The bundled payroll providers use the same two steps with
`plugins/wasm/gusto-payroll`, `plugins/wasm/adp-payroll` and
`plugins/wasm/deel-payroll` (each built `plugin.wasm` is committed and pinned
in core-api; see each provider's README).

The kit validates the manifest against the SAME closed vocabularies the plugin
host enforces at ingest (capabilities, widget slots/kinds, action effects,
JSON-Schema subsets, egress scopes), refuses a module that imports anything but
`marula.*` or lacks a `marula_*` export, and prints the bundle's sha256 digest —
the value an operator pins in a registry entry.

## Install

Settings → Plugins → import (zip upload or registry entry). The staged review
shows the surface declarations verbatim; grant the named capability to register
the entries. Entries exist only while the install is enabled and the grant
stands.
