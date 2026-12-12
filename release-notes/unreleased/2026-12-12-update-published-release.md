---
bump: minor
---

### Added

- marula update applies a published release end to end: it reads the release's signed release.json for the new version and image digests, and `--release <unpacked release directory>` points it at the compose files and digests to run. A registry install pulls the new images instead of building them, `--check` quotes the advisories the release fixes, and a signature that does not verify stops before anything is written.
- The signature is read from release.json.sig beside the document when --signature is not passed, so the file the release page carries is the one the check verifies.
