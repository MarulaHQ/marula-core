---
description: "Create a read-only BI export connection, keep its scoped key safe, and pull analytics datasets into Metabase, Superset or Power BI."
---

# How to connect a BI tool to analytics datasets

> **Audience:** admin — creating a BI connection and minting its key needs
> `special:manage_api_keys`. Anyone who pulls with the key treats it as a
> secret.

Marula exports analytics by letting your BI tool **pull** from the dataset
API with a scoped, read-only API key. The admin surface is **Settings →
Reporting** (`/settings/reporting`), titled **Reporting**: it holds the
**Add a BI connection** form, the **BI connections** list and the **Analytics
datasets** reference with copyable recipes for Metabase and Superset, plus Power BI.
There is no push integration and no stored vendor secret: a BI connection
records the target's non-secret settings and links to an API key whose raw
token is shown once at creation or rotation. The endpoints, parameters and
headers are in the [BI dataset API reference](../reference/analytics-datasets.md).

## Prerequisites

- `special:manage_api_keys` to manage BI connections and create API keys.
- A BI tool that can call an HTTP endpoint or load a CSV/NDJSON file on a
  schedule.
- A decision on whether the target may read financial marts. Non-financial
  connections carry `analytics:read`. Financial connections also receive
  `analytics:financial:read`.

## 1. Create a connection and copy the key once

Open **Settings → Reporting** and fill in **Add a BI connection**: label,
target kind, optional non-secret fields (Base URL, Workspace, Project, Sync
mode, Notes), **Enabled**, and **Allow financial datasets
(`analytics:financial:read`)**. The form warns that financial scope can read
revenue and cost, plus margin and invoicing datasets. The target kind cannot be
changed after creation. The same operation over the API is:

```sh
curl -sS -X POST "$MARULA_URL/api/v1/bi-connections" \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  -H "content-type: application/json" \
  -d '{
    "label": "Metabase finance",
    "target_kind": "metabase",
    "config": { "base_url": "https://bi.example.com", "workspace": "Finance" },
    "enabled": true,
    "include_financial": true
  }'
```

`target_kind` is one of `metabase`, `superset`, `power_bi`, `generic_http` or
`generic_csv`. Disabling the connection refuses its linked key on the dataset
feed; deleting it revokes the key. The label is unique per organization and limited to 120
characters. `config` accepts only the keys `base_url`, `workspace`, `project`,
`sync_mode` and `notes`, each a string up to 500 characters. `base_url` must
start with `http://` or `https://`. Any other key is rejected.

The `201` response contains the connection fields and a `raw_key` starting
with `mrl_`. In the page, the **New credential** panel shows the same key once
with **Copy key** and clears it when you dismiss it, refresh or leave the
page. Copy it straight into the BI tool's secret store. The list and schema
endpoints return only the key's display prefix (`credential_prefix`), its
scopes and whether the linked credential is active.

Set `include_financial: true` only when the target must read financial marts
(`profitability_*`, `invoice_payment_facts`, `contract_revenue_*`,
`client_margin`). That mints both `analytics:read` and
`analytics:financial:read`. Without it the key holds `analytics:read` and gets
a `403` on financial datasets.

## 2. Test the connection record

Use **Test** on the connection card (or `POST /api/v1/bi-connections/{id}/test`)
to check the saved record and store the result on the connection. It reports
five checks:

- `connection_enabled` — the connection is enabled for the dataset feed.
- `credential_present` — the connection links to an API key.
- `credential_active` — the linked key exists and is not revoked.
- `analytics_scope` — the key carries `analytics:read`.
- `dataset_feed` — `config` is an object. The detail names
  `/api/v1/analytics/datasets` as the pull endpoint.

The test is non-destructive and does not call the vendor. A passing test means
the connection has a usable read-only key. Prove the vendor side by requesting
a dataset page with that key.

## 3. Pull datasets from the BI tool

Send the key as `x-api-key`. For example:

```sh
curl -sS "$MARULA_URL/api/v1/analytics/datasets" \
  -H "x-api-key: $BI_KEY"

curl -sS "$MARULA_URL/api/v1/analytics/datasets/profitability_daily/data?from=2026-11-01&to=2026-11-30&format=csv&limit=500" \
  -H "x-api-key: $BI_KEY" -OJ
```

The **Analytics datasets** section of Settings → Reporting lists the same
datasets filtered by your permissions, with their columns, gates and the
copyable recipes below. On the API side, the dataset list is already filtered
to what the key's gates allow. Page
through results with `next_cursor` (JSON) or `x-next-cursor` (CSV/NDJSON)
until it is absent. Keep the same filters and format across pages. `total_rows`
or `x-total-rows` tells you how many rows match before paging, and
`page_sha256` or `x-page-sha256` is the SHA-256 digest of the canonical JSON
array of the page's `rows` (not the downloaded response bytes); CSV and NDJSON
reuse that digest. For the JSON format the rows are under `rows` with the
checksum in `page_sha256`.

