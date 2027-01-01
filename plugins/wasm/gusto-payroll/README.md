# gusto-payroll

First-party payroll provider plugin (issue #486), built with
`marula-pdk` and validated by `@marula-core/plugin-kit`.

## Surface

One Gusto surface: the documented **Gusto Smart Import** payroll-hours CSV
(`file_artifact`). The manifest declares the `payroll.providers` capability and
one `surface_profile.payroll_providers` entry (`id: gusto`) with setup guidance,
alphanumeric Gusto employee ids / worker codes (numeric ids also work) and the
six Gusto hour columns.

The plugin is file-only: `test_connection`, `validate_mappings` and
`generate_artifact` work without credentials or network access; `submit` and
`fetch_status` return a typed `configuration_error`.

## Deterministic CSV

Header (fixed order, always all six pay columns):

```csv
Last Name,First Name,Gusto Employee ID,Regular Hours,Overtime Hours,Double Overtime Hours,Vacation Hours,Sick Hours,Holiday Hours
```

Rules: UTF-8 no BOM, LF endings, RFC 4180 quoting, trailing newline, rows
sorted by `(provider_worker_id, user_id)`, one row per mapped worker with
positive approved minutes, blank cells for zero hours (Gusto zeros override;
blanks have no effect), whole minutes rounded half-up to 0.01 hour via
`hundredths = (minutes * 100 + 30) / 60`. The golden fixture lives at
`tests/golden/gusto-smart-import.csv`
(SHA-256 `27eb621d7b6ba3419abb8476a44a09ae4b3fe32ff0ba2ad8d3724f746b811b22`).

A serialized reply above the 1 MiB (1,048,576-byte) host ABI cap is refused with
`validation_rejected` rather than truncated, including growth from JSON escaping.

## Reproducible build

```sh
cargo test --lib --manifest-path plugins/wasm/gusto-payroll/Cargo.toml
cargo build --manifest-path plugins/wasm/gusto-payroll/Cargo.toml \
  --target wasm32-unknown-unknown --release --target-dir plugins/wasm/target
cp plugins/wasm/target/wasm32-unknown-unknown/release/gusto_payroll.wasm \
  plugins/wasm/gusto-payroll/plugin.wasm
node packages/plugin-kit/bin/build.mjs plugins/wasm/gusto-payroll
```

`plugin.wasm` is committed and pinned by SHA-256 in
`crates/core-api/src/routes/payroll_plugin.rs` (`BUNDLED_GUSTO_MODULE_SHA256`).
Rebuild the module and update the pin together; the core unit test fails if the
bytes and pin disagree.

## Host request/reply

The bridge sends JSON with `method`, `provider` (key, pay types, handoff mode),
`context` (connection id, settings, base URL, optional declared credentials —
empty for Gusto), and per-method `workers`, `pay_codes`, `dataset`
(`period_from`, `period_to`, `timezone`, `total_minutes`,
`worker_pay_code_totals`) or `idempotency_key`. Replies are
`{"ok": true, ...}` or `{"ok": false, "error": {"code", "detail"}}` using the
#526 `ProviderError` codes.

## Payroll boundary

Marula exports approved time only. This plugin does not run Gusto payroll,
calculate taxes or withholdings, make direct deposits, or file returns.
