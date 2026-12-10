---
bump: patch
---

### Fixed

- Request schemas now state the rules the handlers already enforced: required names and identifiers refuse blank values, closed vocabularies publish their values (webhook transports, dedupe modes, grantable MCP capabilities, plugin source kinds, project pod surfaces), settings fields publish their bounds and length caps, and a quiet-hours window publishes its HH:MM shape.
- Mutating endpoints that carry an idempotency key document the 409 they answer for a reused key or a stale version, and operations whose acceptance rule reads stored state, a provider list or a byte count publish that rule as a documented precondition with its status.
- A request carrying a value the database cannot store answers 422 instead of 500 or a misleading 409, so a JSON string with U+0000, a value outside a column's allowed set, and a reference to a record that does not exist all name what to change.
- POST /api/templates documents the template it returns, not the project blueprint that shared its schema name.
