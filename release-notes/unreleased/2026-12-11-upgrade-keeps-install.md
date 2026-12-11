---
bump: patch
---

### Fixed

- Upgrades keep the shape, image source, restart policy and every value an install already holds, while the new release's digests replace the images. A pooled install keeps its pooler, restarts it after a password change, and `marula doctor` checks the shape the install records.
- An update refuses a database password change the database would not follow, and uses image digests only from the release the signed manifest names.
