---
bump: minor
---

### Added

- The ticket list accepts `fields=summary` for lean rows with embedded client and assignee names, and the web ledger uses it, loading faster and omitting the message body and custom-field values unless `include=fields` asks for them. The full default row is deprecated and will change to the summary projection no earlier than version 1.0.
