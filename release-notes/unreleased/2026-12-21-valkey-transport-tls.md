---
bump: patch
---

### Security

- Valkey connections now use TLS 1.3 with post-quantum key exchange against the internal CA on new and upgraded installs, and the application refuses a plaintext cache URL when transport TLS is required.
