---
bump: patch
---

### Security

- WAL-G backups and WAL now require encryption at rest (libsodium, KMS client-side or S3 SSE); the backup runner and WAL archiver refuse to ship plaintext data.
