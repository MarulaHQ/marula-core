---
bump: patch
---

### Fixed

- The API reference no longer advertises a nullable body for `POST /api/v1/auth/refresh` and `POST /api/v1/auth/logout`. The body is optional: leave it out to use the session cookie. A literal `null` was always rejected, so a generated client that followed the old document no longer sends one.
