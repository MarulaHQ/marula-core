---
description: "Shared currency, rounding, time-bucket, utilisation, revenue, cost, MRR and cohort definitions used by every analytics mart and report."
---

# Analytics metric definitions

> **Audience:** both — report authors, BI users and data consumers.

The analytics marts under `ops.v1_*` share one set of definitions so an
in-app report, a described report and an external BI export cannot disagree.
The authoritative page with every rule and example is
[`docs/reference/analytics-metrics.md`](../../reference/analytics-metrics.md);
this page is the site summary.

- **Money** is integer minor units with an ISO 4217 currency. Base amounts
  use the immutable FX snapshot locked at write time; foreign amounts without
  a snapshot are `unconverted` (NULL base amount, counted explicitly), never
  reconverted on read or summed across original currencies.
- **Rounding** uses half-even FX conversion (`fx_half_even_div`) and keeps the
  existing per-entry half-up labour rule `(minutes * rate + 30) / 60`.
- **Time buckets:** money/profitability use UTC dates; utilisation uses the
  user's local calendar day with DST-safe absolute intervals.
- **Utilisation** reports expected available minutes, logged, billable and
  non-billable minutes, and explicit `no_calendar` / `timezone_missing`
  states.
- **Profitability** includes issued/paid invoices minus issued credits for
  revenue, and costed labour plus expenses and cost lines for cost. Uncosted
  minutes and unconverted facts are surfaced; a row with unknown facts has a
  NULL margin, and a coarser margin is computed from summed revenue and cost
  with the summed unknown counters (never a plain sum of row margins).
- **Recurring revenue** uses the #527 effective-dated versions and movements,
  monthly-normalised with half-even math; an as-of MRR picks the latest
  version per contract and then applies the contract term. History starts at
  the coverage date.
- **Cohorts** use explicit client lifecycle start/churn events; reactivation
  adds a new active period without erasing the historical churn.
- **Windows:** current-state snapshots (team membership, client lifecycle,
  revenue coverage) are not narrowed by an implicit report window.

Access is RLS-scoped by organization. In-app financial marts additionally
require `reporting:view`, `invoicing:view` and `financial:read`; the prebuilt
`client_margin` route is the legacy exception that requires only
`reporting:view` and `invoicing:view`. Client lifecycle/cohort marts require
`reporting:view` and `clients:view`. Scheduled deliveries enforce the same
recipient gate at schedule save/update and again before every send. The
machine-readable manifest at `GET /api/report-catalog/datasets` exposes the
views, columns, measures, grain, coverage and metric definitions.
