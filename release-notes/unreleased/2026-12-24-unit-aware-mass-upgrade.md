---
bump: minor
---

### Changed

- Upgrading rewrites the landed-cost allocation table under an exclusive lock while filling exact nanogram bases; on a large ledger, schedule a maintenance window. The previous weight columns stay for one release generation so a rollback still reads the database.
