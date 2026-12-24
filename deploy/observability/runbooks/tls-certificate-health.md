# An internal TLS certificate is expired, unverified or drifting

**Pages:** `MarulaTlsCertificateExpired`, `MarulaTlsCertificateVerificationFailed`
**Tickets:** `MarulaTlsCertificateRenewalWindow`, `MarulaTlsCertificateSanDrift`

## What the alerts mean

The worker reads the public certificate directory (`MARULA_TLS_PUBLIC_DIR`, the
key-free copy of `ca.crt` and the leaf certificates) and emits one
expiry/validity series per internal CA and leaf. The alerts cover
four failures:

- `MarulaTlsCertificateExpired` — `marula_tls_certificate_remaining_seconds`
  is zero or negative. A link using that certificate fails verification.
- `MarulaTlsCertificateRenewalWindow` — the shortest remaining lifetime is
  under 30 days (`DEFAULT_RENEW_WITHIN_DAYS`), so the next renewal should run
  before expiry.
- `MarulaTlsCertificateVerificationFailed` — a leaf does not verify against
  the active internal CA, or its certificate is unreadable or missing.
- `MarulaTlsCertificateSanDrift` — a leaf's SAN list differs from the shipped
  service inventory, usually after an upgrade adds a name.

The alerts are absent on a plaintext install because no certificate series are
emitted there. `marula.tls.status.failures` is the diagnostic rollup count. The
four alerts read the per-certificate series so the runbook can name the
certificate that failed.

## First three checks

1. Read the host status and the certificate that triggered:

   ```sh
   marula tls status --dir /srv/marula/tls --json
   ```

   The CA, leaf levels, expiry, verification and SAN drift are in one object.
   If the status command exits non-zero, the `problems` array names the leaf and
   `fix_command` prints the exact command to run.

2. Read the recent lifecycle audit:

   ```sh
   marula tls audit --dir /srv/marula/tls
   ```

   Every issuance, rotation, renewal, rollover and apply is appended to
   `audit.jsonl`. A failed apply with `rolled-back` below it means the old
   generation is serving. A failed apply without a rollback needs the renewal
   command run again. If a command prints `warning: audit trail not updated`,
   the certificate change completed but its receipt was not saved; repair the
   TLS directory and keep the existing file rather than repeating the completed
   rotation to recreate evidence.

3. Probe the internal links from the Compose network:

   ```sh
   deploy/tls/check-links.sh --env-file /srv/marula/marula.env
   ```

   Each enabled link performs a verified TLS handshake against the internal
   CA and checks the hybrid key-exchange group. Compare the reported
   `leaf_sha256` with that service's `leaves[].fingerprint_sha256` in
   `marula tls status --json`: the handshake alone would also accept a
   still-valid previous leaf. A link that fails while status is clean points
   at a service that has not loaded the new generation. A link that fails
   with a certificate error matches the status problem.

## Escape hatch

Reissue leaves inside the window or on drift/verification failure:

```sh
./marula tls renew --dir /srv/marula/tls --apply \
  --env-file /srv/marula/marula.env \
  --compose-file deploy/docker-compose.yml --project marula
```

For an expired root, stage and commit a replacement root instead. The root
cannot be renewed from itself:

```sh
marula tls ca rotate --stage --dir /srv/marula/tls
./marula tls rotate --dir /srv/marula/tls --apply \
  --env-file /srv/marula/marula.env \
  --compose-file deploy/docker-compose.yml --project marula
marula tls ca rotate --commit --force --dir /srv/marula/tls
./marula tls rotate --dir /srv/marula/tls --apply \
  --env-file /srv/marula/marula.env \
  --compose-file deploy/docker-compose.yml --project marula
```

The second apply after `--commit --force` is what replaces the dual-trust
bundle in service volumes with the new-root-only one; without it running
consumers still trust the retired root. Then re-run `marula tls status`,
`marula tls audit`, and `deploy/tls/check-links.sh`. If an apply failed and the rollback did not
restore the previous generation, follow the revocation and emergency
replacement page in `docs/site/how-to/tls-revocation.md`.

## Afterwards

The renewal schedule writes `renewal.json`. A repeated window alert after a
successful renewal means the scheduled runner did not execute or the worker is
reading a stale public certificate copy. Check `schedule.json`, the runner log and the
container mount before muting the alert.
