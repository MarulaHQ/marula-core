---
description: "Write a payroll provider plugin: manifest fields, mapping rules, export methods, API-submission continuations and host-injected credentials."
---

# Write a payroll provider plugin

> **Audience:** developer — you are writing a WebAssembly payroll provider plugin, its manifest and its tests.

Marula's payroll providers are plugins. The ADP, Deel and Gusto providers in `plugins/wasm/` are working examples you can copy:

| Plugin | Handoff | Shows |
|---|---|---|
| `plugins/wasm/adp-payroll` | `file_artifact` | Manifest settings fields, custom identifier and pay-code rules, deterministic CSV generation with a golden fixture |
| `plugins/wasm/deel-payroll` | `api_submission` | Declared egress hosts, host-injected bearer credential, continuation replies for batched API work, and compensation on rejection |
| `plugins/wasm/gusto-payroll` | `file_artifact` | The smallest file-only provider, with a fixed declared pay-type set |

The core invokes every provider through the plugin host described in [Write and build a plugin](write-a-plugin.md). That walkthrough covers the WASM ABI, exports and general manifest syntax. This page covers the payroll provider surface on top of it.

## 1. Declare the provider in the manifest

A payroll provider lives in `surface_profile.payroll_providers` under the `payroll.providers` capability. The declaration is data the core validates and renders on the plugin consent screen. It grants no authority by itself.

```json
{
  "name": "Example Payroll",
  "version": "1.0.0",
  "interface_version": 1,
  "description": "Exports approved time to Example Payroll.",
  "artifact_kind": "wasm",
  "capabilities": ["payroll.providers"],
  "connector_profile": {
    "outbound_scopes": {
      "example_production": ["https://api.example.com/v1"],
      "example_sandbox": ["https://sandbox.example.com/v1"]
    }
  },
  "surface_profile": {
    "payroll_providers": [
      {
        "id": "example",
        "display_name": "Example Payroll",
        "description": "Submits approved time as approved shifts.",
        "setup_guidance": "Enter your API token and map workers and pay codes.",
        "worker_identifier_label": "Example worker ID",
        "worker_identifier_hint": "The worker ID from Example Payroll.",
        "pay_code_hint": "Map each Marula pay code to an Example shift type.",
        "handoff_mode": "api_submission",
        "supports_connection_test": true,
        "supports_mapping_validation": true,
        "supports_status_reconciliation": true,
        "supports_worker_refresh": false,
        "secret_fields": ["api_token"],
        "credential_bindings": [
          {
            "field": "api_token",
            "header_name": "authorization",
            "prefix": "Bearer ",
            "profiles": ["example_production", "example_sandbox"],
            "value_format": "token"
          }
        ],
        "pay_types": [
          { "code": "REGULAR", "label": "Regular", "column": "Regular hours" }
        ],
        "worker_identifier_format": "slug",
        "worker_identifier_max_len": 128
      }
    ]
  }
}
```

The declaration fields:

- `id` is the provider key stored on connections. `generic_csv` and `stub_api` are reserved for Core built-ins. `adp`, `deel` and `gusto` are reserved for the bundled Core plugins. A tenant-published plugin cannot claim them.
- `handoff_mode` is `file_artifact` or `api_submission`. A file provider returns deterministic bytes for download. An API provider calls its declared hosts through the plugin host. `adp` is file-only and `deel` submits shifts.
- `pay_types` is the closed list of provider pay codes when the provider has a fixed list. Leave it empty when each account configures its own codes (ADP uses free-text earning codes). Code comparison is exact and case-sensitive, so `REGULAR` and `regular` are different codes.
- `settings_fields` declares non-secret connection setup inputs. Each field has a key, label, hint, required flag, optional default, format (`text`, `alphanumeric` or `digits`), `min_len`, `max_len` and `uppercase`. The shared payroll settings form renders these fields, and the core validates and normalizes them before saving. A provider with no declared fields keeps the legacy permissive settings object.
- `worker_identifier_format` is `text`, `digits`, `alphanumeric` or `slug` (ASCII letters, digits, `-` or `_`). `worker_identifier_max_len` bounds the value. `worker_identifier_safe_prefix` rejects a leading `=`, `+`, `@` or `-` so a spreadsheet formula introducer cannot enter a generated file.
- `pay_code_format`, `pay_code_max_len` and `pay_code_safe_prefix` apply the same rules to free-text pay codes when `pay_types` is empty.
- `secret_fields` names the connection credentials the provider needs. `credential_bindings` maps each field to the HTTP header the parent injects, an optional literal prefix, the egress profiles that receive it and its value format (`token` is printable ASCII without spaces, and `header_value` allows any safe header value). An API-submission provider must declare at least one secret field and a binding for every secret field.

For `api_submission`, every profile named in `credential_bindings` must exist in `connector_profile.outbound_scopes`, and every declared outbound scope must be bound by a credential binding. A host is an exact https host and path prefix, never a wildcard. The model validates this both in the plugin kit and in Core.

## 2. Receive a request and reply

The core sends one JSON request per invocation. The shape is the same for every method:

```json
{
  "method": "generate_artifact",
  "provider": {
    "key": "example",
    "display_name": "Example Payroll",
    "handoff_mode": "api_submission",
    "worker_identifier_format": "slug",
    "pay_types": [{ "code": "REGULAR", "label": "Regular", "column": "Regular hours" }]
  },
  "context": {
    "connection_id": "00000000-0000-0000-0000-000000000001",
    "base_url": "https://sandbox.example.com/v1",
    "settings": {},
    "credential_fields": ["api_token"],
    "dev_tools": false
  },
  "workers": [{ "user_id": "...", "provider_worker_id": "w-1", "display_name": "Ada Lovelace" }],
  "pay_codes": [{ "source_key": "remote", "provider_pay_code": "REGULAR" }],
  "dataset": {
    "period_from": "2026-03-01",
    "period_to": "2026-03-07",
    "timezone": "America/New_York",
    "total_minutes": 450,
    "worker_pay_code_totals": [{ "user_id": "...", "pay_code_key": "remote", "minutes": 450 }],
    "worker_pay_code_date_totals": [
      { "user_id": "...", "pay_code_key": "remote", "work_date": "2026-03-02", "minutes": 450 }
    ]
  }
}
```

