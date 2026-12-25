---
bump: minor
---

### Added

- Recorded stock uses can be reversed from the stock ledger, stock board, ticket parts timeline and project money tab, with a recorded reason; an invoiced use points to a credit note instead.
- The physical credit-note endpoint now acts on the returned unit or lot when a line carries a physical disposition: it restocks sale stock at a chosen location, commissions the rental pool, holds for refurbishment, records a parts use or opens an e-waste intake. Each stock use can be credited once; a unit returned to sale stock can be consumed again and corrected against its new charge. The compatibility credit-note endpoint keeps recording financial lines only.
