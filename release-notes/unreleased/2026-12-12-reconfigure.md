---
bump: minor
---

### Added

- An installed Marula can change its values without reinstalling. `marula reconfigure` shows a diff of what changes, what restarts or is removed, and when each value takes effect, backs the environment file up, and refuses the changes that would not work: a value of the wrong kind, an owner password on an existing volume, a secret the file no longer holds, or a file that was edited while you were reading the plan. A start that fails partway is recoverable: the next `--apply` recreates the services it touched from the values on disk before it reports the install verified. A pooled install that rotates a database password reloads PgBouncer with it before the start waits on pooled clients.
