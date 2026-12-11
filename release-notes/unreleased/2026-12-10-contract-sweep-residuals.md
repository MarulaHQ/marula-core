---
bump: patch
---

### Fixed

- Request schemas now state the rules the handlers already enforced: required names and identifiers refuse blank values, closed vocabularies publish their values (webhook transports, dedupe modes, grantable MCP capabilities, plugin source kinds, project pod surfaces), settings fields publish their bounds and length caps, and a quiet-hours window publishes its HH:MM shape.
- Mutating endpoints that carry an idempotency key document the 409 they answer for a reused key or a stale version, and operations whose acceptance rule reads stored state, a provider list or a byte count publish that rule as a documented precondition with its status.
- A request whose value the store refuses answers 422 instead of 500 or a misleading 409, where the database error reaches the API's error mapping: a JSON string with U+0000, a value outside a column's allowed set, and a foreign key naming a missing row. A failure the data layer turns into its own conflict still answers 409.
- POST /api/templates documents the template it returns, not the project blueprint that shared its schema name.
