---
bump: minor
---

### Added

- Stock items, purchase orders, receipts and e-waste records accept weights in grams, kilograms or pounds. The organisation unit is set in Settings → General, an order can override it, and every weight is stored exactly so switching the unit never changes a recorded value.
- Weight-based landed-cost layers split on exact nanograms, so a charge lands the same in any display unit. Each allocation records the unit of its basis, and a reversal copies the original basis instead of recomputing it.
