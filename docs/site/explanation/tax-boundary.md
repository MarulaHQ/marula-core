---
description: "What Marula Core computes and stores for tax, which markets have bundled starter rules, and where the boundary with accounting and filing stays."
---

# Tax boundary and offline market scope

Marula Core ships a deterministic table engine for a defined set of offline
markets. Tax is a stored, immutable document fact on Core's own quotes,
invoices and credit notes once document integration consumes the engine; it is
not a general ledger, a filing service or a tax adviser.

## What Core owns

- The organisation's legal profile, tax registrations and nexus records.
- Client and vendor tax profiles, tax IDs (validated offline by format and
  checksum; NZBN by format only), default treatments and exemption
  certificates.
- Org-owned tax codes, mappings and versioned, effective-dated rule and rate
  releases. Published releases are immutable. Corrections create a new release
  or effective-dated row.
- The deterministic `TableTaxProvider` engine and preview assessments. It uses
  integer minor units and handles exclusive and inclusive prices plus parallel
  and compound components. Treatments stay distinct and exemptions are
  recorded. Rounding adjustments are explicit, and a missing fact yields
  `needs_review` instead of a guess.

Starter releases cover EU VAT (including B2B reverse charge), UK VAT,
Australia GST, New Zealand GST, Canada GST/HST with provincial components and
South Africa VAT at 15% in ZAR. Every starter row carries a source note and an
operator-must-verify posture. No US state or local rate data is bundled;
manual rates or a later provider adapter are the route there.

## What stays outside Core

- Ledger posting and chart-of-accounts treatment.
- Tax returns, filing, remittance and withholding.
- Statutory e-invoicing clearance and certification.
- Legal classification or tax advice about an org's supplies.
- AI-generated calculations or a live network lookup inside the calculation.

Quotes, invoices and credit notes carry immutable tax snapshots once the
document integration consumes the engine. Until then the foundation's admin
settings and preview calculation are available without changing document
totals. See [the tax schema reference](../reference/tax-schemas.md) and
[configure tax](../how-to/admin-tax-configuration.md).
