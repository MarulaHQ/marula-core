---
bump: patch
---

### Security

- Postgres and PgBouncer now refuse plaintext connections on installs with transport TLS enabled, and the API and worker refuse to start when a database URL would connect without encryption.
