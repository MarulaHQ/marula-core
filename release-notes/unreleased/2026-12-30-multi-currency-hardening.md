---
bump: minor
---

### Added

- Draft invoices now have an issue action that locks the FX rate once at issue, so foreign-currency quotes can be issued with a reproducible base-currency total.
- Credit notes carry their own immutable FX snapshot, inheriting the original invoice's rate when they correct it, and the invoice read models now expose base-currency amounts and FX snapshot columns for reporting.
- Client margin and analytics reports read each credit note's own locked FX snapshot, expose unconverted invoice amounts and their currency, and leave margin unknown while unconverted revenue is present.
