---
description: "Shared currency, rounding, time-bucket, utilisation, revenue, cost, MRR and cohort definitions used by every analytics mart and report."
---

# Analytics metric definitions

> **Audience:** both — report authors, BI users and data consumers.

The analytics marts under `ops.v1_*` share one set of definitions so an
in-app report, a described report and an external BI export cannot disagree.
The authoritative page with every rule and example is
[`docs/reference/analytics-metrics.md`](../../reference/analytics-metrics.md).
This page is the site summary.

- **Money** is integer minor units with an ISO 4217 currency. Base amounts
  use the immutable FX snapshot locked at write time. Foreign amounts without
  a snapshot are `unconverted` (NULL base amount, counted explicitly), never
  reconverted on read or summed across original currencies.
- **Rounding** uses half-even FX conversion (`fx_half_even_div`) and keeps the
  existing per-entry half-up labour rule `(minutes * rate + 30) / 60`.
- **Time buckets:** money/profitability use UTC dates. Utilisation uses the
  user's local calendar day with DST-safe absolute intervals.
- **Utilisation** reports expected available minutes, logged, billable and
  non-billable minutes, and explicit `no_calendar` / `timezone_missing`
  states.
- **Profitability** includes issued/paid invoices minus issued credits for
  revenue, and costed labour plus expenses and cost lines for cost. Uncosted
  minutes and unconverted facts are surfaced. A row with unknown facts has a
  NULL margin, and a coarser margin is computed from summed revenue and cost
  with the summed unknown counters (never a plain sum of row margins).
- **Recurring revenue** uses the #527 version and movement facts. Monthly
  amounts are normalised with half-even rounding. An as-of MRR picks the
  latest version per contract before applying the contract term. History
  starts at the coverage date.
- **Cohorts** use explicit client lifecycle start/churn events. Reactivation
  adds a new active period without erasing the historical churn.
- **Windows:** current-state snapshots (team membership, client lifecycle,
  revenue coverage) are not narrowed by an implicit report window.

Access is RLS-scoped by organization. In-app financial marts additionally
require `reporting:view`, `invoicing:view` and `financial:read`. The prebuilt
`client_margin` route is the legacy exception that requires only
`reporting:view` and `invoicing:view`. Client lifecycle/cohort marts require
`reporting:view` and `clients:view`. Restricted clients are hidden from every
report and dataset row for callers other than owners and admins. Scheduled
deliveries enforce the same recipient gate at schedule save/update and again
before every send. The machine-readable manifest at
`GET /api/report-catalog/datasets` exposes the views, columns, measures, grain
and coverage, plus the metric definitions.

## Report endpoints and BI export

- **`GET /api/v1/analytics/utilization`** and
  **`/api/v1/analytics/utilization/entries`** — utilisation trends and the
  drill-down to time entries. It supports day, week or month buckets,
  grouping by user, team or client, expected minutes and the null expected
  minutes caveat for client grouping, availability warnings, and self-scoping
  for callers who are not managers.
- **`GET /api/v1/analytics/mrr-variance`** — monthly expected MRR (latest
  version effective by month end, then the contract term), contract-linked
  actual revenue (invoices minus credits), collected payments, movement
  classes and coverage, with unconverted flags.
- **`GET /api/v1/analytics/profitability`** and
  **`/api/v1/analytics/profitability/facts`** — revenue and cost with margin,
  grouped by client, contract or service type. It includes uncosted minutes,
  unknown-cost counters, warnings and the revenue/cost fact drill-down.
- **`GET /api/v1/analytics/churn-cohorts`** — month or quarter cohort matrix
  showing lifecycle retention and churn that accounts for reactivation, with
  retained and churned recurring revenue, period rows and coverage warnings.
- **`GET /api/v1/analytics/datasets`**, **`/{view}`** and
  **`/{view}/data`** — the gated dataset manifest, schema and paged
  JSON/CSV/NDJSON export over the same marts, with cursor, filters, checksum
  headers and `analytics:read` / `analytics:financial:read` machine scopes.

The full formulas and report rules live in the authoritative
[`docs/reference/analytics-metrics.md`](../../reference/analytics-metrics.md#business-analytics-reports).
For the report page see [Read the business analytics reports](../how-to/analytics-reports.md).
For BI connections see [Connect a BI tool to analytics datasets](../how-to/admin-bi-export.md)
and the [BI dataset API reference](analytics-datasets.md).
