---
bump: minor
---

### Added

- Workflows can act on tickets, boards, clients, assets, users, invoices and contracts, plus the whole organisation, with typed inputs, on-demand runs and side-effect-free simulation.
- Workflows can run on daily, weekly and monthly schedules in their own timezone, with per-subject scope, an idempotent slot ledger and missed slots skipped instead of replayed.
- Human tasks pause a run until an assigned person completes it with evidence or waives it with a reason; expiry follows the task's own fail, continue or error-route policy, and tasks have an inbox, overdue view and item-by-item iteration inside foreach workflows.
- Workflows declare deterministic or AI-augmented execution explicitly, with per-step AI evidence, typed AI refusals that can route to a fallback, and a coverage test that refuses executable nodes without an executor path.
