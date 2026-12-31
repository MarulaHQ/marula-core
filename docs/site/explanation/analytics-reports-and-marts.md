---
description: "Why the analytics reports, saved reports, dashboards and BI exports read the same ops.v1_* marts, and why they warn instead of guessing."
---

# How analytics reports and marts fit together

> **Audience:** both — report readers, report authors and BI consumers.

The four business analytics reports, the saved report builder, dashboard cards
and the BI dataset API read the same versioned `ops.v1_*` views. None of them
stores its own copy of utilisation, recurring revenue, profitability or cohort
facts. This page explains why the layer is shaped that way and what the blanks
and warnings in the reports mean.

## One metric definition, several readers

The marts under `ops.v1_*` hold the facts and the metric rules in one place.
They cover utilisation capacity and activity. They also hold invoice and
credit facts and payment events, plus costed and uncosted labour,
recurring-revenue versions and movements, and client lifecycle months. The
rules are written in
[Analytics metric definitions](../reference/analytics-metrics.md).

Every screen is a read over those views:

- `/reports/analytics` gives the four specialised reports their own endpoints
  and shapes because trends, variance, margin and cohort matrices do not fit
  one generic table spec.
- The saved report builder and dashboard widgets use ordinary report
  definitions over the same view slugs. The read-only analytics page links to
  that builder, and a saved definition can carry a card pinned on a dashboard.
- The dataset API pages and exports the same catalog rows for a BI tool, using
  the same column catalog and view gates.
- Scheduled email digests and dashboards re-check the viewer's gate before
  showing or sending rows.

If each surface re-derived utilisation or MRR, the same month could disagree
between an in-app chart and a BI export. Keeping one mart definition means a
report, a saved definition, a dashboard card and a dataset export share the
same numbers and the same coverage caveats.

## Why blanks and warnings replace guesses

The marts record what is known and name what is not:

- With no availability calendar or an invalid timezone, a day is
  `no_calendar` or `timezone_missing` with zero expected minutes. The
  utilisation report warns about those users instead of treating them as fully
  available.
- With no resolvable cost rate, labour minutes are `uncosted`, not priced at
  zero. Expenses and cost lines without a locked FX snapshot are `unconverted`.
  A profitability group with any of those facts has a blank margin and a
  count, so a missing cost never looks like healthy margin.
- Client grouping has no expected minutes because capacity belongs to a
  person, not a client. The report shows time by client without inventing a
  client capacity denominator.
- Expected MRR is a month-end snapshot of effective-dated contract versions,
  actual is invoiced recurring revenue and collected is payments received.
  They answer different questions, so they are separate columns rather than
  one blended number. Variance stays blank when a month is not covered by
  recurring-revenue history or contains unconverted rows.
- Cohorts follow explicit lifecycle events. Reactivation adds a new active
  period without erasing the earlier churn month, and a client with no
  recurring contract still counts in retention while contributing no MRR.

The pre-upgrade cutover is part of the data. Recurring-revenue history starts
at the coverage date recorded by `ops.v1_contract_revenue_coverage`. Months
before it are marked pre-coverage and never fabricated. Read
[Client lifecycle and recurring revenue](client-lifecycle-and-mrr.md) for the
lifecycle and MRR rules behind the dates.

## Access is part of the same contract

The mart views are `security_invoker` views scoped by organization RLS. In-app
access adds the report gates: `reporting:view` on every route,
`invoicing:view` and `financial:read` on financial marts, and `clients:view` on
client lifecycle and cohort marts. The churn cohort report needs both the
clients gate and the financial gate because it returns recurring revenue.

Restricted clients are excluded for every caller except owners and admins. A
non-manager's utilisation rows are self-scoped. The dataset API is the machine
surface and maps keys onto the same checks: `analytics:read` covers
non-financial datasets and `analytics:financial:read` adds the financial pair.
A key holding only `analytics:read` receives a `403` on a financial dataset
rather than a filtered total. The report endpoints beside the dataset feed stay
interactive-only and do not accept machine keys.

## Why BI tools pull instead of Marula pushing

The BI connection API mints a scoped, read-only API key for a target such as
Metabase, Superset or Power BI. Marula stores no vendor credentials and offers
no raw SQL proxy. The tool pulls JSON, CSV or NDJSON pages from the dataset API
with the scoped key. Configuration holds only non-secret target notes. The raw
key is returned once at creation or rotation, the linked key is revoked on
rotation or deletion, every dataset read is audited, and every connection
change is audited.

That keeps the trust boundary in one place: the same catalog, row-level
restrictions and gates apply to an interactive viewer and to a BI job. The
trade-off is that a BI tool needs a scheduled pull for each dataset it wants
to hold. There is no push connector or stored vendor secret to leak.

## Where to read next

- [Read the business analytics reports](../how-to/analytics-reports.md) for the
  page, filters, warnings and drill-downs.
- [Connect a BI tool to analytics datasets](../how-to/admin-bi-export.md) for
  the connection lifecycle and pull recipes.
- [BI dataset API reference](../reference/analytics-datasets.md) for endpoints,
  parameters, formats and headers.
