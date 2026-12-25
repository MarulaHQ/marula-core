---
bump: minor
---

### Changed

- Upgrading rewrites the landed-cost allocation table under an exclusive lock while filling exact nanogram bases; on a large ledger, schedule a maintenance window. The previous weight columns stay for one release generation so a rollback still reads the database.

Bills posted before the upgrade have no recorded receipt coverage snapshot and cover no receipt lines, so their existing project recharges remain in spend; bills recorded after the upgrade snapshot the receipt lines present when the amount is set.
