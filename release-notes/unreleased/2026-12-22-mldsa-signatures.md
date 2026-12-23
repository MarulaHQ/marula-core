---
bump: minor
---

### Security

- Release checksums, the update manifest and plugin catalogs can now carry a second ML-DSA-65 post-quantum signature, verified by `marula artifact verify`, `marula update` and plugin-host while the existing Ed25519 signature stays accepted.
