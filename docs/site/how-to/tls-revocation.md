---
description: "Replace a compromised or expiring transport TLS certificate, rotate the internal root, and run a drill that proves metrics, probes and audit records end to end."
---

# Revoke or replace a transport TLS certificate

> **Audience:** site — you run a self-hosted Marula box and own its certificate authority and TLS files.

Marula's internal PKI is one root CA that signs one short-lived leaf per
service. Leaves last 90 days and the root lasts ten years. There is no certificate
revocation list or OCSP responder in this stack, and mTLS between services is
not shipped yet. Every leaf authenticates a server to a client, not a client to
a server. Revocation therefore means **stop trusting the old material and issue
replacement material**:

- an expired, unreadable or drifted **leaf** is replaced by reissuing the leaves
  from the existing root and reloading the services
- a leaked **leaf key** is replaced by issuing leaves from a new root and
  retiring the old root's trust, because a reissued leaf from the same root
  leaves the old leaf valid until it expires
- a leaked, expiring or suspect **root key** is replaced by a staged root
  rollover with a dual-trust overlap
- no intermediate CA is issued today. The root signs leaves directly, so
  replacing the issuing hierarchy means replacing the root

This page is the emergency procedure and the drill that proves the replacement
was observable. Day-to-day status, renewal and rollover details live in
[Keep the transport TLS certificates healthy](tls-lifecycle.md).

## Prerequisites

- The unpacked release directory and `$TLS_DIR` resolved from `marula.env`.
- The private backup or the old CA key kept offline until the replacement is
  verified. Neither is copied into a service volume.
- The service env file (`$INSTALL/marula.env`) and `deploy/docker-compose.yml`.

```sh
INSTALL=/srv/marula
TLS_DIR="$(sed -n 's/^MARULA_TLS_DIR=//p' "$INSTALL/marula.env")"
TLS_DIR="${TLS_DIR:-$INSTALL/tls}"
```

## Decide what must be replaced

Ask which secret an attacker holds before running anything:

| Compromised or failing | Replace | Command family |
|---|---|---|
| A leaf certificate expired, unreadable or drifted | Every leaf from the existing root | `marula tls rotate` / `marula tls renew` |
| Leaf key leaked or copied to another system | Every leaf from a new root, then retire the old root | `marula tls ca rotate --stage` then `--commit` |
| Root key leaked, or the root is expired | New root with dual trust, then all leaves | staged rollover flow below |
| Root key cannot be trusted at all | New root immediately, accepting a short outage on links that pin the old root | `--replace-root` after staging the replacement, then rotate and re-apply |

Leaves are short-lived on purpose: the 90-day lifetime makes an unused or
forgotten leaf expire instead of remaining valid forever, and the installer
schedules a daily `marula tls renew --within 30 --apply`. A leaf that is inside
the 30-day window is refreshed by that schedule. A leaf that has expired or
drifted is reissued immediately below rather than waiting for the window.

## Reissue leaves for expiry or drift

