---
bump: minor
---

### Security

- Stored secrets now use envelope encryption with a per-object data key, and the at-rest key can be rotated with a previous-key window and `marula data rewrap-secrets` without downtime.
