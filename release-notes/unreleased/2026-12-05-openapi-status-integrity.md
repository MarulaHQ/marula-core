---
bump: patch
---

### Fixed

- The API reference now lists the 401 every authenticated route can return, the 415 a non-JSON body gets, and the real bounds and allowed values on query parameters, so code generated from the document sees the statuses it will actually receive.
- Password and name limits count characters rather than bytes, so a password made of accented letters or an emoji is measured the way a person counts it.