### Metabase

Configure the connection with `target_kind: "metabase"` and keep the key in
your scheduler's secret store, not in the connection's `config`. Run a small
scheduled job (for example a cron script) that requests `format=csv` or
`format=ndjson` per dataset, follows `x-next-cursor`, and loads the page into
a database Metabase reads (or uploads the CSV as a Metabase model). Point the
Metabase questions at that table. A dataset without a stable primary key
(`client_margin`) has no paged export. Query it through the reports instead.

### Superset

Configure `target_kind: "superset"` and pull each dataset with the same cursor
loop into the warehouse Superset reads (a table load job or Superset's CSV
upload). Keep one table per dataset slug so column types follow the manifest's
`columns` and `value_type` entries. `format=ndjson` is convenient when the
loader wants one JSON object per line. `format=csv` is convenient for a bulk
load. Filter by the documented time anchor (`from`/`to`) instead of loading
the whole table every run.

### Power BI

Configure `target_kind: "power_bi"`. In Power Query, send the key as an
`x-api-key` header and request JSON pages, using `next_cursor` to fetch the
next page:

```powerquery
(Base as text, Key as text) as list =>
  let
    Page = (cursor as nullable text) as record =>
      Json.Document(
        Web.Contents(
          Base,
          [
            RelativePath = "api/v1/analytics/datasets/profitability_daily/data",
            Query = [limit = "500"] & (if cursor = null then [] else [cursor = cursor]),
            Headers = [#"x-api-key" = Key]
          ]
        )
      ),
    Walk = (cursor as nullable text, acc as list) as list =>
      let
        page = Page(cursor),
        rows = page[rows],
        next = page[next_cursor]?
      in
        if next = null then acc & rows else @Walk(next, acc & rows)
  in
    Walk(null, {})
```

Store the key in a Power Query parameter or gateway secret, not in the
connection record. Refresh each dataset on its own schedule and keep `from`
and `to` bounded to the window you need.

### Generic HTTP and CSV tools

Use `generic_http` for a script or middleware that calls the JSON/NDJSON API,
and `generic_csv` for a loader that downloads CSV files. Both use the same
scoped key and the same dataset endpoints. No other Marula endpoint is opened
by these scopes.

## 4. Rotate the credential or retire the connection

- **Rotate the key:** `POST /api/v1/bi-connections/{id}/credential` mints a new
  key and revokes the old one immediately. An optional
  `{ "include_financial": true|false }` changes the scope. Omitting the body
  keeps the current scope. Copy the new `raw_key` once and update the BI tool.
- **Edit the record:** the card's **Edit** action or
  `PATCH /api/v1/bi-connections/{id}` changes the label, `config` or `enabled`.
  Setting `enabled` false makes the dataset feed refuse the linked API key
  while leaving the key row unrevoked; rotating the key, deleting the
  connection, or revoking the linked key also stops access. Revoke the linked
  key in [Settings → API keys](admin-api-keys.md).
- **Delete:** **Delete** on the card or `DELETE /api/v1/bi-connections/{id}`
  deletes the connection and revokes its linked key. The target's next
  request returns `401`.

## What is stored and audited

- **No vendor secrets or raw SQL.** Marula never accepts a vendor password,
  token or raw SQL query for a BI target, and never pushes data to the vendor.
  The config allowlist rejects unknown keys. The raw key is hashed as an API
  key. The connection stores only the key id and display prefix.
- **Connection audit rows:** `bi_connection.created`, `bi_connection.updated`,
  `bi_connection.tested`, `bi_connection.credential_rotated` and
  `bi_connection.deleted`, all with the admin as actor.
- **Dataset read audit rows:** every page export writes
  `analytics.dataset_read` with the dataset slug, format, page row count and
  total rows. The actor is the signed-in person or an `api-key` principal.
- **Restricted clients stay hidden.** The dataset API excludes restricted
  clients from any view with `client_id`, including for machine keys. A key
  created through a connection has no person's identity in a client's
  restricted list.

## What you learned

- A BI connection mints a read-only key once. The raw token goes into the BI
  tool's secret store, never into `config`.
- Tools pull pages from `/api/v1/analytics/datasets` as JSON, CSV or NDJSON,
  following the cursor and checking the row count and checksum headers.
- `include_financial` is an explicit decision: without it the key stops at
  non-financial marts. Rotate or delete to revoke access. Disabling alone does
  not revoke the key.
