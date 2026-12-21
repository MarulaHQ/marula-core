---
bump: patch
---

### Fixed

- An install or update retries once when the registry fails to serve an image, and a failed pull names the image it could not fetch instead of the last few Compose lines.
