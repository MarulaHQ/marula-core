# adp-payroll

Bundled Core example payroll provider plugin for ADP Workforce Now Paydata
Import. It is built with `marula-pdk`, uses `serde_json` in `no_std` mode, and
is validated by `@marula-core/plugin-kit`. It ports the native ADP adapter
behaviour so the plugin form is the reference for how payroll plugins are
written.

## Surface

The manifest declares `payroll.providers` and one
`surface_profile.payroll_providers` entry: `id: adp`, display name
`ADP Workforce Now (Paydata file)`, handoff `file_artifact`, connection test
and mapping validation enabled. Status reconciliation, worker refresh, secret
fields and pay types are empty. `submit` and `fetch_status` return a typed
`configuration_error` explaining the file-only handoff.

Methods accepted by the guest:

| Method | Result |
| --- | --- |
| `test_connection` | Validates settings locally and returns `{"ok":true,"detail":...,"account":null}` or `configuration_error`. |
| `validate_mappings` | Returns `{"ok":true,"issues":[...]}` with settings, worker and pay-code issues, capped at 100 plus a summary issue. |
| `generate_artifact` | Returns `{"ok":true,"filename":"PR<COMPANY>EPI.csv","content_type":"text/csv; charset=utf-8","content":"...","content_bytes":N,"worker_rows":N}`. `worker_rows` is the number of CSV data rows emitted. |
| `submit`, `fetch_status` | `configuration_error` with the file-only explanation. |

Unknown methods and malformed JSON return `configuration_error`.

## Settings and mappings

`settings_fields` in the manifest, in order:

| Key | Label | Rules |
| --- | --- | --- |
| `company_code` | Company code | Required, 3 ASCII letters or digits, trimmed, uppercased. |
| `batch_id` | Batch ID | Optional, 1-6 ASCII letters or digits. Empty uses the pay-period end date as `YYMMDD`. |
| `pay_number` | Pay number | Optional, 1-2 ASCII digits, default `1`. |

Workers map to the ADP File # (associate file number): 1-32 ASCII letters,
digits, `-` or `_`, trimmed, leading zeros kept. Pay codes map to ADP earning
or hours codes: 1-20 ASCII letters, digits, `-` or `_`, trimmed and uppercased
when rendered. Both identifiers reject leading `=`, `+`, `@` or `-`, commas and
control characters. A pay code must not match a paydata structural column name
(header names plus `TEMP RATE`, case-insensitive). Duplicate File # values and
invalid mappings are reported as issues. At most 100 issues are listed, then a
summary issue records the remainder.

## Deterministic CSV contract

Fixed 10-column header:

```csv
Co Code,Batch ID,File #,Pay#,Regular Hours,O/T Hours,Hours 3 Code,Hours 3 Amount,Hours 4 Code,Hours 4 Amount
```

Rows are grouped by ADP File # (byte order) and uppercase earning code. `R`
fills Regular Hours and `O` fills O/T Hours on the worker's first row. Other
positive codes are sorted and packed two per row in the Hours 3 and Hours 4
columns. Continuation rows repeat Co Code, Batch ID, File # and Pay# and leave
Regular and O/T hours blank. Zero or absent values are blank cells, never zero.
Whole minutes convert to decimal hours with integer half-up rounding,
`hundredths = (minutes * 100 + 30) / 60`, formatted to two decimals. Output is
UTF-8 without BOM, LF line endings, ending with a newline, and each cell passes
through the spreadsheet-safe CSV cell writer (formula introducer prefix, then
RFC 4180 quoting).

Limits: 5,000 data rows and 1,000,000 CSV bytes. A complete JSON reply above the
1 MiB (1,048,576-byte) ABI cap is refused with `validation_rejected`. Nothing is
truncated.

The golden fixture is `tests/golden/adp-paydata.csv` with SHA-256
`325dac08e901f861faea325ce4043a6fdcfffe07a4a42d5a586c069d3d29c0f7`.

## Host request and reply

The host bridge sends a JSON object:

```json
{
  "method": "generate_artifact",
  "provider": {
    "key": "adp",
    "display_name": "ADP Workforce Now (Paydata file)",
    "handoff_mode": "file_artifact",
    "worker_identifier_format": "slug",
    "pay_types": []
  },
  "context": {
    "connection_id": "00000000-0000-0000-0000-000000000001",
    "base_url": null,
    "settings": {"company_code": "AB1"},
    "credential_fields": [],
    "dev_tools": false
  },
  "workers": [{"user_id": "...", "provider_worker_id": "000104"}],
  "pay_codes": [{"source_key": "r", "provider_pay_code": "R"}],
  "dataset": {
    "period_from": "2026-03-01",
    "period_to": "2026-03-07",
    "timezone": "UTC",
    "total_minutes": 60,
    "worker_pay_code_totals": [
      {"user_id": "...", "pay_code_key": "r", "minutes": 60}
    ]
  }
}
```

`test_connection` needs only `method` and `context`. `validate_mappings` adds
`workers` and `pay_codes`. `generate_artifact` adds all three. It ignores
`worker_pay_code_date_totals`. `context.credential_fields` names configured
credential fields and carries no values. Any non-empty `credential_fields` or
`credentials` object is refused with `configuration_error`.

Replies are `{"ok": true, ...}` or
`{"ok": false, "error": {"code": "...", "detail": "..."}}` using the
`ProviderError` wire codes (`configuration_error`, `validation_rejected`).

## Reproducible build

```sh
cargo test --manifest-path plugins/wasm/adp-payroll/Cargo.toml
cargo build --manifest-path plugins/wasm/adp-payroll/Cargo.toml \
  --target wasm32-unknown-unknown --release --target-dir plugins/wasm/target
cp plugins/wasm/target/wasm32-unknown-unknown/release/adp_payroll.wasm \
  plugins/wasm/adp-payroll/plugin.wasm
node packages/plugin-kit/bin/build.mjs plugins/wasm/adp-payroll
```

`plugin.wasm` is committed with the crate. Rebuild it when `src/lib.rs`
changes.

## Boundary

Marula exports approved time only. This plugin does not calculate pay, rates,
deductions, taxes or net pay. It stores no ADP credential, makes no network
call, and does not submit payroll. The admin downloads the CSV and imports it
in Workforce Now. That import result is the record of acceptance.
