---
bump: patch
---

### Security

- When transport TLS is required, an active SMTP transport with SMTP_TLS_MODE=none is refused at service startup and at send time; set SMTP_TLS_MODE=starttls or implicit.
