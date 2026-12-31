# ADR 0002 — Multi-currency: transaction currency is the fact, conversion is a snapshot

**Status:** Accepted · 2026-08-30
**Scope:** money handling across all modules (time costs, expenses, inventory,
quotes/invoices, payments) and FX rate data

## Context

MSPs transact across currencies at different moments: a USD-based org pays a
ZAR contractor monthly, buys inventory in GBP on date X, and reconciles
everything against the books on a third date. The foundation already exists.
`Money` (core-domain) is integer minor units plus an ISO 4217 code, and it
refuses cross-currency arithmetic (`CurrencyMismatch`), forbids floats, and
rounds percentages half-even. Contracts already carry a `currency` column
(migration 0029). The open question was where **conversion** lives.

Options considered:

1. Single base-currency columns everywhere, with the original currency
   dropped at entry.
2. Convert lazily on read, using a live rate service.
3. Store the transaction currency plus an **immutable conversion snapshot**
   taken at the transaction's lock moment, with rates themselves kept as
   append-only data.

Constraints from doctrine and reality:

- Reconciliation with the books (QBO/Xero sync) needs reproducible history:
  "what USD was this GBP receipt" must give the same answer forever, even if
  rate data is corrected later.
- Standalone-first: the core cannot require a rate service. Manual entry is
  the "none" mode (mirroring `CompletionProvider` against the commercial
  managed router).
- The PSA is not an accounting program: no general ledger and no FX
  revaluation (realized/unrealized gain-loss belongs to the books). Tax is an
  intended document-fact boundary computed by the deterministic tax foundation
  (ADR 0041); document tax snapshots arrive with document integration, while
  ledger posting, filing, remittance and statutory e-invoicing clearance stay
  outside Core.
- Facts vs judgment is a first-class split. The core records deterministic
  facts, and intelligence layers explain on top.

## Decision

Option 3.

- **Org base currency.** Each org has exactly one base (reporting) currency,
  set at creation and changeable only with a full re-snapshot.
- **Transaction currency is stored, always.** Every money-bearing column uses
  `Money`, and nothing is stored "in base only".
- **`fx_rates` is append-only data**: (base, quote, as_of_date, rate, source,
  captured_at). Corrections add new rows, and history is never rewritten.
- **Conversion snapshots at five named lock moments** (expense/purchase
  entry, invoice issue, time-entry costing, inventory receipt, payment
  settlement) store `fx_rate_used`, `fx_rate_date`, `fx_source`, and the
  base-currency amount. Snapshots are immutable once written. Reports sum
  base amounts from snapshots, and they never re-convert. Summing mixed
  original currencies is a type error, not a warning.
- **`FxRateProvider` is a core adapter trait.** The built-in provider is
  manual entry; managed daily feeds are commercial or community bundles on
  the trait (ECB/OFX/OpenExchangeRates-class sources).
- **Currency vocabulary is the versioned ISO 4217 table.** `CurrencyCode`
  validates against the pinned table in `core-domain`. Non-ISO codes are
  refused with a typed error, and four-decimal fund codes (`CLF`, `UYW`) are
  not invoiceable document currencies. Persisted codes remain uppercase
  three-letter ISO codes. Existing documents keep their stored amounts and
  codes without retroactive conversion.
- **Draft invoices lock at issue.** Accepted quotes convert to a draft with no
  FX snapshot. Issuing the draft validates the document and locks one
  invoice-level and line-level snapshot through `fx::lock_snapshot`.
  Base-currency invoices keep NULL snapshots, and missing rate coverage fails
  closed with a typed refusal. Drafts remain voidable before issue.
- **Credits inherit the original snapshot.** A credit note correcting a
  foreign-currency invoice copies that invoice's locked rate, rate date and
  source and computes line base amounts pro rata with half-even rounding.
  Applying a credit never resolves a fresh rate. A free-standing credit in a
  foreign currency requires an explicit source rate. Assuming 1:1 is
  refused.
- **Conversion is explicit, never implicit.** One core-domain conversion
  operation, direction-stated, rounding pinned to half-even (consistent with
  `Money::percent`), and no implicit conversion in the type system, API, or
  UI.
- **The FX deliverable to the books is a reconciliation read model**:
  original amount, rate, source/date, base equivalent, sync target.
  Realized/unrealized gain-loss stays in the accounting system, and the
  product states this boundary so nobody expects revaluation from a PSA.

## Consequences

- The currency-aware schema lands with the money foundation's first
  deliverable, because retrofitting after invoices ship would be brutal.
- Multi-currency invoicing, the managed daily FX feed, and landed-cost
  allocation are **paid-tier features** riding this schema. Self-hosters
  keep manual rates and still get reproducible snapshots.
- Landed cost v1 allocates cost components across units by value only, and
  weight/volume/duty-recovery allocation stays out of scope until there is a
  design partner that needs it.
