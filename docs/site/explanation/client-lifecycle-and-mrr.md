---
description: "How Marula records an explicit client lifecycle, defines recurring revenue, normalises contract amounts and explains MRR movements with honest cutover rules."
---

# Client lifecycle and recurring-revenue history

> **Audience:** both — admins record churn and reactivation. Report authors
> read the lifecycle and MRR facts this page defines.

Two questions sit behind the analytics reports: *are we keeping our clients?*
and *what recurring revenue did we expect each month?* Answering them from
current rows alone would rewrite history every time a contract or client
changes. This page defines the explicit facts Marula keeps instead, what they
measure from, and how the pre-upgrade cutover is handled.

The read shapes are documented in
[the read-model catalog](../reference/read-model.md): `ops.v1_client_lifecycle`,
`ops.v1_client_lifecycle_events`, `ops.v1_contract_revenue_versions`,
`ops.v1_contract_revenue_movements`, and `ops.v1_contract_revenue_coverage`.

## Client lifecycle

A client is either **active** or **churned**. Every client has a lifecycle
start date and an append-only history of state changes. Existing clients were
backfilled as active with their start date taken from `created_at` in UTC. No
end date was invented for them.

- **Churn is an explicit act by a person.** Ending a contract, a quiet ticket
  queue, or a missed payment does not churn a client. A user with the client
  edit permission records the churn with an effective date and a required
  reason. The same transaction writes the lifecycle event, the audit row and
  the `client.churned` outbox event.
- **Reactivation starts a new active period.** Recording `active` appends a
  new event and clears the client row's current end date and reason. The past
  churn stays in the history, so cohorts can see both periods.
- **Dates are UTC calendar dates.** The effective date cannot precede the
  client's start date or the latest recorded lifecycle change, and cannot be
  in the future (today UTC is the latest date). The client row applies the
  latest event in the same transaction through a database trigger, so the
  current fields and the history cannot drift.
- **Ending a contract does not end a client.** If a client has no active
  contracts, the client record points that out and leaves the lifecycle action
  to a person. Archived sites are a separate concept and have no bearing on
  lifecycle.
- **API**: `GET /api/v1/clients/{id}/lifecycle` returns the current fields and
  event history. `POST /api/v1/clients/{id}/lifecycle` records the change.
  Reading uses `clients:view` and the client visibility rule. Changing uses
  `clients:edit`.

## What counts as recurring revenue

Recurring revenue comes from the contract model's **recurring**, **retainer**,
and **per-unit** contract types. Per-unit recurring is included: its period
amount is the unit price multiplied by the active units on its unit basis —
active client devices or organization users, matching the billing engine.

**Time-and-materials, fixed-fee, and per-incident contracts are not MRR.**
Their money appears as actual invoiced revenue through invoice lines whose kinds
distinguish them (`time_materials`, `fixed_fee`, `per_incident` and the other
billing kinds). Do not add those invoice kinds into an MRR measure.

Contract status maps to MRR as follows:

| Contract status | In MRR? | Meaning |
|---|---|---|
| `active` | yes | In force and included in the recurring-revenue fact. |
| `draft` | no | A fact is kept for history, but it is not included in MRR. |
| `ended` | no | The term ended. The fact stays in history. |
| `cancelled` | no | The agreement was cancelled. The fact stays in history. |

## Monthly normalisation and rounding

A version records the original currency, the per-period amount, the billing
frequency and the monthly-normalised amount. The monthly amount uses one
integer half-even rule and never a float:

```
monthly_minor = half_even(period_amount_minor × periods_per_year / 12)
```

`periods_per_year` is 52 for weekly, 12 for monthly, 4 for quarterly, 2 for
semiannual, and 1 for annual. Half-even means a tie rounds to the nearest even
integer, so `6 / 12` rounds to `0`, `18 / 12` rounds to `2`, and `30 / 12`
rounds to `2`. A quarterly amount of 30,000 minor units is 10,000 per month, and
a weekly amount of 3 minor units is 13 per month (`3 × 52 / 12 = 13`).

## Versions and movements

Every recurring-revenue contract has an append-only sequence of effective-dated
versions. Each version carries the contract type, contract status, included
flag, currency, billing frequency, per-period and monthly amounts, the
contract's effective window, the version's effective date, and the FX snapshot
fields described below.

