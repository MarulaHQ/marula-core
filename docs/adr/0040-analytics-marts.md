# ADR 0040 — Curated analytics marts over the versioned read model

**Status:** Accepted · 2026-12-30
**Scope:** reporting analytics (issue #423)

## Context

ADR 0001 chose a thin in-app builder over the `ops.v1_*` read model and
routed heavy analytics to external BI, with a note to revisit marts only
under measured load. The 0.10.0 business analytics work adds utilisation,
recurring revenue, profitability, churn cohorts and BI export surfaces. If
each report derived its own utilisation rate, revenue inclusion rule, FX
conversion or cohort definition, the numbers would disagree across screens
and exports.

The source records and the #527 lifecycle/recurring-revenue facts exist in
Postgres. The database already carries the 0065/0067 FX snapshot rules and
0067's `fx_half_even_div`, the time-category taxonomy (0110), availability
and exclusions (0022), and RLS on every tenant table.

## Decision

Add a **curated analytics mart layer** as plain, versioned, read-only
`ops.v1_*` views (migration 0281) alongside the existing read-model views:

- **Utilisation** — `v1_utilisation_capacity_daily` (org × user × local day
  expected minutes with explicit availability status), `v1_utilisation_activity_daily`
  (org × local day × user × client × work type logged/billable minutes) and
  `v1_team_membership` (scheduling-group bridge).
- **Profitability and money** — `v1_profitability_revenue_facts` (invoice and
  credit facts), `v1_profitability_cost_facts` (labour, expense and cost-line
  facts), `v1_profitability_daily` (revenue/cost/margin rollup) and
  `v1_invoice_payment_facts` (invoice/credit/payment money events for BI).
- **Client lifecycle and cohorts** — `v1_client_cohort_facts` on top of the
  #527 lifecycle facts; the #527 lifecycle and contract-revenue views are
  registered in the same catalog.

The mart contract is documented once in
[`docs/reference/analytics-metrics.md`](../reference/analytics-metrics.md) and
per-view reference pages. Every view is `security_invoker = true`, keeps
`org_id` as the tenancy seam, is granted `SELECT` to `marula_app`, and reads
only source records or #527 facts. No path in the report compiler reads a
physical table.

`core-reports` registers every mart in its static `ViewId` catalog with
columns, filterable columns, named measures, grain/primary keys, time anchor,
coverage note, metric references, access gate and authoring blurb. A
machine-readable dataset manifest is served at
`GET /api/report-catalog/datasets` (version `1`) from the same constants.
Financial marts carry `reporting:view` + `invoicing:view` + `financial:read`;
client lifecycle/cohort marts carry `reporting:view` + `clients:view`. The
pre-existing `v1_client_margin` contract and all existing report specs stay
unchanged.

### Why plain views

The data volumes in a single-tenant deployment do not justify a refresh
worker, materialised state or a freshness contract yet. A plain view cannot
go stale and needs no ownership beyond the migration. Supporting source
indexes are added where the mart predicates need them. If measured load later
requires materialisation, it will be a new documented relation with its own
refresh cadence and freshness column, not a silent rewrite of these views.

## Consequences

- Reports, dashboards, described-report authoring and external BI share one
  metric vocabulary and one set of identifiers.
- Additive changes follow the existing read-model rule: append columns at the
  end; a breaking change ships `ops.v2_*` with a removal target.
- The `core-reports` catalog is the single source for both the builder and
  the dataset manifest; adding a mart means adding catalog metadata and
  tests, not editing each report.
- Materialisation, streaming export and push connectors remain separate
  concerns (#424 owns BI export connectors); this ADR does not add an OLAP
  engine or semantic-layer product.
