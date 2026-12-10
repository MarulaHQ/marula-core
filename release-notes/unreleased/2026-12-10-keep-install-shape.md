---
bump: minor
---

### Added

- `marula update --set NAME=value` changes one value during an update and keeps every other value the install holds.

### Fixed

- Upgrades keep the shape, image source, restart policy and every value an install already holds, while the new release's digests replace the images. A pooled install keeps its pooler, and `marula doctor` checks the shape the install records.