A version is appended only when an MRR fact changes: the contract type, the
recurring amount, the status, the billing frequency, the currency, the
contract's effective window, the client attribution, or a per-unit price or
quantity. Edits such as the contract name, notes, purchase-order number or
rate cards change no MRR fact and append nothing. Moving a contract to another
client or changing the contract type between recurring-revenue types appends a
version so historical revenue stays attributed and the fact's type stays
current; when that edit changes nothing else, its movement is `other`. If the
same edit also changes the included monthly amount, the classifier labels it
`expansion` or `contraction`. For a per-unit contract the computed unit
quantity is part of the fact, so an update that recomputes a different
quantity appends a version even when the contract fields are unchanged.

Each new version is classified against the previous version of the same
contract, ordered by version number (which handles several edits on the same
day):

| Movement | When it applies |
|---|---|
| `new` | The first included version of a contract, including a draft becoming active for the first time, or a non-MRR contract entering MRR for the first time. |
| `expansion` | Both versions are included and the monthly amount increased in the same currency. |
| `contraction` | Both versions are included and the monthly amount decreased in the same currency. |
| `paused` | An included contract becomes a draft (excluded from MRR without ending). |
| `resumed` | A previously included contract returns to active from a draft, ended, or cancelled state, or from a non-MRR type. |
| `churned` | An included contract leaves MRR through `ended`, `cancelled`, or a type change away from MRR. |
| `other` | Baseline/opening versions, changes that leave MRR unchanged (a frequency or term window change, or a move that only changes attribution or contract type), currency switches between included versions, and transitions that do not fit a named movement. |

Backfilled opening versions are recorded as `origin = 'backfill'` with
`movement = 'other'` and no delta. They establish the cutover baseline and they
are not reported as new revenue.

### Effective dates

A live version's `version_effective_on` is the UTC date the change is recorded.
Contract edits are recorded forward and never rewrite earlier versions, so a
later version does not carry an earlier effective date. Several edits on one
day share that date and are ordered by `version_no`. The contract's own term
is carried separately as `contract_effective_from` and
`contract_effective_until`, so reports can tell when a contract was in force
independently of when Marula recorded the change.

For the fact in force on an as-of date, first select the highest version
recorded on or before that date for each contract, then test that selected
version's carried contract term against the date. Do not filter by term
before selecting the newest version; an older version would stand in for a
superseded term. Movement deltas follow `version_no`. A first live version is
measured against zero, while a backfilled opening version has no delta.

## Multi-currency and FX

Each version keeps the contract currency and amounts, plus the organization's
base currency at the time of recording. Conversion uses the existing FX
snapshot rule, never a re-conversion on read:

- A contract in the org base currency stores `base_monthly_amount_minor`
  equal to `monthly_amount_minor` and no FX rate fields.
- A foreign-currency version locks the effective rate through the existing
  snapshot path and stores `fx_rate_used`, `fx_rate_date` and `fx_source`
  alongside the base amount.
- When no rate is recorded, the version is still written. Its base amount is
  `NULL` and the read views mark it `unconverted`. It is never silently
  converted or included in a mixed-currency base total.
- The currency never changes on an existing version. A later rate does not
  change an earlier fact. The movement view's base delta is `NULL` when either
  side of the comparison is unconverted or recorded against a different org
  base currency. An organization cannot change its base currency while any
  recurring-revenue version exists, because the stored base amounts are frozen
  snapshots.

Reports must sum base amounts only from converted or base-currency rows, and
must surface unconverted rows separately. Summing mixed original currencies is
never valid.

## Backfill, cutover and coverage

When the migration upgrades an existing database, it writes:

- one opening `active` lifecycle event per existing client at that client's
  UTC creation date, with no end date.
- one opening revenue version per existing recurring, retainer, or per-unit
  contract at the **UTC date the migration runs** (the cutover date), with
  `origin = 'backfill'`, `movement = 'other'`, and no fabricated months before
  it. A foreign-currency opening version is stored as unconverted rather than
  inventing a historical rate.
- one `contract_revenue_coverage` row per existing organization with the same
  cutover date.

Reports read the coverage start from `ops.v1_contract_revenue_coverage` and
must show a coverage warning or partial-period note rather than pretending
history exists before that date. A new organization's coverage starts on the
UTC date its first revenue version is recorded.

## Where the facts are written

Lifecycle and revenue facts are appended in the same transaction as the
contract or client write that caused them, with an append-only database guard
refusing updates and non-cascade deletes. Churn and reactivation emit
`client.churned` or `client.reactivated` and write an audit row; the opening
event written on client creation or import accompanies the existing
`client.created` event. Revenue versions emit `contract.revenue_changed`.
All of them ride the existing transactional outbox.
