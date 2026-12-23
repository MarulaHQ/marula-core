---
bump: patch
---

### Security

- When transport TLS is required, an SMTP transport with SMTP_TLS_MODE=none is refused at service startup for the global transport and at send time for every send, including workspace-selected SMTP; set SMTP_TLS_MODE=starttls or implicit and SMTP_TLS_CA for a private trust bundle.
