---
bump: patch
---

### Fixed

- A declined payment now keeps the HTTP status in `error.code` and reports the typed decline under `error.decline_code`, so a client that branches on the status no longer sees "card_declined" where it expected 409.
