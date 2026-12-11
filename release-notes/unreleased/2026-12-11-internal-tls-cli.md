---
bump: minor
---

### Added

- New `marula tls` commands generate the internal certificate authority and per-service certificates that later releases use to encrypt connections between Marula's own services, rotate those certificates without replacing the root, and probe a live endpoint to confirm it uses post-quantum key exchange.
