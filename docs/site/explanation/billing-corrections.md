---
description: "An issued invoice is a record of what happened, not a draft that can be tidied up later."
---

# Billing corrections, and where tax lives

> **Audience:** both — admins decide how a bill gets corrected, staff see
> the result on the invoice and in the portal.

An issued invoice is a record of what happened, not a draft that can be
tidied up later. That single decision is why every correction in Marula
billing is a new document instead of an edit, and why an issued document's tax
snapshot follows the same rule once document integration ships. Both fall out
of the same boundary, so they are worth stating in one place.

> [!NOTE]
> A correction appends a new document. Nothing rewrites an issued invoice in
> place, and a tax snapshot is written once and never rewritten. Until
> document tax integration ships, invoices carry no tax breakdown.

## Corrections are additive

Once a run issues, its lines are fixed. A run is a snapshot of the
numbers the engine evaluated for that window, and the snapshot is what
the client received. Editing it would mean the document no longer says
what was sent.

So the paths forward are all forward:

- **Credit notes** derive from the invoice and live in their own
  lifecycle. Applying or refunding one leaves a usage trail, and voiding
  one is a recorded state on the note. A credit correcting a foreign invoice
  inherits that invoice's locked FX snapshot. A free-standing foreign credit
  carries an explicit source rate. Applying a credit uses the credit's own
  locked snapshot, never a fresh rate over an older document, and the
  snapshot is never rewritten by apply, refund or void.
- **Physical credits** name what happened to the returned unit: sale-stock
  restock, pool commission, refurbishment hold, parts use or e-waste custody.
  The credit line and its movement or custody record cite each other. When the
  charge was already invoiced, the corrected invoice line is cited too. A
  physical credit made before an invoice exists has no invoice line to cite
  and retires the charge from the invoicing feed. Each stock use can be
  credited once, while a unit returned to sale stock can be consumed again and
  corrected against its new charge. A physical credit cannot be voided after
  its disposition.
- **Voiding** an issued invoice is a recorded state, not a deletion.
- **Collections** advance through a ladder (current → reminder sent →
  payment overdue → final notice → in collections). Each step needs a
  note, and the ladder never rewinds.

The same reasoning runs through the rest of the billing model, and the
shape is the same everywhere: keep the original, add the correction.

| Instead of | Marula does |
|---|---|
| Editing a time entry's minutes to lower a bill | an additive adjustment row, signed, with a reason |
| Editing an invoiced entry at all | refuse with 409, and keep the row visible and labelled locked |
| Rewriting a service credit that has been applied | refuse. Issue a new credit |
| Deleting a change order that a run billed | mark it billed, with the invoice that consumed it |
| Re-running a window that overlaps an issued run | allow it, warn about the overlap, keep both on record |
| Deleting a time category | retire it, and leave the entries keyed to its slug |

Verification is the one place a number can still move, and it is narrow
on purpose. An adjustment requires a reason and can only lower the bill.
Raising minutes is refused, because raising a bill is an edit to the
entry rather than a review decision. Every action writes an audit row
naming the actor, the moment, and the before and after.

## What "verified" means, and what it does not

A sign-off records that a person looked at a window and attested to three
things: every entry dispositioned, zero unclassified entries, preview
read. The server re-derives all three inside the writing transaction, so
the attestation cannot drift from the state it describes.

It stays evidence, not a lock. A run over an unverified window still
issues. The difference is that the sign-off is claimed by the run that
covers it, which turns "was this period checked, and by whom?" into one
lookup instead of an archaeology project.

## Where tax sits now

Marula Core treats tax as a stored, immutable document fact on its own
documents. Document integration stamps those snapshots separately; ledger
posting, returns, remittance and statutory e-invoicing clearance stay with the
accounting system and specialist providers.

- The tax foundation owns the organisation's legal profile and registrations,
  its nexus records and the client and vendor tax profiles. It also owns
  exemption certificates, tax codes and versioned effective-dated releases.
  Its deterministic table engine calculates exclusive or inclusive prices,
  multi-jurisdiction components, exemptions and reverse charge with integer
  arithmetic.
- Quotes, invoices and credit notes will stamp an immutable tax snapshot when
  document integration consumes the engine. Until that integration ships, the
  foundation's admin surface and preview calculation are available without
  changing document totals.
- The purchase-order number remains a print reference, not a tax field.

The agreement shapes that produce invoice lines are in
[contract relationship types](contract-relationship-types.md), the tax
boundary is in [the tax boundary](tax-boundary.md), and the data model is in
the [billing schema reference](../reference/billing-schemas.md) and the
[tax schema reference](../reference/tax-schemas.md). The task paths are
[verifying a period](../how-to/admin-billing-verification.md),
[pricing a contract](../how-to/admin-contract-types.md) and
[configuring tax](../how-to/admin-tax-configuration.md).

## The reason this is boring on purpose

Every mechanism above trades convenience for a trail an auditor can
follow without trusting anybody's memory: who approved the entry, who
adjusted it and why, who signed the window, which run consumed a block
balance, which invoice applied a credit. The cost is that fixing a
mistake takes a document instead of a keystroke. That is the trade, and
it is deliberate.
