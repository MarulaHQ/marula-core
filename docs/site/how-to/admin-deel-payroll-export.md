---
description: "Export approved time to Deel as approved Time Tracking shifts: set up the API token, map contracts and shift types, then submit and reconcile."
---

# Export approved time to Deel

> **Audience:** admin — creating the Deel connection, testing it and editing mappings require `payroll:manage`. `payroll:read` opens the preview and run history.

Marula exports **approved time**. It does not run Deel payroll, calculate pay, withholding or taxes, make direct deposits, or file payroll returns. The Deel adapter records approved shifts in Deel through the Time Tracking Shifts API; Deel calculates pay and applies its own contract rules.

## The Deel surface this adapter uses

The adapter ships inside Marula Core as the bundled `deel-payroll` WebAssembly plugin, built with the plugin SDK (`packages/plugin-kit`, `crates/plugin-host`) under the `payroll.providers` capability. Its source under `plugins/wasm/deel-payroll` is a worked example of an API-submission payroll plugin: the manifest declares two exact egress profiles and a credential binding, and the guest handles batched requests through continuation replies. Creating the first Deel connection provisions the bundled install, enables it, grants `payroll.providers`, admits the pinned module bytes and records the plugin lifecycle in the audit trail. No marketplace install is needed.

The adapter uses Deel's documented **Time Tracking Shifts API** at API version `2026-01-01`. Deel marks the shifts endpoints beta and requires the `X-Beta: true` header on every request. The adapter pins that header.

| Endpoint | Purpose |
|---|---|
| `GET {base}/contracts?limit=1` | Connection test with the organization token |
| `GET {base}/contracts/{contract_id}` | Verify a mapped contract exists, is not terminated and has a supported type |
| `POST {base}/time-tracking/shifts` | Create one approved duration-only shift per grouped shift |
| `PATCH {base}/time-tracking/shifts/{shift_id}` | Approval fallback when Deel answers a create with `PENDING` |
| `GET {base}/time-tracking/shifts/{shift_id}` | Reconcile a submitted run's shift IDs |
| `DELETE {base}/time-tracking/shifts/{shift_id}` | Compensate already-created shifts when a later shift fails |

The base URL is one of two exact values:

- Production (blank base URL): `https://api.letsdeel.com/rest`
- Sandbox: `https://api-staging.letsdeel.com/rest`

No other host is accepted. The adapter refuses a base URL with a different scheme, host, path, port, userinfo, query or fragment, and refuses redirects, private addresses and malformed responses.

The credential is a Deel **organization API token** with these scopes:

- `contracts:read` — read the contract list and each mapped contract
- `time-tracking:read` — read shifts for reconciliation
- `time-tracking:write` — create, approve and delete shifts

Store the token as `api_token`. Marula seals it at rest and never puts it in a URL, request body, artifact, error detail or log line. The plugin process never receives the token value: the manifest's credential binding names the `authorization` header and `Bearer ` prefix for the `deel_production` and `deel_sandbox` egress profiles, and the parent injects the header on allowlisted requests and redacts credential echoes from the response. The base URL is the only optional connection setting and needs no non-secret setup fields.

### Surface limits

- **Time tracking must be enabled on each contract.** Deel returns `TIME_TRACKING_NOT_ENABLED` or `CONTRACT_TYPE_NOT_SUPPORTED`; the adapter keeps Deel's code and message in the run detail.
- **Supported contract types:** `eor`, `peo`, `global_payroll`, `hris_direct_employee` and `hris_direct_contractor`. Validation checks the contract type before any shift is sent.
- **Pay-as-you-go contracts are read-only.** A `pay_as_you_go_time_based` contract can read shifts but cannot record, correct or remove them through this API. Mapping validation holds the run with an itemised issue naming the worker and contract instead of attempting a write.
- **Closed shift-type set:** `REGULAR`, `OVERTIME`, `ON_CALL`, `KEEP_IN_TOUCH` and `DAY_TRACKING`. Deel's contract policy decides which of these a contract accepts. No other type is offered or saved, and a value outside the set is refused on save and again during validation.
- **Approved time only.** Marula creates duration-only shifts with `date`, `worked_hours`, the period timezone and `status: APPROVED`. It does not create timesheets, projects, breaks, time off, clock-in or clock-out entries, invoice adjustments or payroll payments.
- **Bounded plans.** A plan may contain at most 1,000 shifts and the artifact is capped at 1,000,000 bytes. A period that would exceed either cap fails validation instead of producing an unbounded payload.

## Field mapping

Each request contains one grouped shift inside a `data` object.

