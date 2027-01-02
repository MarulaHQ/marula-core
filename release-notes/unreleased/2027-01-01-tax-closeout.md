---
bump: patch
---

### Fixed

- Tax preview calculations on several inclusive-priced lines now allocate each gross group's net total using each line's exact net quota, so any rounding residual lands on the line with the largest exact-net remainder.
