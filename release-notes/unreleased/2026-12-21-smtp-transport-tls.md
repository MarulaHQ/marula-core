---
bump: minor
---

### Added

- Outbound mail can now go through SMTP relays with STARTTLS or implicit TLS. The client verifies the server certificate and hostname against your configured trust bundle and refuses plaintext when the selected mode requires TLS.
