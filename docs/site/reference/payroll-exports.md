---
description: "Payroll export reference: dataset fields, period boundary and timezone rules, statuses, mapping rules, provider adapter contract, and security posture."
---

# Payroll export reference

> **Boundary:** Marula exports **approved time**. It does not run payroll, calculate withholding or taxes, make direct deposits, or file payroll returns.

This page defines the dataset, period rules, statuses, mapping rules, provider adapter contract and security posture behind **Settings → Payroll**. For the task walkthrough, see [How to export approved time to payroll](../how-to/admin-payroll-exports.md).

## Approved-time dataset

The dataset is assembled by `core-payroll`, a pure crate with no database or network access, so every adapter and the built-in file provider produce the same numbers. Every amount is a whole number of minutes. No floating point appears in the dataset.

### Inclusion rule

- Only entries with `approval_status = 'approved'` are exported.
- Entries whose `started_at` falls in the half-open period `[start, end)` are included **whole**, even if the entry ends after the period boundary. Entries are never split across periods.
- Draft, submitted and rejected entries that fall in the period are excluded and counted in `excluded_counts` by status, with both entry count and minutes.
- Entries outside the period are ignored and are not counted as excluded.

### Entry fields

| Field | Meaning |
|---|---|
| `entry_id` | The Marula time entry id. |
| `worker_id` | The Marula user id of the person who logged the time. |
| `display_name`, `email` | The worker's profile name and address at export time. |
| `employee_status` | `employee`, `contractor` or `unknown`, the foundation records `unknown` until worker-type data is available. |
| `started_at`, `ended_at` | UTC instants of the entry. |
| `minutes` | Whole minutes, integer. |
| `billable` | Whether the entry is billable. |
| `work_type` | The Marula work category slug, when present. |
| `time_category_slug`, `time_category_label` | The matched category facts, when present. |
| `pay_code_key` | The mapping key the entry resolves to (see below). |
| `notes`, `reference` | Entry notes and the ticket number reference when present. |
| `work_date` | The local calendar date of `started_at` in the period timezone. |

### `pay_code_key` resolution

1. A non-empty `work_type` is the key.
2. Otherwise an unbillable entry resolves to `non_billable`.
3. Otherwise it resolves to `unclassified`.

`leave` is an offered standard key the mapping surface lists beside your time categories. It is used when work type/time category `leave` is logged. Standard keys are ordinary mapping keys: Marula never substitutes a default pay code for a missing mapping.

### Totals

The dataset carries `total_minutes` and `total_entries`, `worker_totals` (per worker minutes and entry count) and `pay_code_totals` (per key minutes and entry count), all computed deterministically over the sorted entries.

## Period boundary and timezone

A pay period is `period_from` and `period_to` inclusive **local dates** in an explicit IANA timezone. The timezone defaults to the organization's `general.default_timezone` setting and can be overridden per preview/export.

- Boundaries are half-open: `[period_from 00:00 local, (period_to + 1 day) 00:00 local)`, converted to UTC instants.
- DST inside the period never shifts a boundary because boundaries are local midnights resolved through the timezone.
- A local midnight that falls in a spring-forward gap resolves to the first valid local instant on that date. A fall-back ambiguity resolves to the earlier instant (the same rule as scheduling cadence).
- Tests cover spring-forward and fall-back boundaries in `America/New_York`, the midnight-gap case in `America/Santiago`, and entries at each edge.

## Mapping rules

Mappings belong to one connection, per organization.

- **Worker mapping**: Marula user → provider worker/employee/contractor id, with optional provider display name and status.
- **Pay-code mapping**: Marula work type/time category or standard key → provider pay code or pay item, with an optional label.

Rules:

