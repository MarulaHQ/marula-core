---
description: "Tables, fields, endpoints and provider contract for the Marula Core tax foundation."
---

# Tax foundation reference

> **Audience:** admin — tax configuration and reference data.

## Tables

- `orgs`: legal profile fields (`legal_name`, address lines and locality,
  `legal_country`, `tax_contact_email`).
- `tax_registrations`: org-scoped, effective-dated registrations.
- `tax_nexus`: org-scoped nexus records with review dates (`review_on`,
  `next_review_on`) and no effective-date fields.
- `client_tax_profiles`, `vendor_tax_profiles`: legal name, address, tax ID
  type/value/normalized/validation status/source/timestamp and default sale
  tax code or vendor treatment.
- `tax_exemptions`: client, jurisdiction, scope, type, certificate number,
  dates, status (`recorded`, `verified`, `expired`, `revoked`), verification
  and void fields. Append/void only. Certificate evidence is an attachment
  (`kind = tax_exemption`) behind the scan gate.
- `tax_codes`, `tax_code_mappings`: org vocabulary and provider/accounting
  mappings. Codes retire, never delete.
- `tax_table_releases`, `tax_rules`, `tax_rates`: versioned releases with
  canonical content hash. Rules carry jurisdiction, customer type, requested or
  resulting treatment, priority, effective dates and place-of-supply data.
  rates carry authority, level, component order, base kind (`net` or
  `net_plus_prior`), `rate_e8` parts per 1e8, effective dates and rounding
  policy. Published releases and children are immutable.
- `tax_org_settings`: selected published release per org.
- `catalog_items`: nullable `default_sale_tax_code_id` and
  `pricing_behavior` (`exclusive` or `inclusive`, with null meaning inherit). The legacy
  `taxable` boolean remains readable.

Every table is org-scoped with RLS. Tax IDs and certificate numbers are masked
for `tax:read`-only callers and never enter logs, audit detail, timelines or
event payloads.

## Assessments and statuses

`TaxAssessment` returns per-line and per-jurisdiction breakdowns, totals,
`rounding_adjustment`, `legal_mentions`, `missing_facts`, provenance
(provider, release id and hash) and status `final`, `estimated` or
`needs_review`. Missing facts include missing rules/rates, seller registration
or nexus, customer tax ID for reverse charge, and missing or unverified
exemption certificates. Treatments remain distinct: `standard`, `reduced`,
`zero`, `exempt`, `reverse_charge` and `outside_scope`.

## Offline tax IDs

Offline validators cover EU VAT member-state formats, GB VAT, AU ABN, NZ GST
(IRD) and NZBN format, CA business/GST numbers and ZA VAT. Validation stores a
fact (status, normalized value, source, timestamp). It does not call a
registry. Online VIES/HMRC verification is separate.

## API and plugin seam

JSON endpoints under `/api/v1/tax/` expose org profile, registrations, nexus,
client/vendor profiles, exemptions and attachments, codes and mappings,
starter releases/codes, draft/publish/activate/retire releases, validation,
and a no-mutation `POST /api/v1/tax/calculate`. Mutations use the instant-first
idempotency/version envelope, audit rows and `tax.*` events.

`core_domain::tax::TaxProvider` is the async trait seam (RPITIT, dyn-free,
mirroring `FxRateProvider`). `TableTaxProvider` is the built-in deterministic
implementation. Provider implementations use the same request and assessment
contract. The EN 16931 conformance vectors in
`crates/core-domain/src/tax/conformance.rs` are adapted from the
`hupe1980/billing` crate (MIT OR Apache-2.0, version 0.21.0); see ADR 0041 for
the spike verdict.
