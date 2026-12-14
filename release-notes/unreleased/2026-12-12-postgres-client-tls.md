---
bump: patch
---

### Security

- Database connections now verify the server against the install's own certificate authority and use TLS 1.3 with the hybrid X25519MLKEM768 key exchange, including the connection through the pooler.
