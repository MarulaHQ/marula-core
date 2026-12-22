---
bump: minor
---

### Added

- Admins can see transport certificate health (CA and leaf expiry, fingerprints, verification, SAN drift, rollover and apply state) in Settings, with a dismissible admin notice that never hides a failure and lifecycle requests for renew, rotate, apply, CA rollover, backup and restore. A scoped, audited service-account API lets a management plane read the same status and request those operations, refusing actions when an external issuer owns key custody.
