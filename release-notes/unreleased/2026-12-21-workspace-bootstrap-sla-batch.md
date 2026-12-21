---
bump: minor
---

### Added

- The workspace shell loads in one snapshot that reports an ETag, so a later refresh in the same session can revalidate with a 304 instead of downloading every setting, board and counter again.
- Ticket lists read all visible SLA countdowns in one batched request, and the client directory in the workspace snapshot is paginated and bounded while custom fields stay with the page read.
