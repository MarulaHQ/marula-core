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
| 2 | `version_id` | uuid | no | current version id |
| 3 | `org_id` | uuid | no | owning org (RLS seam) |
| 4 | `contract_id` | uuid | no | contract id |
| 5 | `client_id` | uuid | no | client id |
| 6 | `version_no` | integer | no | current version number |
| 7 | `origin` | text | no | `live` or `backfill` |
| 8 | `is_opening` | boolean | no | true for a backfill baseline |
| 9 | `movement` | text | no | classification against the previous version |
| 10 | `version_effective_on` | date | no | UTC date this version applies from |
| 11 | `contract_type` | text | no | contract type at this version |
| 12 | `contract_status` | text | no | contract status at this version |
| 13 | `included` | boolean | no | included in MRR |
| 14 | `currency` | text | no | original currency |
| 15 | `billing_frequency` | text | yes | billing frequency |
| 16 | `period_amount_minor` | bigint | no | period amount |
| 17 | `monthly_amount_minor` | bigint | no | monthly normalised amount |
| 18 | `unit_price_minor` | bigint | yes | per-unit price |
| 19 | `unit_quantity` | bigint | yes | per-unit quantity |
| 20 | `mrr_amount_minor` | bigint | no | included monthly amount, else 0 |
| 21 | `base_currency` | text | no | org base currency |
| 22 | `base_monthly_amount_minor` | bigint | yes | base monthly amount, NULL when unconverted |
| 23 | `base_mrr_amount_minor` | bigint | yes | base MRR, 0 when excluded, NULL when included and unconverted |
| 24 | `fx_status` | text | no | `base`, `converted` or `unconverted` |
| 25 | `previous_version_id` | uuid | yes | previous version id, NULL on the first version |
| 26 | `previous_included` | boolean | yes | previous included flag |
| 27 | `previous_currency` | text | yes | previous currency |
| 28 | `previous_base_currency` | text | yes | base currency of the previous version, NULL on the first version |
| 29 | `previous_mrr_amount_minor` | bigint | yes | previous included monthly amount |
| 30 | `previous_base_mrr_amount_minor` | bigint | yes | previous base MRR, NULL when previous was unconverted |
| 31 | `delta_mrr_amount_minor` | bigint | yes | original-currency MRR delta, NULL for opening versions, first versions or currency switches |
| 32 | `delta_base_mrr_amount_minor` | bigint | yes | base-currency MRR delta, NULL when either side is unconverted, the base currency differs, or for opening/first versions |

## Semantics

- `delta_*` is the current MRR minus the previous MRR. Excluded versions count
  as zero. This means a churn has a negative delta and a pause has a negative
  delta of the paused amount.
- Opening backfill rows have NULL deltas and `movement = 'other'`. They are the
  baseline, not new revenue. First live versions also have NULL deltas.
- `delta_mrr_amount_minor` compares only the same currency. A currency switch
  leaves it NULL and classifies as `other`. `delta_base_mrr_amount_minor` is
  NULL when either side has no locked base amount or the versions were recorded
  against different org base currencies (`previous_base_currency <>
  base_currency`). Never sum a NULL delta as zero when it means unconverted or
  rebased.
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
