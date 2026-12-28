---
bump: patch
---

### Fixed

- Starting the worker on a Helm install no longer drives Postgres out of memory: the worker now reaches core-api when only the main API URL is configured, paces a failed embedding re-index pass instead of retrying in a tight loop, backs off when Valkey rejects writes, and the chart keeps Valkey's streams and consumer groups on a persistent volume across pod replacements.
- Restoring Postgres now reconciles the retained Valkey event stream from the backup's recovery point instead of discarding unfinished pre-backup deliveries, and a worker that cannot create its event consumer groups refuses to start rather than skipping events.
- The Postgres chart and Compose service allow time for crash recovery after an external kill (such as an out-of-memory kill with exit 137) before probes act, while keeping the termination reason visible to the operator.
