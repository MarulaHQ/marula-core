# `ops.v1_contract_revenue_versions`

> Contract level **v1** · introduced 0279 (issue #527)
> Binding rules live on the [read-model index](../read-model.md).

One row per immutable, effective-dated recurring-revenue contract version.
Recurring, retainer and per-unit contracts produce versions; a contract that
leaves MRR gets a closing version carrying its new non-MRR type.

## Columns (in contract order)

| # | Column | Type | Nullable | Notes |
|---|---|---|---|---|
| 1 | `id` | uuid | no | version id (PK of this view) |
| 2 | `org_id` | uuid | no | owning org (RLS seam) |
| 3 | `contract_id` | uuid | no | contract the version belongs to |
| 4 | `client_id` | uuid | no | client at the time of the version |
| 5 | `version_no` | integer | no | 1-based sequence per contract, also orders same-day edits |
| 6 | `origin` | text | no | `live` or `backfill` |
| 7 | `is_opening` | boolean | no | true for a migration backfill opening version |
| 8 | `movement` | text | no | `new`, `expansion`, `contraction`, `paused`, `resumed`, `churned`, `other` |
| 9 | `contract_type` | text | no | contract type at this version |
| 10 | `contract_status` | text | no | `draft`, `active`, `ended`, `cancelled` |
| 11 | `included` | boolean | no | true when the version is active recurring revenue |
| 12 | `currency` | text | no | original contract currency |
| 13 | `billing_frequency` | text | yes | weekly, monthly, quarterly, semiannual, annual |
| 14 | `period_amount_minor` | bigint | no | original-currency amount per billing period |
| 15 | `monthly_amount_minor` | bigint | no | half-even monthly-normalised amount in the original currency |
| 16 | `unit_price_minor` | bigint | yes | per-unit contract's unit price |
| 17 | `unit_quantity` | bigint | yes | per-unit contract's observed quantity (active devices or org users) |
| 18 | `contract_effective_from` | date | no | contract term start |
| 19 | `contract_effective_until` | date | yes | contract term end, NULL = open-ended |
| 20 | `version_effective_on` | date | no | UTC date this version was recorded and applies from (cutover for backfill) |
| 21 | `base_currency` | text | no | org base currency when recorded |
| 22 | `base_monthly_amount_minor` | bigint | yes | base-currency monthly amount via locked FX snapshot, NULL = unconverted |
| 23 | `fx_rate_used` | numeric(24,12) | yes | fact→base rate locked for this version |
| 24 | `fx_rate_date` | date | yes | rate date locked |
| 25 | `fx_source` | text | yes | rate source (`manual` for the built-in book) |
| 26 | `recorded_at` | timestamptz | no | when the version was appended |
| 27 | `recorded_by` | uuid | yes | user who appended the version, NULL for backfill |
| 28 | `mrr_amount_minor` | bigint | no | `monthly_amount_minor` when included, else 0 |
| 29 | `base_mrr_amount_minor` | bigint | yes | base value when included, 0 when excluded, NULL when included but unconverted |
| 30 | `fx_status` | text | no | `base`, `converted` or `unconverted` |

## Semantics

- Money is integer minor units. Monthly normalisation uses one half-even rule
  (`period × periods_per_year / 12`, weekly = 52, monthly = 12, quarterly = 4,
  semiannual = 2, annual = 1) and never floats.
- `included` is true only for active recurring, retainer, and per-unit
  contracts. Draft, ended and cancelled versions stay in history but carry
  zero MRR.
- An opening backfill version is `origin = 'backfill'`, `movement = 'other'`,
  effective on the migration's UTC cutover date. Non-base-currency backfill
  rows are stored unconverted rather than inventing historical rates.
- Rows are append-only, and base amounts are never re-converted on read. Never sum
  `mrr_amount_minor` across mixed original currencies or across all version rows
  (superseded versions stay in history); select the latest version per contract
  as of the date first, and surface `fx_status = 'unconverted'` rows instead of
  dropping them silently.
- Coverage start per org is in
  [`ops.v1_contract_revenue_coverage`](v1-contract-revenue-coverage.md).

## As-of selection

Live versions are recorded on the UTC date of the write, so a later version
never carries an earlier effective date; several edits on one day share a date
and are ordered by `version_no`. The contract's own term is separate. First
select the highest `version_no` per contract recorded on or before the as-of
date, then test that selected version's contract window against the date. Do
not filter by term before choosing the newest version: an older version would
stand in for a superseded term.

```sql
WITH latest AS (
  SELECT DISTINCT ON (contract_id)
         contract_id, version_no, version_effective_on, contract_effective_from,
         contract_effective_until, included, mrr_amount_minor,
         base_mrr_amount_minor, fx_status
  FROM ops.v1_contract_revenue_versions
  WHERE org_id = $1 AND version_effective_on <= $2
  ORDER BY contract_id, version_no DESC
)
SELECT *
FROM latest
WHERE contract_effective_from <= $2
  AND (contract_effective_until IS NULL OR contract_effective_until >= $2);
```

## Example

```sql
SELECT version_effective_on, contract_status, included,
       currency, mrr_amount_minor, base_mrr_amount_minor, fx_status
FROM ops.v1_contract_revenue_versions
WHERE org_id = $1 AND version_effective_on >= $2
ORDER BY version_effective_on, contract_id, version_no;
```
