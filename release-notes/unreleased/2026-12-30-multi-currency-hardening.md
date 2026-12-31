---
bump: minor
---

### Added

- Draft invoices now have an issue action that locks the FX rate once at issue, so foreign-currency quotes can be issued with a reproducible base-currency total.
- Credit notes carry their own immutable FX snapshot, inheriting the original invoice's rate when they correct it, and the invoice read models now expose base-currency amounts and FX snapshot columns for reporting.
- The client margin report counts unconverted credits and invoices without adding amounts in different currencies. The `ops.v1_client_margin` read model keeps each unconverted event's original amount and currency, and daily analytics count unconverted credits alongside invoices. Credit notes read their own locked FX snapshot, and margin stays unknown while unconverted revenue is present.
