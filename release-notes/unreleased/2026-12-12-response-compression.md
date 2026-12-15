---
bump: patch
---

### Changed

- API responses are compressed when the client asks for it, so lists, reports and search load faster on a slow link. Downloads that are already compressed, and event streams that a compressor would delay, are left as they are.
- A request that refuses every content encoding the API can produce is now answered before the action runs, instead of reporting a failed status after the change had already landed.
