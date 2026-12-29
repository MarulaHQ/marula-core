# `ops.v1_contract_revenue_movements`

> Contract level **v1** · introduced 0279 (issue #527)
> Binding rules live on the [read-model index](../read-model.md).

One row per revenue version with its previous version on the same contract and
the deltas against it. It wraps [`ops.v1_contract_revenue_versions`](v1-contract-revenue-versions.md)
with `LAG` over `version_no`, so several edits on one day still form one
ordered chain.

## Columns (in contract order)

| # | Column | Type | Nullable | Notes |
|---|---|---|---|---|
| 1 | `version_id` | uuid | no | current version id |
| 2 | `org_id` | uuid | no | owning org (RLS seam) |
| 3 | `contract_id` | uuid | no | contract id |
| 4 | `client_id` | uuid | no | client id |
| 5 | `version_no` | integer | no | current version number |
| 6 | `origin` | text | no | `live` or `backfill` |
| 7 | `is_opening` | boolean | no | true for a backfill baseline |
| 8 | `movement` | text | no | classification against the previous version |
| 9 | `version_effective_on` | date | no | UTC date this version was recorded and applies from |
| 10 | `contract_type` | text | no | contract type at this version |
| 11 | `contract_status` | text | no | contract status at this version |
| 12 | `included` | boolean | no | included in MRR |
| 13 | `currency` | text | no | original currency |
| 14 | `billing_frequency` | text | yes | billing frequency |
| 15 | `period_amount_minor` | bigint | no | period amount |
| 16 | `monthly_amount_minor` | bigint | no | monthly normalised amount |
| 17 | `unit_price_minor` | bigint | yes | per-unit price |
| 18 | `unit_quantity` | bigint | yes | per-unit quantity |
| 19 | `mrr_amount_minor` | bigint | no | included monthly amount, else 0 |
| 20 | `base_currency` | text | no | org base currency |
| 21 | `base_monthly_amount_minor` | bigint | yes | base monthly amount, NULL when unconverted |
| 22 | `base_mrr_amount_minor` | bigint | yes | base MRR, 0 when excluded, NULL when included and unconverted |
| 23 | `fx_status` | text | no | `base`, `converted` or `unconverted` |
| 24 | `previous_version_id` | uuid | yes | previous version id, NULL on the first version |
| 25 | `previous_included` | boolean | yes | previous included flag |
| 26 | `previous_currency` | text | yes | previous currency |
| 27 | `previous_base_currency` | text | yes | base currency of the previous version, NULL on the first version |
| 28 | `previous_mrr_amount_minor` | bigint | yes | previous included monthly amount |
| 29 | `previous_base_mrr_amount_minor` | bigint | yes | previous base MRR, NULL when previous was unconverted |
| 30 | `delta_mrr_amount_minor` | bigint | yes | original-currency MRR delta, NULL for opening versions or currency switches |
| 31 | `delta_base_mrr_amount_minor` | bigint | yes | base-currency MRR delta, NULL when either side is unconverted, the base currency differs, or for opening versions |

## Semantics

- `delta_*` is the current MRR minus the previous MRR. Excluded versions count
  as zero. Removing positive included MRR produces a negative delta; removing
  zero MRR produces zero.
- Opening backfill rows have NULL deltas and `movement = 'other'`. They are the
  baseline, not new revenue. A first live version has no previous row, so its
  delta is measured against zero: it equals the version's own included MRR,
  and its base delta is that base MRR (NULL when included but unconverted).
- `delta_mrr_amount_minor` compares only the same currency, so a currency
  switch leaves it NULL. Movement classification is separate: a switch between
  two included versions is `other`, while a switch that also changes inclusion
  keeps that transition's label (`churned`, `paused`, `new`, or `resumed`).
  `delta_base_mrr_amount_minor` is NULL when either side has no locked base
  amount or the versions were recorded against different org base currencies
  (`previous_base_currency <> base_currency`). Never sum a NULL delta as zero
  when it means unconverted or rebased.
- Movements follow `version_no`, the recorded sequence, not effective date.
  For the fact in force on a date, use the as-of selection on
  [`ops.v1_contract_revenue_versions`](v1-contract-revenue-versions.md).
- Counts and sums for a report should filter `movement` and exclude
  `is_opening` where the movement breakdown is meant to explain change.

## Example

```sql
SELECT movement, COUNT(*) AS versions,
       SUM(delta_base_mrr_amount_minor) FILTER (WHERE delta_base_mrr_amount_minor IS NOT NULL) AS base_delta,
       COUNT(*) FILTER (WHERE delta_base_mrr_amount_minor IS NULL AND NOT is_opening) AS unresolved
FROM ops.v1_contract_revenue_movements
WHERE org_id = $1 AND NOT is_opening AND version_effective_on >= $2
GROUP BY movement
ORDER BY movement;
```
