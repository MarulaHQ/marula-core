---
bump: patch
---

### Fixed

- The API reference now lists the 401 every authenticated route can return, the 415 a non-JSON body gets, and the real bounds and allowed values on query parameters, so code generated from the document sees the statuses it will actually receive.
- Password and name limits now count characters rather than bytes, so an accented name is not treated as longer than it is.