- A mapping is validated when saved (non-empty bounded provider id/code, the worker must belong to the workspace including inactive members, the declared worker-id format, provider-specific shapes such as an ADP file number or Deel contract ID, and the provider's allowed pay types) and at export time (provider-side validation). Gusto refuses two workers mapped to the same Gusto employee ID, Deel refuses duplicate Deel contract IDs, and ADP refuses duplicate File # values, holding the run with an itemised refusal naming both mappings.
- An unmapped worker or pay code **holds** the export with a typed, itemised refusal naming every affected person, entry id and minutes. No default substitution and no silent drop occurs.
- The mapping surface offers standard keys, live time categories, and historical keys from approved entries, including retired category slugs and uncatalogued work types, so every key in a refusal can be mapped.
- Every mapping change bumps the connection's `mapping_version`. Each export run snapshots the mapping set and version it used. Changing or deleting a mapping never rewrites past runs.

## Export statuses

| Status | Meaning | Available actions |
|---|---|---|
| `draft` | Reserved for an unfinished run, not produced by the current surface. | None. |
| `ready` | Dataset and deterministic artifact generated, mappings complete, nothing sent. | **File**: Download. **API**: Submit to provider. |
| `submitted` | An API attempt is in flight, awaiting reconciliation, or has unknown acceptance (timeout, dropped connection or provider unavailable) with the typed error recorded. | Submit again to resend the same run under the same provider key, reconcile (never double-submits a succeeded run). |
| `succeeded` | The provider accepted the submission and returned a reference. | Download payload. Submitting again is a no-op. |
| `held` | Nothing was sent and a person has a mapping or correction decision. Unmapped workers or pay codes carry the itemised refusal, provider-side mapping issues are in `error_detail`. | Review mappings, Re-check mappings (new run). |
| `failed` | The provider definitively rejected the attempt. Carries a typed `error_code` and optional vendor words in `error_detail`. | Create a new run (retry). |

## Error taxonomy

Adapters map every failure onto one shared vocabulary so the run stores a stable `error_code`:

| Code | Retryable without a change | Meaning |
|---|---|---|
| `auth_failed` | No | Credential missing, rejected or expired. |
| `configuration_error` | No | Unusable connection configuration (bad base URL, missing secret field). |
| `validation_rejected` | No | Provider refused the payload as invalid. |
| `provider_rejected` | No | Provider understood and rejected the submission. |
| `rate_limited` | Yes | Rate limited. Retry after the window. |
| `provider_unavailable` | Yes | Provider reachable but unavailable, acceptance is unknown, so the run stays `submitted`. |
| `network_failed` | Yes | DNS, connect, TLS or timeout failure, acceptance is unknown, so the run stays `submitted`. |

The adapter contract defines constants for a 10-second connect timeout, a 30-second request timeout, up to 3 submit attempts and bounded exponential backoff. The foundation makes one submit attempt per explicit action. A run whose acceptance is unknown stays `submitted` and is resent under the same run id, a definitive failure is retried as a new run. The provider idempotency key is the run id. An in-flight submission attempt holds a five-minute lease. Resuming an attempt whose lease expired without a recorded outcome keeps the run `submitted` only until the resend resolves acceptance: a successful resend moves the run to `succeeded`, while an unresolved resend leaves it `submitted` and blocks retry as a new run.

## Provider connection contract

A connection stores a `provider_key`, label, optional `base_url`, non-secret `settings` JSON object, and a sealed credential document. Supported providers in the foundation:

- **`generic_csv`** (built in): file-artifact handoff. No credentials required. Produces the deterministic generic CSV.
- **`stub_api`** (development and test stacks only): deterministic API-submission provider that proves idempotent submit, status and retry without any network call.
- **`gusto`** (bundled Core plugin, `plugins/wasm/gusto-payroll`): file-artifact handoff producing the Gusto Smart Import payroll-hours CSV. No credentials required. See [Export approved time to Gusto](../how-to/admin-gusto-payroll-export.md) for the field mapping, deterministic rules, sample bytes and import steps, including the Gusto limitations.
- **`adp`** (bundled Core plugin, `plugins/wasm/adp-payroll`): file-artifact handoff producing the ADP Workforce Now paydata import CSV. No credentials are stored. Non-secret settings declare `company_code` (required, three ASCII characters), `batch_id` (optional, up to six characters, defaults to the period end as `YYMMDD`) and `pay_number` (optional one or two digits, default `1`). See [Export approved time to ADP Workforce Now](../how-to/admin-adp-payroll-export.md) for the exact columns, field mapping, repeated-row rule for additional hour codes and import steps.
- **`deel`** (bundled Core plugin, `plugins/wasm/deel-payroll`): API-submission handoff for approved shifts through Deel's Time Tracking Shifts API (beta, `X-Beta: true`) using an organization bearer token stored as the sealed `api_token` credential. The optional base URL is restricted to the production or sandbox Deel REST host. See [Export approved time to Deel](../how-to/admin-deel-payroll-export.md) for contract and shift-type mapping, idempotent submission with partial-failure compensation, plus reconciliation and sandbox verification.

ADP and Deel are worked examples of the two payroll plugin shapes: `adp-payroll` is a file-only plugin with manifest settings fields and custom identifier rules, and `deel-payroll` is an API-submission plugin with declared egress profiles, host-injected credentials and continuation replies for batched work.

Providers declare non-secret setup fields in the catalogue (`settings_fields`). When a provider declares fields, create and update validate required values, allowed keys, value shape and length bounds, reject control characters and commas, and store the normalized values. Providers without declared fields keep their existing settings map. Secrets never belong in `settings`, they remain sealed credential fields.

### ADP Workforce Now paydata file

The bundled `adp-payroll` plugin is file-only. `submit` and `fetch_status` refuse with a configuration error because there is no provider API call in this surface, the operator downloads the artifact and imports it in Workforce Now. Its manifest declares the three settings fields and the slug identifier and pay-code constraints, so the core validates saved values before the guest runs.

The CSV has fixed columns in this order: `Co Code`, `Batch ID`, `File #`, `Pay#`, `Regular Hours`, `O/T Hours`, `Hours 3 Code`, `Hours 3 Amount`, `Hours 4 Code`, `Hours 4 Amount`. It uses UTF-8 without a byte-order mark, LF line endings, RFC 4180 quoting through the shared CSV cell writer, and a trailing newline.

Rows group approved minutes by ADP File # and earning code. `R` maps to `Regular Hours` and `O` maps to `O/T Hours`. Other codes fill the `Hours 3` and `Hours 4` pairs in sorted order, and a worker with more than two other codes gets additional rows for the same File # in deterministic code order. Unused cells stay blank rather than `0`. The filename is `PR{company_code}EPI.csv`, and the run records its SHA-256 as `content_hash`. A file above 5,000 data rows or 1,000,000 bytes is refused rather than truncated. The run keeps no invented ADP provider reference or acceptance state, the operator confirms the import result in ADP. The golden fixture `plugins/wasm/adp-payroll/tests/golden/adp-paydata.csv` pins the exact output bytes with SHA-256 `325dac08e901f861faea325ce4043a6fdcfffe07a4a42d5a586c069d3d29c0f7`.

### Deel Time Tracking Shifts API

The bundled `deel-payroll` plugin records approved shifts through the beta Time Tracking Shifts API with the `X-Beta: true` header. Requests go only to the documented production or sandbox Deel REST host, require the sealed organization `api_token`, and refuse redirects, private addresses, oversized responses and malformed JSON. The plugin's manifest declares `deel_production` and `deel_sandbox` egress profiles and binds `api_token` to the `authorization` header (`Bearer ` prefix) on both. The token stays in the host and is injected on outbound requests; the guest never receives the credential value.

Each approved-time group becomes one `POST /time-tracking/shifts` request body with `contract_id`, local `date`, shift `type`, `worked_hours`, period `timezone`, `status: APPROVED` and a deterministic description. Per-shift idempotency keys derive from the run id and shift key, so a same-run resend within Deel's 24-hour idempotency retention window reuses the same keys; reconcile before resending after that window. A shift that returns `PENDING` is patched to `APPROVED`, the adapter records success only after an approved response. On a definitive rejection the adapter deletes earlier shifts through the shifts endpoint; an uncertain network or provider failure keeps accepted shifts so a same-run resend can resume the batch with the same keys. A deletion that returns `202` or fails makes the outcome uncertain, so the run stays submitted with the same idempotency keys available for reconciliation rather than being marked failed without a reference. Successful submission stores the ordered Deel shift IDs in `provider_reference`, `fetch_status` maps all approved shifts to succeeded, any pending shift to submitted, a rejected shift to failed and a missing shift to unknown. The golden fixture `plugins/wasm/deel-payroll/tests/golden/deel-payroll.json` pins the exact request-plan bytes with SHA-256 `012d37821a9801fe6223cf00bd264c31b1116faad0b1ea759bf49be010e09a6d`. The plugin processes validation, submission and reconciliation in bounded continuation invocations so a run of up to 1,000 shifts stays inside the per-invocation host call and transport budgets.

### Plugin-provided payroll providers

A plugin can declare a payroll provider under the closed `payroll.providers` capability (which resolves onto `payroll:manage`). Its manifest `surface_profile.payroll_providers` entry is DATA: provider key, display name, description, setup guidance, worker-identifier label/hint/format and length/prefix rules, handoff mode (`file_artifact` or `api_submission`), capability flags, secret field names, credential bindings (field, injected header, prefix, egress profiles, value format), non-secret settings fields and the allowed pay types (code, label and file column). `pay_types` may be empty for an account-specific free-text code provider such as ADP. For `api_submission`, every secret field must have a credential binding, every binding profile must exist in `connector_profile.outbound_scopes`, and every declared outbound scope must be bound. Core built-in keys (`generic_csv`, `stub_api`) and the bundled keys (`adp`, `deel`, `gusto`) are reserved; tenant catalog publish and staged import reject a manifest that tries to claim them. The host derives one `payroll_provider` surface row per declaration when the install is enabled and holds the grant, and consent renders the declarations plus the outbound host allowlist and host-injected credential bindings. A plugin connection stores the originating surface entry key, so if that install loses its grant or another plugin later claims the same key, the connection becomes unavailable instead of resolving to the other plugin. The one-provider-per-workspace unique index keeps the key namespace collision-free while both register.

- **Bundled Core path:** `plugins/wasm/gusto-payroll`, `plugins/wasm/adp-payroll` and `plugins/wasm/deel-payroll` are compiled into Core together with pinned SHA-256 digests of their module bytes. The first connection for one bundled provider in a workspace admits that provider's bytes to the workspace artifact store through `lifecycle::admit_module`, creates the catalog entry and pinned version, creates the install disabled then enables it with the `payroll.providers` grant, syncs the surface row, and writes audit rows (`plugin.catalog_entry_created`, `plugin.installed`, `plugin.install_updated`). No marketplace install step is required. Each bundled install is independent: provisioning ADP does not install Gusto or Deel, and disabling one does not disable another. The bundled manifest is authenticated by the Core release and its digest pin, not a detached publisher signature, so `manifest_authenticated` stays false. An admin who disables or revokes an install is respected and it is never silently re-enabled.
- **Bridge contract:** `PluginPayrollProvider` implements `PayrollProvider` by invoking the plugin host executor in a workspace-bound transaction per invocation. Requests carry only declared provider metadata, non-secret settings, configured credential field names (never values), mapped worker ids and display names, mapped pay codes, aggregated per-worker/per-pay-code totals, per-date totals and the invocation's opaque continuation cursor. Raw entries, notes, timestamps, ticket references and emails are never sent. Export creation reads the dataset and mapping snapshot in a short transaction, invokes provider validation and artifact generation outside any write transaction, then rechecks the connection snapshot, mapping version and pinned plugin revision in the write transaction before inserting the run. A mapping, connection or plugin change during provider validation returns a typed conflict instead of mixing two versions. Plugin refusals and guest faults map onto the foundation `ProviderError` taxonomy with detail preserved.
- **Continuation and limits:** an API-submission provider may return `{"ok":true,"continue":true,"cursor":...}` to process a bounded batch per invocation. The bridge invokes the method again with that cursor until a final reply arrives, capped at 256 invocations per method. Payroll provider invocations receive a 2,000 ms guest wall clock and a 120,000 ms total outbound transport budget; a call still has the ABI's 5,000 ms HTTP timeout and the host caps host calls per invocation at 64. A plugin that asks to continue without a cursor or exceeds the step cap fails with a typed error. All other surfaces keep the default 250 ms guest window and 5,000 ms transport budget.
- **Credentials and egress:** the connection credential stays in the parent process. The manifest's `credential_bindings` name the field, header and literal prefix to inject on each declared egress profile; the parent adds that header after screening the URL and refuses a guest header that tries to set the same name. The response body and headers have literal and JSON-escaped occurrences of the injected secret redacted before the guest sees them, and a response header carrying the credential name is dropped. An install-level plugin credential binding on the same profile is refused rather than sending two credentials. `http_request` for a payroll provider invocation requires the `payroll.providers` grant and an allowlisted profile; every other surface keeps the automation capability gate. A missing or malformed connection credential fails closed as a configuration error. File-only providers declare no credentials and no egress.
- **ABI limits:** request and reply payloads are capped at 1 MiB each by the v1 plugin ABI. The bridge pre-checks the serialized request and returns `validation_rejected` with the byte count when it exceeds the cap, the plugin refuses any serialized reply above the 1 MiB cap (including JSON escaping growth) and the host refuses an oversized reply. Nothing is truncated and no partial file is stored.
- **Audit:** every host invocation writes the standard `plugin.invoke` audit row carrying outcome, capability, invocation id and worker status, never the payload or worker personal data. The row is written in the caller's transaction, so it persists only when that transaction commits. A rolled-back export leaves no invocation row. Continuation invocations each write their own audit row.

The Gusto declaration ships six hour pay types: `regular` (`Regular Hours`), `overtime` (`Overtime Hours`), `double_overtime` (`Double Overtime Hours`), `vacation` (`Vacation Hours`), `sick` (`Sick Hours`) and `holiday` (`Holiday Hours`). Worker ids must be 1–32 ASCII letters or digits (Gusto worker codes such as `5G9934`, or numeric employee ids). The generated file always emits `Last Name, First Name, Gusto Employee ID` plus those columns in declaration order, with blank cells for zero hours, LF line endings, RFC 4180 quoting and half-up whole-minute-to-decimal-hour rounding at 0.01 hour. Its golden fixture SHA-256 is `27eb621d7b6ba3419abb8476a44a09ae4b3fe32ff0ba2ad8d3724f746b811b22`.

### `PayrollProvider` trait

Every adapter implements the same trait (mirroring the `PaymentProvider` seam in `core-billing`):

- provider key and display name
- capability flags: handoff mode (`file_artifact` or `api_submission`), connection test, mapping validation, status reconciliation and worker refresh
- `test_connection` — verify credentials/configuration
- `validate_mappings` — provider-side validation of worker and pay-code mappings
- `generate_artifact` — deterministic bytes plus SHA-256 for the dataset
- `submit` — idempotent on the ledger key (the run id), returning a provider reference
- `fetch_status` — reconcile a prior submission by reference.

Adapters own vendor serialization and HTTP calls, plus mapping details. They never own the dataset, the run ledger or authorization, and they make no live network call in tests.

## Deterministic generic CSV

Columns, fixed order:

`worker_id, worker_name, worker_email, provider_worker_id, employee_status, entry_id, work_date, started_at, ended_at, minutes, billable, work_type, category_slug, category_label, pay_code_key, provider_pay_code, notes, ticket_reference`

The file has LF line endings, RFC 4180 quoting, no generation timestamp, and each row carries the entry's own `started_at` and `ended_at`. Entries are sorted by `(worker_id, started_at, entry_id)`, with a trailing newline. A cell whose first visible character is a spreadsheet formula introducer takes a leading apostrophe, matching the report CSV exports, numbers and ISO dates stay untouched. The same dataset and mappings always produce the same bytes and SHA-256, which is stored as `content_hash` on the run and echoed in the download response header `x-content-sha256`.

## Run ledger and immutability

Each run stores organization, connection, provider key, period dates and timezone, status, run version, retry and previous-run links, immutable dataset and mapping snapshots, `mapping_version`, totals, content hash and artifact filename, provider reference, typed refusal, dataset diff, typed error code and vendor detail verbatim, creator and timestamps.

- A run version is sequential per `(connection, period, timezone)`. Re-exporting creates a new version. Older runs are never rewritten.
- Creating, submitting and retrying ride the instant-first idempotency envelope, so a double click or retry with the same key replays the same result instead of creating duplicates.
- Export creation and submission are explicit staff actions. There is no scheduled auto-submit.

## Security, permissions and tenancy

- **Permissions**: `payroll:read` (`ViewPayrollExports`) opens previews, connections, mappings and history. `payroll:manage` (`ManagePayrollExports`) is required for connection/mapping writes, generating or submitting runs, and downloading artifacts. Owner and Admin presets carry both by default. Custom roles can be granted either. No other shipped preset is widened.
- **API keys**: the closed API-key scope catalogue contains no payroll scope, and the machine path gate does not allow payroll routes. Service accounts can be granted the pair only by an explicit admin delegation from a holder.
- **Credentials**: sealed with the server master key using the existing MRSE1 envelope with AAD bound to `(org_id, connection_id, provider_key)`. Write-only across the API, presence is reported as `secrets_set` names only. They are never logged or returned. A sealed document that cannot be opened fails closed (`secrets_unreadable`, typed 409 on operations that need it). Plugin providers receive only the credential field names; the parent injects the credential value into the declared outbound header and redacts echoes from the response.
- **Attribution**: a human mutation records its user id in `created_by`/`submitted_by` and `Actor::Human` in audit. A certified service account records `Actor::Agent("service-account:<id>")` and leaves those user foreign keys `NULL`.
- **RLS**: all five tables (`payroll_provider_connections`, `payroll_worker_mappings`, `payroll_pay_code_mappings`, `payroll_export_runs`, `payroll_export_artifacts`) carry `org_id` and row-level security. Cross-org ids and artifacts are absent to callers.
- **Downloads**: authenticated with `payroll:manage`, audited (`payroll.export_downloaded`, event + audit row). No bare signed links.
- **Audit and events**: connection create/update/delete, mapping changes, export creation, export state changes and downloads write both an audit entry and a domain event (`payroll.*`). Connection tests write an audit entry.

### API endpoints

All endpoints live under `/api/v1/org/payroll` and are mounted under the legacy `/api` alias by the same builder:

| Method | Path | Permission |
|---|---|---|
| GET | `/providers` | `payroll:read` |
| GET, POST | `/connections` | `payroll:read` / `payroll:manage` |
| PATCH, DELETE | `/connections/{id}` | `payroll:manage` |
| POST | `/connections/{id}/test` | `payroll:manage` |
| GET | `/connections/{id}/worker-mappings` | `payroll:read` |
| PUT, DELETE | `/connections/{id}/worker-mappings/{user_id}` | `payroll:manage` |
| GET | `/connections/{id}/pay-code-mappings` | `payroll:read` |
| PUT, DELETE | `/connections/{id}/pay-code-mappings/{source_key}` | `payroll:manage` |
| GET | `/connections/{id}/mappings/health` | `payroll:read` |
| GET | `/preview` | `payroll:read` |
| GET, POST | `/runs` | `payroll:read` / `payroll:manage` |
| GET | `/runs/{id}` | `payroll:read` |
| POST | `/runs/{id}/submit`, `/runs/{id}/retry` | `payroll:manage` |
| GET | `/runs/{id}/artifact` | `payroll:manage` |
