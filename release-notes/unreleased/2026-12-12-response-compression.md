---
bump: patch
---

### Changed

- API responses are compressed when the client asks for it, so lists, reports and search load faster on a slow link.
- A request that refuses every content encoding the API can produce is now answered before the action runs, instead of reporting a failed status after the change had already landed.
