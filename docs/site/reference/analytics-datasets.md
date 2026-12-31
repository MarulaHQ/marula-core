---
description: "Endpoints, parameters, headers, scopes and connection lifecycle for the analytics dataset API and BI export connections."
---

# BI dataset API and connection reference

> **Audience:** both — admins configure BI connections. Report authors and BI
> users read the dataset API contract.

The dataset API pages and exports the versioned analytics marts over HTTP. Every
identifier comes from the static `core_reports` catalog. Unknown datasets,
columns, filters or cursors fail closed. The same catalog also serves the
metadata manifest at `GET /api/v1/report-catalog/datasets`. The export surface
below additionally filters by your gates and returns rows.

## Base paths and authentication

The canonical paths are under `/api/v1`. The legacy `/api` alias reaches the
same handlers.

| Caller | Credential | Permission / scope |
|---|---|---|
| Interactive user | `Authorization: Bearer <token>` | `reporting:view` plus the dataset's view gate |
| Machine key | `x-api-key: <key>` | `analytics:read` or `analytics:financial:read` |

Machine keys are accepted only on the dataset feed under
`/api/analytics/datasets` (canonical `/api/v1/analytics/datasets`) and the
matching legacy path; the report endpoints beside it are interactive-only.
Every handler still checks the dataset gate.

### Scopes and gates

| Gate | Required permission keys | What a machine key needs |
|---|---|---|
| `none` | `reporting:view` | `analytics:read` |
| `clients_view` | `reporting:view`, `clients:view` | `analytics:read` (grants `clients:view`) |
| `financial` | `reporting:view`, `invoicing:view`, `financial:read` | `analytics:financial:read` |

`analytics:read` grants `reporting:view` and `clients:view`.
`analytics:financial:read` grants those plus `invoicing:view` and
`financial:read`. A machine key holding only `analytics:read` sees
non-financial datasets in the list and receives `403` for a financial dataset's
schema or data. Dataset `gate` and `permissions` fields in the manifest state
the gate each dataset requires.

### Personal scope and restricted clients

Interactive non-managers also keep the report builder's personal row scope: a
dataset whose view has a personal dimension (such as `user_id` or
`assignee_id`) returns only the caller's own rows. Machine keys export the
organization-wide dataset they are scoped for.

The API excludes clients whose `restricted_to` list is non-empty and does not
include the caller. Owners and admins see all clients. Every other interactive
caller and every machine key gets the exclusion. The exclusion follows the
effective client relationship: `sla_outcomes` resolves client through the
ticket, and `time_entries` resolves a project-phase entry's client through the
project even when the entry's own `client_id` is null. Genuinely clientless
rows (internal time, tickets without a client) remain visible.

A BI connection's linked key is refused with `403` while the connection is
disabled. Rotating or deleting the connection revokes the old key.

## Endpoints

### `GET /api/v1/analytics/datasets`

Returns the dataset manifest filtered to the caller's gates:
`manifest_version`, `datasets` and `metric_definitions`. Each dataset carries
`view`, `slug`, `qualified_name`, `description`, `grain`, `primary_key`,
`time_anchor` (`column`, `value_type`), `columns` (`name`, `value_type`,
`filterable`, `additive`, `description`), `filterable`, `measures`,
`metric_refs`, `coverage`, `gate`, `permissions`, `authorable` and
`example_sql`.

### `GET /api/v1/analytics/datasets/{view}`

Returns one dataset's schema object for the slug in the path. An unknown slug
is `404`. A dataset whose gate the caller does not hold is `403`.

### `GET /api/v1/analytics/datasets/{view}/data`

Pages or exports rows from one registered dataset.

| Parameter | Values | Notes |
|---|---|---|
| `from`, `to` | ISO dates | Inclusive bounds on the dataset's documented `time_anchor`. Timestamp anchors cover the whole UTC day of `to`. A dataset with no time anchor rejects these with `422`. |
| `cursor` | opaque string | The previous page's `next_cursor`. Ties to the dataset primary key. Keep the same filters across pages. |
| `limit` | 1–500 | Default 100. Values above 500 clamp to 500. Non-positive values are `422`. |
| `format` | `json`, `csv`, `ndjson` | Default `json`. Anything else is `422`. |
| `columns` | comma-separated names | Subset of the dataset's columns. Unknown or empty names are `422`. Duplicates are removed. Output keeps the requested order. Absent returns every column in catalog order. |
| `filters` | JSON object | Equality filters on the dataset's filterable columns, for example `{"client_id":"<uuid>","billable":true}`. Keys must be in the dataset's `filterable` list. Values must be a string, number or boolean. Unknown or unfilterable keys are `422`. |

Filter values are cast by column type: UUID, date (`YYYY-MM-DD`), timestamp
(RFC 3339 or `YYYY-MM-DDTHH:MM:SS` UTC), integer, boolean (`true`/`false`) or
text. Numeric precision columns are not equality-filterable. All identifiers
are catalog constants. Values bind as SQL parameters.

Paging is keyset pagination ordered by the dataset's primary key ascending.
The cursor is URL-safe base64 over the last row's primary-key values. A
malformed cursor, wrong value count or bad value type is `422`. The API probes
one row past `limit` to decide whether `next_cursor` exists.

