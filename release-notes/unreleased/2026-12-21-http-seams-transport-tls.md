---
bump: patch
---

### Security

- The internal links between core-api, the worker, the local model runtime and the OTLP collector now use TLS 1.3 with post-quantum key exchange against the internal CA on new and upgraded installs. The OTLP exporter verifies the collector certificate with a dedicated HTTPS client that adds the internal CA to the public roots, and the application refuses a plaintext internal URL when transport TLS is required.
