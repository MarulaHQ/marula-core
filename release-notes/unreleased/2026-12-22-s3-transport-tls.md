---
bump: patch
---

### Security

- The S3 API in front of Garage now serves TLS 1.3 with post-quantum key exchange against the internal CA on new and upgraded installs, the application refuses a plaintext S3 endpoint when transport TLS is required, and backups verify the internal CA.