A dataset with no primary key (`client_margin`) cannot be paged and returns
`422` with a message saying the dataset has no stable primary key and paged
export is unavailable.

### Formats, metadata and checksums

**JSON** (`content-type: application/json`) returns:

```json
{
  "dataset": "profitability_daily",
  "view": "ops.v1_profitability_daily",
  "columns": ["org_id", "day"],
  "rows": [{ "org_id": "…", "day": "2026-12-01" }],
  "row_count": 1,
  "total_rows": 42,
  "next_cursor": "W…",
  "page_sha256": "…"
}
```

`row_count` is rows on this page. `total_rows` is all rows matching `from`,
`to` and `filters` before the cursor. `next_cursor` is omitted on the last
page. `page_sha256` is the SHA-256 hex digest of the canonical JSON byte array
of this page's `rows`.

**CSV** (`text/csv; charset=utf-8`, attachment `"<slug>.csv"`) and **NDJSON**
(`application/x-ndjson; charset=utf-8`, attachment `"<slug>.ndjson"`) return
the rows only and carry the page metadata in headers:

| Header | Meaning |
|---|---|
| `x-row-count` | Rows on this page |
| `x-total-rows` | All rows matching the filters before the cursor |
| `x-page-sha256` | SHA-256 over the canonical JSON array of this page's rows |
| `x-next-cursor` | Present when another page exists |

Numeric precision columns are serialized as strings in JSON, CSV and NDJSON.
The CSV writer shares the report CSV escaping rules, so spreadsheet formulas
in text cells cannot execute.

### Errors and audit

`404` for an unknown dataset. `403` when the dataset gate is not held. `422`
for a bad limit, format, column, filter, filter value, cursor, `from`/`to` on a
dataset without a time anchor, or a dataset without a primary key.

Each data page writes an `analytics.dataset_read` audit event with
`entity_type = "analytics_dataset"`, `entity_id = "<slug>"` and
`detail = { dataset, format, row_count, total_rows }`. The actor is the
signed-in user or an `api-key` principal when the request used `x-api-key`.

## BI connection admin API

The admin UI for these routes is **Settings → Reporting** at
`/settings/reporting`. All connection routes require `special:manage_api_keys`
(owner/admin key management). They are interactive session routes, not
machine-key routes.

| Route | Purpose |
|---|---|
| `GET /api/v1/bi-connections` | List connections with label, target kind, config, enabled state, credential prefix/scopes/active flag, and last test result. Never the raw key |
| `POST /api/v1/bi-connections` | Create a connection and mint its read-only API key. Returns `201` with the connection and `raw_key` once |
| `PATCH /api/v1/bi-connections/{id}` | Update `label`, `config` or `enabled`. `404` when not visible in scope |
| `POST /api/v1/bi-connections/{id}/test` | Run the non-destructive checks and record `last_tested_at`, `last_test_ok` and `last_test_detail` |
| `POST /api/v1/bi-connections/{id}/credential` | Rotate the key (optional `include_financial`). Revokes the previous key. Returns the new `raw_key` once |
| `DELETE /api/v1/bi-connections/{id}` | Delete the connection and revoke its linked key. Returns `204` |

### Create request

| Field | Rules |
|---|---|
| `label` | Trimmed, 1–120 characters, unique per organization. Duplicate is `409` |
| `target_kind` | `metabase`, `superset`, `power_bi`, `generic_http`, `generic_csv` |
| `config` | Optional JSON object. Allowed keys `base_url`, `workspace`, `project`, `sync_mode`, `notes`. Values must be strings up to 500 characters. `base_url` must start with `http://` or `https://` |
| `enabled` | Boolean, default `true`. When false the dataset feed refuses the linked key while the key row stays unrevoked |
| `include_financial` | Boolean, default `false`. When true the key gets `analytics:read` and `analytics:financial:read`, else only `analytics:read` |

The minted key is a normal API key linked to the connection (`credential_key_id`),
named `BI: <label>` (up to 120 characters), with its raw token returned only in
the create or rotate response. Not allowed in `config`: vendor secrets,
passwords, tokens or arbitrary keys.

### Test response

`POST /api/v1/bi-connections/{id}/test` returns `ok`, `tested_at` and `checks`
for `connection_enabled`, `credential_present`, `credential_active`,
`analytics_scope` and `dataset_feed`. It does not contact the vendor or call the
dataset endpoint.
Run a real pull to prove the target can read data.

### Audit actions

| Action | When |
|---|---|
| `bi_connection.created` | Connection created (label, target kind, credential prefix and scopes) |
| `bi_connection.updated` | Label, config or enabled changed (before/after label and enabled) |
| `bi_connection.tested` | Test run (ok and checks) |
| `bi_connection.credential_rotated` | Key rotated (old prefix, new prefix, scopes) |
| `bi_connection.deleted` | Connection deleted (label, target kind) |
| `analytics.dataset_read` | Every dataset data page, from a session or a machine key |

See [Connect a BI tool to analytics datasets](../how-to/admin-bi-export.md) for
the step-by-step setup and tool recipes, and
[Analytics metric definitions](analytics-metrics.md) for the metric rules and
report endpoints.
