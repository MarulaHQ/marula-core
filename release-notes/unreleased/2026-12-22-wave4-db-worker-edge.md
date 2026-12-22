---
bump: patch
---

### Changed

- Single-node installs keep a bounded prepared-statement cache by default, while pooled deployments keep it off; a read-only reporting replica can now take report load off the primary.
- The worker job queue wakes on a database notification instead of polling every 500 ms, with a five-second backstop when the listener is unavailable.
- The edge proxies API traffic to core-api over HTTP/2 so several dashboard tabs share upstream connections, and SSE streams stay incremental.
