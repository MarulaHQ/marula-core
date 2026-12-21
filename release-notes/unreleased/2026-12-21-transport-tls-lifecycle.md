---
bump: minor
---

### Added

- marula tls status reports internal CA and leaf expiry, CA verification and SAN drift, and the doctor and update plan warn before a leaf expires or drifts.
- marula tls renew renews due or drifted leaves without replacing the root, from the installer's daily timer or cron entry. marula update reissues due or drifted leaves through the same rotation and does not commit a due CA rollover.
- marula tls rotate --apply stages a complete leaf generation, reloads or restarts each supported running service (PostgreSQL, PgBouncer and Valkey; pending services such as Garage are skipped), verifies the served certificate fingerprint, and attempts rollback when a service rejects the new leaf, reporting rollback failures; --dry-run names every action first.
- marula tls ca rotate --stage and --commit roll over the internal root with a dual-trust window, and marula tls backup and restore save and reinstate the CA pair through an encrypted passphrase-protected file.
