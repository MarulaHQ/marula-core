---
bump: minor
---

### Added

- Admins can see transport certificate health (CA and leaf expiry, fingerprints, verification, SAN drift, rollover and apply state) in Settings from a redacted host-written snapshot, with a dismissible admin notice that never hides a failure and audited requests that return the host command for each lifecycle action. A scoped service-account API lets a management plane read the same status and request those host operations, refusing actions when an external issuer owns key custody.
