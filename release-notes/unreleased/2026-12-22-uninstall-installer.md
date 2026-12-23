---
bump: minor
---

### Added

- Removing the installer app or release bundle leaves a Marula instance, its volumes and a running stack alone. scripts/uninstall-installer.sh prints a plan, removes only paths that carry Marula's identifier, and hands an instance purge to marula uninstall --purge.
