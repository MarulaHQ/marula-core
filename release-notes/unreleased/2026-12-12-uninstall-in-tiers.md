---
bump: minor
---

### Added

- You can remove an install with `marula uninstall`. It prints the plan and keeps your data by default. `--purge` takes a database dump and a copy of your settings first unless you pass `--no-backup`, then asks you to type confirmation, and removes only the containers and volumes whose Docker labels prove they belong to that install.
