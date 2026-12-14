---
bump: patch
---

### Fixed

- A tenant installed from the chart now starts its database, mounts its local object store, and points the console at the tenant's own address instead of localhost.
- The demo reseed accepts the documented force flag and reports the reason when a reseed fails.