| Deel field | Marula source |
|---|---|
| `data.contract_id` | Worker mapping `provider_worker_id`: the Deel contract UUID or identifier from Deel's contract list, not the worker's email. Trimmed, 1–128 ASCII letters, digits, hyphens or underscores. |
| `data.date` | The entry's local work date (`work_date`) in the pay period's IANA timezone. UTC dates are never substituted, including across daylight-saving changes. |
| `data.type` | The Deel shift type mapped to the entry's Marula pay code: `REGULAR`, `OVERTIME`, `ON_CALL`, `KEEP_IN_TOUCH` or `DAY_TRACKING`. |
| `data.worked_hours` | Sum of approved whole minutes in the group, converted to decimal hours with integer arithmetic: `hundredths = (minutes * 100 + 30) / 60`, rounded half-up to 0.01 hour, then trailing zeros trimmed (450 minutes is `7.5`). No floating point is used in the calculation. |
| `data.timezone` | The pay period's IANA timezone, for example `America/New_York`. |
| `data.status` | Fixed `APPROVED`. The adapter sends already-approved time, which bypasses Deel's approval queue. |
| `data.description` | Fixed deterministic text: `Marula approved time <date> <shift type>`. It carries no worker name, email, notes or ticket reference. |

Entries are grouped by `(contract_id, work_date, shift type)` and their minutes summed. A group with zero minutes is omitted. Groups are sorted by contract ID, then date, then shift type, so the same dataset and mappings always produce the same bytes.

## Deterministic request plan and sample

`Generate export run` builds a downloadable request plan:

- Filename: `deel-payroll-<period_from>-to-<period_to>.json`
- Content type: `application/json`
- Compact JSON with fixed key order and one trailing newline
- SHA-256 recorded on the run and on the download response

Top-level keys are `provider`, `api_version`, `period` (`from`, `to`, `timezone`) and `requests`. Each item in `requests` is the exact body sent to `POST /rest/time-tracking/shifts`. The sample below is formatted for reading; the artifact itself is compact:

```json
{
  "provider": "deel",
  "api_version": "2026-01-01",
  "period": {
    "from": "2026-03-01",
    "to": "2026-03-07",
    "timezone": "America/New_York"
  },
  "requests": [
    {
      "data": {
        "contract_id": "contract-ada-01",
        "date": "2026-03-02",
        "type": "OVERTIME",
        "worked_hours": 0.75,
        "timezone": "America/New_York",
        "status": "APPROVED",
        "description": "Marula approved time 2026-03-02 OVERTIME"
      }
    },
    {
      "data": {
        "contract_id": "contract-ada-01",
        "date": "2026-03-02",
        "type": "REGULAR",
        "worked_hours": 3.5,
        "timezone": "America/New_York",
        "status": "APPROVED",
        "description": "Marula approved time 2026-03-02 REGULAR"
      }
    }
  ]
}
```

The golden fixture in `plugins/wasm/deel-payroll/tests/golden/deel-payroll.json` is byte-equal to the builder output for its sample dataset and period. Its SHA-256 is `012d37821a9801fe6223cf00bd264c31b1116faad0b1ea759bf49be010e09a6d`.

## Connect Deel

1. Create an organization API token in Deel with `contracts:read`, `time-tracking:read` and `time-tracking:write`.
2. Open **Settings → Payroll** and choose **Deel** under **Add a connection**.
3. Give the connection a label and paste the token into the `api_token` credential field.
4. Leave the base URL blank for production, or enter `https://api-staging.letsdeel.com/rest` for the sandbox.
5. Press **Create connection**, then **Test connection**. The test invokes the bundled plugin; the plugin calls `GET /rest/contracts?limit=1` with `X-Beta: true` through the declared egress profile. On success it reports the organization identity when Deel returns a safe organization ID or name.

Credentials are write-only. The connection view lists which fields are set and never shows the value. A missing, blank or malformed token is a configuration error, and a token with spaces or control characters is refused when you save.

## Map workers and pay codes

Select the connection under **Mappings**. The health line shows the mapping version and unmapped counts, and the hints repeat the Deel contract ID rule and allowed shift types.

- **Workers:** enter the **Deel contract ID** from Deel's contract list. The ID is trimmed, limited to 128 characters, and must use ASCII letters, digits, hyphens or underscores only. Path separators, whitespace inside the ID and control characters are refused. Two workers cannot share one contract ID; a duplicate holds the run with an itemised issue naming both workers.
- **Pay codes:** map every offered Marula work type, time category and standard key (`unclassified`, `non_billable`, `leave`) to one of the five Deel shift types. Unknown values and empty mappings are refused on save and during validation.

Provider validation checks the local shape first. If any contract ID, duplicate or shift-type mapping is wrong, validation returns the itemised issues without any HTTP call.

When the local shape is clean, validation fetches each distinct contract once from Deel:

