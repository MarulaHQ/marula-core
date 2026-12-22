---
bump: patch
---

### Security

- Valkey now serves TLS only when transport TLS is on: plaintext connections are refused, the container health check verifies the server against the internal CA, and the stack refuses a plaintext cache URL at boot when transport TLS is required.
- The optional GlitchTip service in the observability profile connects to Postgres and Valkey with the internal CA when those transport switches are on.
