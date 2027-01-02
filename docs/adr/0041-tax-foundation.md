# ADR 0041 — Tax foundation: stored document facts and an offline table engine

**Status:** Accepted · 2026-12-31
**Scope:** tax profiles, registrations, nexus, exemptions, tax codes, versioned
effective-dated rate/rule releases and the deterministic calculation engine
for the approved offline markets.

## Context

Invoicing v1 drew a deliberate boundary: invoices carried no tax and totals
were line sums (migration 0036). That boundary assumed tax would always be
computed by the accounting system. The approved amendment changes the boundary
for document tax facts while keeping ledger posting, returns, remittance and
statutory e-invoicing clearance outside Core.

Tax determination needs facts Core owns: the seller's legal profile and
registrations, nexus, the customer's location and tax IDs, exemptions, the
product or service tax code and an effective-dated rate and rule release at
the tax point. It also needs deterministic arithmetic that never uses floats
or a live rate lookup.

## Decision

- **Tax is a stored fact on Core documents.** Quotes, invoices and credit
  notes record what was charged, why, in which currency and under which rule
  release. Issued documents carry immutable snapshots and corrections are new
  documents. Wiring those snapshots into the document tables is #530. This ADR
  and the tax foundation establish the boundary and the engine.
- **The boundary stays narrow.** Core does not post a general ledger, file or
  remit returns, classify an org's supplies, or provide tax advice. Statutory
  e-invoicing clearance is a separate provider concern. Procurement input tax
  is #532.
- **Offline market scope for 0.10:** EU VAT with B2B reverse charge, UK VAT,
  Australia GST, New Zealand GST, Canada GST/HST with provincial components,
  and South Africa VAT (15%, ZAR, zero-rated and exempt treatments). No US
  state or local rate database is bundled. Operators enter manual rates or use
  a commercial provider adapter later. Every bundled rule/rate row carries
  source notes, an effective date and an operator-must-verify posture.
- **`TableTaxProvider` is deterministic, zero-network and AI-free.** It uses
  integer minor units (`Money`) and exact integer/rational arithmetic. It
  handles exclusive and inclusive pricing plus parallel and compound
  components. Treatments stay distinct for standard, reduced, zero, exempt,
  reverse-charge and outside-scope supplies. It also handles exemptions,
  rounding policy with an explicit adjustment, effective dating at the tax
  point and credit-note negatives. A missing fact yields named `needs_review`
  reasons instead of a guess. The `TaxProvider` trait is the public contract
  #531 can externalize. No external provider ships in this issue.
- **Arithmetic is ported, not floated.** The Rust `billing` crate
  (`hupe1980/billing` 0.21.0, MIT OR Apache-2.0, EN 16931 invoice arithmetic)
  was spiked against Marula's integer-minor `Money`. The verdict is to port
  its documented EN 16931 arithmetic and selected conformance vectors into
  `core-domain`, not to depend on the crate. Adopted rules from the crate: tax
  rounding under BR-CO-17, half-even rounding, allocating net shares in a
  gross group by largest remainder, and negating a credit note from its
  source. Rounding groups stay rule-scoped (rule id, treatment and pricing
  mode), and the gross-group split is the crate's documented rule, not a
  requirement of the standard. Not adopted: the crate dependency,
  `rust_decimal` and its second money type.
  Vectors live in `crates/core-domain/src/tax/conformance.rs` with the crate's
  MIT/Apache attribution; `Money` remains the only money type.
- **Starter data is copied, never mutated.** Starter releases and tax-code
  templates are code-owned reference data. An org copies one into its own
  draft release. Published releases are immutable, and corrections create a
  new release or effective-dated row.

## Consequences

- Core can configure and preview tax deterministically without a network or
  vendor, and #530 can consume the resulting assessment shapes.
- Tax IDs are sensitive: read-only callers see masked values, and raw values
  never enter logs, timelines, audit details or event payloads.
- Commercial tax providers remain optional adapters on the public contract.
  Filing, remittance, returns and e-invoicing clearance stay outside Core.
- Rate and rule content is operator-verifiable data, not legal advice, and is
  subject to the external review tracked for the GA compliance milestone.
