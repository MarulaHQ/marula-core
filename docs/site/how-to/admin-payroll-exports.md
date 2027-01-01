---
description: "Export approved time to a payroll provider: connect, map workers and pay codes, preview a period, generate, submit or download, and read held runs."
---

# How to export approved time to payroll

> **Audience:** admin — payroll connections, mappings and exports require the payroll permissions.

Marula exports **approved time**. It does not run payroll, calculate withholding or taxes, make direct deposits, or file payroll returns. The export is a handoff: you map your people and pay codes to a provider, preview the period, and generate a file or submit through a provider connection.

## Prerequisites

- **Payroll manage** (`payroll:manage`) to create connections, edit mappings, generate, submit, retry and download. **Payroll read** (`payroll:read`) opens the preview and history without those actions. The Owner and Admin presets carry both keys. Grant them to a custom role under **Settings → Team** for anyone else.
- Approved time entries in the period. Draft, submitted and rejected entries are excluded and counted in the preview.
- For an API provider, the provider's credential (its `api_key`-style secret) and any sandbox base URL you want to verify against. File-only providers such as Gusto and ADP need no credentials; see [Export approved time to Gusto](admin-gusto-payroll-export.md), [Export approved time to ADP Workforce Now](admin-adp-payroll-export.md) and [Export approved time to Deel](admin-deel-payroll-export.md) for each provider's settings, mapping table and flow.

## 1. Add a provider connection

1. Open **Settings → Payroll**.
2. Under **Connections**, pick a provider, give the connection a label, fill the provider's non-secret settings when it declares them (for example ADP's company code and optional batch id), and fill the credential field when the provider asks for one. Use **Edit settings** on an existing connection to change its declared settings.
3. Press **Create connection**, then **Test connection**.

There is one connection per provider per workspace. Credentials are write-only: Marula seals them at rest and only ever shows which fields are set (for example `credentials set: api_key`), never the value. A connection whose sealed credential can no longer be opened is marked unreadable and refuses operations that need it. Re-enter the credential with **Replace credentials**, then **Save credentials**, to repair it; **Clear stored credentials** in the same form removes it.

## 2. Map every worker and pay code

Select the connection under **Mappings**. The health line shows the mapping version, how many workers are unmapped and how many pay codes are unmapped.

- **Workers:** search by name, email or provider worker id, enter the provider's worker/employee/contractor id, and press **Save**. The search and filter keep a fifty-person roster manageable.
- **Pay codes:** map each work type/time category and each standard key (`unclassified`, `non_billable`, `leave`) to the provider's pay code or pay item, then press **Save**.

There is no default pay code and nothing is silently dropped. An unmapped worker or pay code holds the export and names the exact people, entries and minutes on the run. Editing a mapping never rewrites an earlier export run, which carries its own mapping snapshot and version.

## 3. Preview the period

Under **Export wizard**, choose the connection, the **From** and **To** dates, and optionally an IANA timezone (the workspace's **Settings → General** default timezone applies when left blank).

Press **Preview period**. The preview shows:

- the approved entries that will be exported, plus the total minutes
- excluded counts and minutes for draft, submitted and rejected entries in the period
- totals per worker and per pay code
- an itemised warning for any unmapped worker or pay code.

The period is half-open in the chosen timezone: it starts at 00:00 local on **From** and ends at 00:00 local on the day after **To**. An entry whose start falls inside is included whole. Entries are never split across periods.

## 4. Generate the export run

Press **Generate export run**. Marula snapshots the approved-time dataset, mappings and totals into a new immutable run and generates the deterministic file payload (its SHA-256 is recorded on the run).

- When mappings are complete, the run is **Ready**.
- When anything is unmapped, the run is **Held** — nothing was sent, and the run lists what to fix.
- Creating a run is idempotency-keyed: repeating the same request with the same key replays the same run instead of creating a duplicate. The Generate button is disabled while a request is in flight.

## 5. Submit or download

A run never leaves the building without your explicit action.

- **File providers** (for example **Generic CSV**): press **Download** on the ready run to fetch the CSV. The download is authenticated, gives the same bytes every time, and carries the recorded SHA-256 in the `x-content-sha256` response header.
- **API providers**: press **Submit to provider**. Marula submits once with a provider idempotency key derived from the run, records the provider reference, and moves the run to **Succeeded**. Submitting a succeeded run again returns the same reference without sending a second time. If the provider times out, drops the connection or answers unavailable, acceptance is unknown: the run stays **Submitted** with the error recorded. Press **Submit to provider** again to resend the same run under the same provider key instead of creating a new run. Scheduled or automatic submission is not part of this surface.

Re-exporting the same period after time changes creates a **new versioned run**; the earlier run keeps its dataset and mapping snapshot. When there is a previous run for the same connection and period, the new run shows delta counts for added, removed and changed entries plus the minutes delta.

## 6. Read held and failed runs

Each run state means something different:

- **Held** means nothing was sent and a person has a mapping or correction decision. An unmapped worker or pay code is named on the run with its entries and minutes; provider-side mapping issues appear in the run detail. Use **Review mappings**, fix the named workers or pay codes, then **Re-check mappings** to create a fresh run from the current data.
- **Submitted** means an API attempt is in flight or its acceptance is unknown. A timeout, dropped connection or unavailable response records the typed error (`network_failed` or `provider_unavailable`) and leaves the run here. Use **Submit to provider** to resend the same run under its own provider key.
- **Failed** means the provider gave a definitive rejection. The run carries a typed error code (`auth_failed`, `configuration_error`, `validation_rejected`, `provider_rejected`, `rate_limited`) and, when the provider said anything, its own words in the detail. Use **Create a new run (retry)**. The failed run stays in history.

Run history is paged and filterable by status. Opening a run shows its dataset, mapping snapshot, totals, hash and reference, plus the change summary.

## Security and permissions

- Payroll carries people's hours and identifiers, so it has its own `payroll:read` and `payroll:manage` grants. No API-key scope in the closed scope catalogue grants either, so API keys cannot reach this surface. A certified service account needs an explicit payroll grant, and its actions are audited as a machine actor.
- Every table is organization-scoped with row-level security. Another organization's connections, mappings, runs and artifacts are absent to its callers.
- Credentials are sealed with the server's master key, bound to the organization, connection and provider, and never appear in responses, logs, events or audit details.
- Every connection create, update and delete, mapping change, export creation/state change and artifact download writes an audit entry and a domain event. Connection tests write an audit entry.
- Artifact downloads require `payroll:manage` and are audited. There are no bare signed links that outlive the request.

## Related

- [Payroll export reference](../reference/payroll-exports.md) — dataset columns, period boundary rules, statuses, mapping rules and the provider adapter contract.
- [Understand role permissions](admin-roles-and-permissions.md) — how to grant the payroll permissions to a custom role.
- [Export approved time to Gusto](admin-gusto-payroll-export.md) — the bundled Gusto Smart Import CSV provider, mapping table, sample bytes and import steps.
- [Export approved time to ADP Workforce Now](admin-adp-payroll-export.md) — configure the ADP company code and mappings, download the paydata CSV, and import it in Workforce Now.
- [Export approved time to Deel](admin-deel-payroll-export.md) — connect Deel with an organization token, map contracts and shift types, submit approved time, and confirm the result.
