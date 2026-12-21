---
bump: patch
---

### Security

- The TLS copy one-shots mount only a staging directory with the CA certificate and service leaves, so no container that copies leaves can read the CA private key, and service volumes swap certificate and key together as one generation.