- A missing contract is reported with Deel's error code, message, field and details.
- A terminated contract is reported and held.
- A pay-as-you-go contract is reported as read-only with the worker and contract ID.
- Any other unsupported contract type is reported with the supported type list.
- Issues are itemised up to 100, followed by a summary issue that states how many more were omitted, so no mapping is silently dropped.

Mapping changes never rewrite earlier runs.

## Preview, generate and download

1. Under **Export wizard**, choose the Deel connection and the pay period dates. Set an IANA timezone when the workspace default is not the right one.
2. Press **Preview period**. Check the included approved entries, excluded status counts and totals by worker and pay code.
3. Press **Generate export run**. Marula validates the mappings, builds the deterministic request plan and records the SHA-256. A clean run is **Ready**; an unmapped or rejected mapping holds the run with its issues; a connection or transport failure marks it failed with a typed error.
4. Press **Download** on a ready run to fetch the plan. Downloads require `payroll:manage` and are audited.

## Submit and confirm

Press **Submit to provider** on a ready run. The bundled plugin sends shifts in artifact order with `X-Beta: true`, the documented body and a per-shift `Idempotency-Key`. The parent adds the bearer header from the sealed connection credential. The plugin batches up to 16 shifts per host invocation and continues with the next batch until the run settles, so large periods stay inside the plugin host's per-invocation call and transport limits.

- Each shift key is derived from the run id and the shift's contract, date and type: `deel-` followed by 48 hex characters of SHA-256, 53 characters total. Repeating the same run reuses the same keys, so Deel returns existing shifts instead of creating duplicates. Compensation deletes also run in bounded batches.
- Deel retains an idempotency key for 24 hours. If a run is resent after that window, reconcile the run against Deel first to avoid creating shifts twice.
- If Deel answers a create with `PENDING` despite the requested `APPROVED` status, the adapter sends `PATCH /rest/time-tracking/shifts/{shift_id}` with `{"data":{"status":"APPROVED"}}` under a second stable key derived from the same run and shift. The shift counts only when the patch answers `APPROVED`, or when a follow-up `GET` on the same shift returns `APPROVED` (so cached `PENDING` responses do not keep an approved shift unresolved). A shift that still reads pending returns an uncertain result, never success.
- On a definitive rejection after earlier shifts were accepted, the adapter deletes the accepted shifts in reverse order with `DELETE /rest/time-tracking/shifts/{shift_id}`. A `200`, `204` or `404` delete response is accepted as clean. A `202` delete-pending response is uncertain, not success, and any delete failure leaves the outcome uncertain.
- On an uncertain failure (network, provider unavailable, malformed response or unconfirmed approval), the adapter keeps the accepted shifts so a same-run resend reuses the same keys and resumes the batch instead of deleting a shift that Deel may still replay from its idempotency cache.

Outcomes on failure:

- **Definitive rejection with clean compensation:** the original typed error is returned and the run fails with nothing left in Deel. Retrying creates a new run with fresh idempotency keys.
- **Uncertain original failure or unconfirmed approval:** accepted shifts are kept, not deleted. The run stays **Submitted** with `network_failed` or `provider_unavailable` and a bounded detail naming the shift ordinal, contract, date and type. Resending the same run reuses the same keys and resumes the batch, because Deel returns the existing shifts for those keys. The error carries no token, headers or request body.
- **Compensation failed or returned `202` after a definitive rejection:** the run stays **Submitted** and returns an uncertain error. Some accepted shifts may already be deleted, so check Deel for the run's shifts before resending.

On full success the receipt stores the ordered Deel shift IDs as a comma-separated `provider_reference` and marks the run **Succeeded**.

## Reconcile status

**Submit to provider** on a submitted run with a stored reference reconciles first by calling `GET /rest/time-tracking/shifts/{shift_id}` for every stored ID:

| Shift states | Run status |
|---|---|
| Every shift `APPROVED` | **Succeeded** |
| Any shift `PENDING` and none failed | **Submitted** |
| Any shift `REJECTED` or another failed status | **Failed**, with Deel's status and rejection reason in the detail |
| Any shift missing (`404`) | **Unknown**, naming the missing shift ID |

Failed takes precedence over missing, and missing takes precedence over pending. A stored reference is parsed strictly: it must be a bounded comma-separated list of path-safe shift IDs with no empty, repeated or oversized entries. A malformed reference is refused before any HTTP call.

## Troubleshoot