`context.credential_fields` lists the names of credentials configured on the connection. It never carries a value. Guests must not invent a `credentials` object and must not read secrets from the request. `worker_pay_code_totals` carries period totals per worker and pay code. `worker_pay_code_date_totals` carries the same totals split by local work date. Both are aggregated, and raw entries, notes, timestamps, ticket references and emails are never sent.

The methods:

| Method | Extra request fields | Required reply fields on success |
|---|---|---|
| `test_connection` | none | `detail` (string), `account` (string or null) |
| `validate_mappings` | `workers`, `pay_codes` | `issues` (array of strings) |
| `generate_artifact` | `workers`, `pay_codes`, `dataset` | `filename`, `content_type`, `content`, `content_bytes` |
| `submit` | `workers`, `pay_codes`, `dataset`, `idempotency_key` | `provider_reference`, `status`, optional `detail` |
| `fetch_status` | `provider_reference` | `provider_reference`, `state`, optional `detail` |

Every reply is either `{"ok":true,...}` or `{"ok":false,"error":{"code":"...","detail":"..."}}`. Error codes are the shared payroll taxonomy: `configuration_error`, `auth_failed`, `validation_rejected`, `provider_rejected`, `rate_limited` (with optional `retry_after_secs`), `provider_unavailable` and `network_failed`. The core stores the code and bounded detail on the run. Vendor detail is bounded and never includes credentials.

The request and reply sizes each have a 1 MiB cap from the ABI. Refuse an oversized output explicitly instead of truncating. The core also refuses an oversized reply or input.

## 3. Keep each invocation bounded

One invocation has a host-call limit and a transport budget. Payroll provider invocations receive a larger wall clock and a total outbound transport budget, but an unbounded loop still fails. For API providers, process a bounded batch and return a continuation:

```json
{ "ok": true, "continue": true, "cursor": { "next": 16, "accepted": ["shift-1", "shift-2"] } }
```

The core invokes the same method again with `cursor` copied from the reply, until a final reply has no `continue` field or returns `ok:false`. The Deel example uses this for contract validation, status reads and submissions, plus cleanup after a rejected batch. Keep each invocation under 64 host calls by batching HTTP requests, for example 16 items per invocation for create/validate calls and more for simple reads or deletes. The core caps the number of continuation steps per method. A plugin that never finishes fails with a typed `provider_unavailable` result instead of looping forever.

A continuation reply is only valid with `ok:true` and a non-null `cursor`. The cursor is JSON chosen by the plugin and bounded by the same input and output caps. The core does not inspect its contents.

## 4. Credentials and outbound requests stay in the host

An API-submission provider never receives its connection credential. Instead:

1. The connection stores the sealed credential under the field name declared in `secret_fields`.
2. The parent builds the `Authorization` header (or the declared `header_name` and `prefix`) from the credential and injects it on `http_request` calls for the profiles named in `credential_bindings`.
3. The guest calls `host::http_request(profile, &request_json)` with the egress profile matching the connection's validated base URL. It sends only its own headers, such as `X-Beta`, `Idempotency-Key` and `Content-Type`. It must not set the injected header.
4. The host screens the URL against the manifest's `outbound_scopes`, pins the public address, refuses redirects and private addresses, caps the response, injects the credential header and strips or redacts credential echoes from the response headers and body before the guest or an error detail can see them.

A missing or invalid credential is a `configuration_error`. A request for an undeclared host or profile is refused before any socket. The `payroll.providers` grant authorizes this provider egress only when the invocation's surface is `payroll_provider`, and the manifest's exact hosts remain the allowlist. Do not add an `Authorization` header or rely on `credentials` in the request.

For file-only providers, declare no secret fields, no credential bindings and no outbound scopes. The guest runs locally and generates deterministic bytes.

## 5. Test, build and ship

Test the guest crate without a network by injecting a scripted transport into your request-handling code. The Deel example does this with a mock transport and covers success and pending approval, a conflict case, partial failure compensation and status reconciliation. Test deterministic file output against a golden fixture and pin its SHA-256.

```sh
cargo test --manifest-path plugins/wasm/adp-payroll/Cargo.toml
cargo build --manifest-path plugins/wasm/adp-payroll/Cargo.toml \
  --target wasm32-unknown-unknown --release --target-dir plugins/wasm/target
cp plugins/wasm/target/wasm32-unknown-unknown/release/adp_payroll.wasm \
  plugins/wasm/adp-payroll/plugin.wasm
node packages/plugin-kit/bin/build.mjs plugins/wasm/adp-payroll
```

A bundled Core plugin is compiled into Core with its manifest and a pinned SHA-256 of its module bytes. Core admits the bytes to the workspace artifact store, creates the catalog entry and version, enables the install with the `payroll.providers` grant and syncs the surface row on the first connection for that provider. No marketplace install step is required. Disabling or revoking the install in Settings → Plugins is respected.

An outside plugin is packaged as a zip, signed if you publish it, and installed through the consent flow. The same manifest validation, module ABI checks, capability grant and host limits apply.

## Boundary

Every payroll plugin exports approved time only. It does not calculate pay, tax withholding or deductions, make direct deposits, or file payroll returns. Keep raw time entries, notes, emails, ticket references and credentials out of requests, logs, error details and artifacts.
