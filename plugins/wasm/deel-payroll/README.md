# deel-payroll

Bundled Core payroll provider plugin for Deel, built with `marula-pdk` and
validated by `@marula-core/plugin-kit`. It is the reference example for an
API-submitting payroll provider and is behavior-equivalent to the former native
Deel adapter.

## Surface

One Deel surface (`id: deel`, `handoff_mode: api_submission`) under the
`payroll.providers` capability. It maps Marula workers to Deel contract IDs and
Marula pay codes to the five Deel shift types (`REGULAR`, `OVERTIME`, `ON_CALL`,
`KEEP_IN_TOUCH`, `DAY_TRACKING`), then supports `test_connection`,
`validate_mappings`, `generate_artifact`, `submit` and `fetch_status`.

`worker_identifier_format` is `slug` with a 128-character cap. `secret_fields`
is `["api_token"]`; `settings_fields` stays empty so existing permissive
settings such as `fixture_mode` remain accepted.

## Credential and egress boundary

The API token never enters the guest. The manifest declares two egress profiles
and binds `api_token` to `authorization` with the `Bearer ` prefix for both:

- `deel_production` — `https://api.letsdeel.com/rest`
- `deel_sandbox` — `https://api-staging.letsdeel.com/rest`

The guest learns only the credential field name from
`context.credential_fields`. A missing `api_token` is a configuration error
before any network call. Every `http_request` names the profile that matches the
validated `base_url`: blank means production, and any other URL must normalize
to one of the two exact hosts. The parent injects `Authorization`, redacts
echoed secrets from responses and enforces the outbound allowlist. The guest
sends only `X-Beta: true`, an `Idempotency-Key` when required and
`Content-Type: application/json` when it has a body. It never sets an
`Authorization` header, never reads token values and never logs or returns
credentials.

## Continuation protocol and batching

Each invocation makes a bounded number of host calls. When work remains the
guest replies `{"ok":true,"continue":true,"cursor":...}` and the host calls it
again with the same request plus that cursor:

- `validate_mappings` runs local validation first and makes no HTTP calls on
  local issues. It then fetches up to 16 contracts per invocation, with the
  cursor carrying the next index and issue-collector state.
- `fetch_status` fetches up to 16 shifts per invocation. Its cursor carries the
  next index and the accumulated counts and shift identifiers.
- `submit` processes up to 16 shifts per invocation (worst case POST + PATCH +
  GET = 48 calls). A definitive failure with accepted shifts continues into a
  compensation phase that deletes accepted shifts in reverse, up to 60 `DELETE`s
  per invocation. An uncertain failure keeps accepted shifts and returns the
  final error immediately.
- `generate_artifact` completes in one invocation with no network call or
  credential requirement.

## Request-plan artifact

`generate_artifact` validates the ISO period and groups
`worker_pay_code_date_totals` by contract, work date and shift type. Output is
compact JSON with a trailing newline:
`{"provider":"deel","api_version":"2026-01-01","period":{...},"requests":[{"data":{...}}]}\n`.
Whole minutes round half-up to hundredths of an hour with integer arithmetic.
The output is capped at 1,000,000 bytes and the full ABI reply at 1,048,576
bytes. Oversized output is refused with `validation_rejected` and is never
truncated.

The golden fixture in `tests/golden/deel-payroll.json` matches the generator
byte for byte (SHA-256
`012d37821a9801fe6223cf00bd264c31b1116faad0b1ea759bf49be010e09a6d`).

## Dev stub gate

When `context.dev_tools` is true and `context.settings.fixture_mode` is
`succeed`, the guest routes Deel calls through a deterministic in-guest stub
covering contracts, shift creation, approval reads and deletion. In production
`dev_tools` is false, so `fixture_mode` can never fake a response and all calls
go through the host bridge.

## Build

```sh
cargo test --manifest-path plugins/wasm/deel-payroll/Cargo.toml
cargo build --manifest-path plugins/wasm/deel-payroll/Cargo.toml \
  --target wasm32-unknown-unknown --release --target-dir plugins/wasm/target
cp plugins/wasm/target/wasm32-unknown-unknown/release/deel_payroll.wasm \
  plugins/wasm/deel-payroll/plugin.wasm
node packages/plugin-kit/bin/build.mjs plugins/wasm/deel-payroll
```

## Payroll boundary

Marula exports approved time only. The plugin does not run Deel payroll,
calculate pay or taxes, create timesheets, projects, breaks or time off, or
touch payroll payments or invoice adjustments.
