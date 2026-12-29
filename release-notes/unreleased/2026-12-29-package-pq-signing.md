---
bump: minor
---

### Security

- apt and dnf repositories now publish post-quantum ML-DSA-87+Ed448 signatures beside the classic GPG signatures, and each new RPM gets a detached post-quantum signature beside its classic GPG signature while RPM 6 clients that trust only the classic key continue to verify updates.
