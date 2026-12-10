---
bump: patch
---

### Fixed

- A hosted tenant can size its database, cache and local object store from its class quota; the chart no longer renders a 20Gi database claim and a fixed 10Gi object-store claim into a namespace that does not permit them.