Reissuing every leaf from the existing root does not revoke a leaked leaf key:
clients that verify the internal root keep accepting the old leaf until its
`not_after` date. For a leaked leaf key, replace the root instead, as described
in [Replace a root](#replace-a-root-including-an-emergency-cutover).

Use `rotate --apply` to reissue leaves that are expired, unreadable or drifted.
One command stages a complete new generation, copies it through the
per-service one-shots, reloads or restarts each service, proves the new leaf
fingerprint, and rolls the previous generation back if any step fails.

```sh
./marula tls rotate --dir "$TLS_DIR" --apply \
  --env-file "$INSTALL/marula.env" \
  --compose-file deploy/docker-compose.yml --project marula
```

`marula tls renew --apply` is the same apply path, but it only reissues when a
leaf is due, missing, expired, unverified or drifted. Use `renew` when the
leaf is inside the renewal window or failing a health check; use `rotate` to
reissue every leaf immediately for expiry or drift.

Confirm three things before calling the replacement finished:

```sh
marula tls status --dir "$TLS_DIR" --json
marula tls audit --dir "$TLS_DIR"
deploy/tls/check-links.sh --env-file "$INSTALL/marula.env" --json
```

The status must show fresh `not_after` dates, verification against the active
root and no SAN drift. The audit trail must end in a successful `rotate` and
`apply` row with the new generation and root fingerprint. Every enabled link in
the probe output must report the hybrid `X25519MLKEM768` handshake and a
`leaf_sha256` matching that service's `leaves[].fingerprint_sha256` in the
status JSON; the probe's hostname/trust verification alone would also accept a
still-valid previous leaf.

Outside clients that verified the old leaf learn the new fingerprint from
`marula tls status`. Any client pinning the old leaf must be updated.

## Replace a root, including an emergency cutover

A root replacement uses a dual-trust window so old leaves and new leaves both
verify while services are reloaded:

1. **Stage** a new root. The active `ca.crt` and `bundle.crt` now carry the new
   root first and the old root second, and new leaves are issued from the new
   root:

   ```sh
   marula tls ca rotate --stage --dir "$TLS_DIR"
   ```

2. **Distribute the dual-trust `ca.crt`** to outside clients that verify the
   internal leaf. They trust both roots during the overlap.

3. **Apply** the staged generation to every running service:

   ```sh
   ./marula tls rotate --dir "$TLS_DIR" --apply \
     --env-file "$INSTALL/marula.env" \
     --compose-file deploy/docker-compose.yml --project marula
   ```

4. **Commit** the rollover. Commit refuses until every inventory leaf verifies
   under the new root and matches its SANs. Use `--force` for an emergency
   cutover that cannot wait for the overlap date:

   ```sh
   marula tls ca rotate --commit --force --dir "$TLS_DIR"
   ```

   Commit removes the old root from the host `ca.crt` and `bundle.crt` and keeps
   the dual-trust generation only for rollback.

5. **Apply again** so every service volume replaces the dual-trust bundle with
   the new-root-only file and reloads:

   ```sh
   ./marula tls rotate --dir "$TLS_DIR" --apply \
     --env-file "$INSTALL/marula.env" \
     --compose-file deploy/docker-compose.yml --project marula
   ```

6. **Retire the old trust**. Give outside clients the new-root-only `ca.crt`.
   Destroy old offline backups of the old root key and write a fresh encrypted
   backup with the new pair:

   ```sh
   MARULA_TLS_BACKUP_PASSPHRASE=... \
     ./marula tls backup --dir "$TLS_DIR" --out /secure-offline/ca-backup.json
   ```

   Reissue any external credential or client certificate that trusted the old
   root for authentication. The public reverse-proxy certificate in
   [Reverse proxy & TLS](../reference/reverse-proxy-tls.md) is a separate
   trust chain and does not change here.

If the root key itself leaked and you cannot wait for the overlap at all,
`marula tls rotate --dir "$TLS_DIR" --apply` after `--commit --force` is the
emergency cutover. Services that still hold the old dual-trust bundle fail
until the apply restarts them. Run the link probes immediately afterwards.

## Short-lived certificates and tomorrow's mTLS

The shipped design keeps the blast radius small before mTLS exists:

- leaves live 90 days (`LEAF_VALIDITY_DAYS`), so an untracked key expires
- the daily renewal reissues inside the 30-day window and never replaces the
  root
- the root lives ten years (`CA_VALIDITY_DAYS`) and changes only through the
  staged rollover

If your policy requires a shorter leaf lifetime than 90 days, change
`LEAF_VALIDITY_DAYS` in `crates/core-tls/src/cert.rs`, rebuild the release
binary, and run `marula tls rotate --apply`. Nothing else in the deployment
hard-codes the lifetime. The renewal schedule must run at least twice inside
the window you choose.

When client-certificate mTLS is added later, removing a client certificate's
trust or reissuing it from a new root is the revocation act. Until then, a
leaked server leaf key is contained by replacing the root and retiring the old
trust; reissuing leaves from the same root only refreshes expiry or drift.

## Rotation drill: watch metrics, probes and audit end to end

Run the host-only drill first. It needs no Docker and proves the certificate
generation and the audit trail:

```sh
DRILL="$(mktemp -d "${TMPDIR:-/tmp}/marula-tls-drill.XXXXXX")"
trap 'rm -rf "$DRILL"' EXIT
./marula tls init --dir "$DRILL/tls"
./marula tls rotate --dir "$DRILL/tls"
./marula tls status --json --dir "$DRILL/tls"
./marula tls audit --dir "$DRILL/tls"
```

Expect the status JSON to report `ca.present` and every leaf `verifies_against_ca`
with `drift: false`. The audit output shows an `issue` row and a `rotate` row,
each with a generation and the root SHA-256 fingerprint, and no key material.

Now run the live drill against a running stack:

1. Record the current generation and a pre-drill probe result:

   ```sh
   ./marula tls status --dir "$TLS_DIR" --json
   deploy/tls/check-links.sh --env-file "$INSTALL/marula.env" --json
   ```

2. Rotate and apply the leaves from the existing root, exercising the same
   apply path a routine leaf replacement uses:

   ```sh
   ./marula tls rotate --dir "$TLS_DIR" --apply \
     --env-file "$INSTALL/marula.env" \
     --compose-file deploy/docker-compose.yml --project marula
   ```

3. Read the audit row that the apply wrote:

   ```sh
   ./marula tls audit --dir "$TLS_DIR" | tail -n 3
   ```

   The last rows sequence `rotate`, then `apply` with `ok`. A failure shows
   `apply failed` followed by `rollback` and the restored generation. The audit
   JSONL file is `$TLS_DIR/audit.jsonl`. Every row is safe metadata and can be
   read by an operator or a management-plane seam with
   `marula tls audit --json`.

4. Re-run `deploy/tls/check-links.sh --env-file "$INSTALL/marula.env" --json`
   and confirm every enabled internal link still negotiates
   `X25519MLKEM768`, verifies the new leaf, and reports a `leaf_sha256` equal
   to the service's `leaves[].fingerprint_sha256` from `marula tls status
   --json`. Each probe is a real TLS handshake over the internal trust bundle,
   not a port check, and it sends no credentials.

5. With the observability profile running, query the certificate metrics. The
   worker reads the public certificate copy mounted at
   `/etc/marula/tls-public` (`MARULA_TLS_PUBLIC_DIR`) and emits:

   ```promql
   marula_tls_certificate_remaining_seconds
   marula_tls_certificate_valid
   marula_tls_certificate_verified
   marula_tls_certificate_san_drift
   ```

   After a successful rotation `remaining_seconds` jumps to roughly 90 days for
   every leaf, `valid` and `verified` are `1` for the CA and every leaf, and
   `san_drift` is `0`. `marula_tls_certificate_expiry_timestamp_seconds` and
   `marula_tls_certificate_san_drift_names` are available for dashboards.
   `marula_tls_status_failures` is zero.

6. For a root rollover drill, repeat the staged flow above, then check that
   the status reports the committed fingerprint, the audit has `ca-stage`,
   `apply`, `ca-commit` and the final `apply` rows, and the probes still pass
   after the new-root-only bundle replaces the dual-trust copy.

The alert rules that page on these series and the first three checks for a
failed certificate are in
[TLS certificate health](../../../deploy/observability/runbooks/tls-certificate-health.md).