| Symptom or error | What it means and what to do |
|---|---|
| `configuration_error` about base URL or `api_token` | The base URL is not one of the two exact Deel URLs, or the token is missing, blank or contains spaces/control characters. Replace the credential or correct the base URL. |
| `auth_failed` | Deel returned `401` or `403`. Check the token is current and holds `contracts:read`, `time-tracking:read` and `time-tracking:write`, and that the token belongs to the same organization as the contracts. |
| `validation_rejected` | Deel returned `400` or `422`, or the plan exceeded a cap. Deel's `code`, `message`, `field` and `details` are kept verbatim within the 2,000-character detail limit. `TIME_TRACKING_NOT_ENABLED` and `CONTRACT_TYPE_NOT_SUPPORTED` require a change on the Deel contract. |
| `provider_rejected` | Deel returned another `4xx`, such as `404` for an unknown route. Check the contract and shift IDs. |
| `rate_limited` | Deel returned `429`, or `409` with `IDEMPOTENCY_CONFLICT` or `IDEMPOTENCY_KEY_REUSED` and a `Retry-After`. Retry after the reported window. `Retry-After` is capped at 3,600 seconds. A submit `409` idempotency conflict keeps the run **Submitted** with accepted shifts retained because the conflicting request can still complete. A reused key without `Retry-After` is treated as a validation error. |
| `provider_unavailable` | Deel returned `5xx`, a redirect, an oversized response (over 256 KiB), malformed or empty `2xx` JSON, or a submit could not be confirmed. The run stays **Submitted** when acceptance is unknown. Reconcile before resending. |
| `network_failed` | DNS, connect, TLS or timeout failure. Each outbound request is bounded by the plugin host's 5-second HTTP timeout and each invocation by its 120-second transport budget. The run stays **Submitted**; resend the same run while the idempotency window holds. |
| Held with pay-as-you-go issue | The contract type is `pay_as_you_go_time_based`. The shifts API is read-only for it; fix the mapping in Deel or use a supported contract. |
| Held with duplicate contract issue | Two workers map to the same Deel contract ID. Correct one mapping. |
| Submit reports uncertain with shift context | Check the named shift and contract in Deel, compare with the run's shift IDs, then resend the same run or reconcile. Do not start a second run for the same period until the outcome is clear. |

## Verify against the Deel sandbox

No Deel credentials or network calls are used in tests or CI. A maintainer with a Deel sandbox organization should run these checks before relying on the adapter:

1. Create a sandbox API token with `contracts:read`, `time-tracking:read` and `time-tracking:write`.
2. Create a Deel connection with base URL `https://api-staging.letsdeel.com/rest` and the sandbox token. Press **Test connection** and confirm it succeeds and reports the sandbox organization.
3. Map a sandbox EOR, PEO, Global Payroll or HRIS direct contract, enable time tracking on that contract, and map Marula pay codes to the shift types the contract accepts.
4. Generate a run for a short period with one approved entry per mapped shift type. Download the artifact and compare each request body with the request preview; confirm the SHA-256 and that no token or worker PII appears in the bytes.
5. Submit the run. Confirm the receipt reference contains one ID per shift, then read each shift with `GET /rest/time-tracking/shifts/{shift_id}` and confirm `status` is `APPROVED`, with the expected contract, date, type and hours.
6. Test reconciliation and resend on a run that is still **Submitted** (for example after an uncertain network failure). Submitting a **Succeeded** run is a no-op and sends no provider requests, so it does not exercise reconciliation. On the submitted run, **Submit to provider** should reconcile through `GET` and confirm **Succeeded** without creating new shifts; a same-run resend reuses the same shift keys and should not create duplicate shifts.
7. Test the pending path with a sandbox contract or token that returns `PENDING` from create: the adapter should send the approval `PATCH` and accept only an `APPROVED` answer.
8. Test compensation by submitting a two-shift run whose second shift is rejected (for example a contract that rejects the second date or type). Confirm the first shift is deleted from Deel and the run fails with the rejection.
9. Test mapping holds: an invalid contract ID, a duplicate contract ID, a terminated contract, a pay-as-you-go contract and a contract with an unsupported type should each hold the run with an itemised issue and leave no shifts in Deel. A Deel validation error such as time tracking not enabled on the contract records the typed failure and Deel's message in the run detail.
10. Confirm another organization cannot read the connection, mappings, runs or artifact. Confirm the token never appears in responses, run details, audit entries or events.

## Live verification status

Live Deel verification has **not** been performed. No Deel credentials are stored in the repository. The guest unit tests use a scripted mock transport with no network, and the end-to-end test runs the bundled plugin through the plugin host with a deterministic in-guest dev stub that is only selected when the server runs with development tools and the connection setting `fixture_mode` is `succeed`. Every status and error shape above is covered by those tests, including partial submission compensation and the `202` deletion-pending path. Run the sandbox checklist before relying on the adapter for real approved hours, and keep sandbox tokens out of fixtures and commit history.

## Related

- [Payroll export reference](../reference/payroll-exports.md) — dataset rules, statuses, provider contract and security posture.
- [How to export approved time to payroll](admin-payroll-exports.md) — the shared connection, mapping, preview and run workflow for every provider.
- [Write a payroll provider plugin](write-a-payroll-plugin.md) — manifest declaration, credential bindings for egress and continuation replies.
