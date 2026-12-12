---
bump: minor
---

### Added

- A broken install can repair itself: `marula repair` restores missing generated files, starts services that are down and runs the doctor, without changing a value or deleting data. A file you edited is reported, not overwritten, unless you ask for a restore from a backup.
