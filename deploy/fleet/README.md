# deploy/fleet — fleet certificate reference

Reference configuration and offline tools for issuing Marula's internal
transport certificates in a fleet: an offline root held by a KMS or hardware
store, one online intermediate per cluster or cell, and 24-hour leaves that
reach workloads in the same `/etc/marula/tls` layout a single-host install
uses.

The design and operator procedures are documented in:

- [The certificate lifecycle contract](../../docs/site/explanation/certificate-lifecycle-contract.md)
  — artifact paths, bundle order, SAN inventory, reload/apply semantics,
  and key custody.
- [Fleet certificate issuance reference](../../docs/site/reference/fleet-certificate-issuance.md)
  — issuance flow, Kubernetes delivery, staged rollover, and issuer restore.
- [Helm reference](../helm/README.md) — the chart side of the shared Secret
  and reload contract.
- [Keep the transport TLS certificates healthy](../../docs/site/how-to/tls-lifecycle.md)
  and [Watch your self-hosted services](../../docs/site/how-to/admin-self-host-services.md)
  — single-host operator and admin surfaces.

The files here are reference material. A production issuer keeps the offline
root and the online intermediate in the KMS or HSM your platform provides, and
the `step-ca` template paths are adjusted to that store. The checks generate
throwaway keys under a temporary directory and never write into this checkout.

## Files

| Path | Purpose |
|---|---|
| `contract.json` | Layout, bundle order, lifetimes, reload map, and key-custody rules |
| `san-inventory.json` | SAN inventory data checked against `crates/core-tls/src/cert.rs` |
| `step-ca/ca.template.json` | Online intermediate `ca.json` template with the `marula-leaf` ACME provisioner. Add the `fleet-ops` JWK provisioner with `step ca provisioner add` |
| `k8s/issuer.yaml` | Cert-manager `ClusterIssuer` signing from the issuer-only intermediate Secret for every inventory SAN |
| `k8s/certificates.yaml` | Cert-manager `Certificate` resources with exact SANs and 24-hour TTL |
| `render-tls-material.py` | Validates issued leaves, renders the contract directory, emits the Kubernetes Secret YAML |
| `backup-issuer.sh` | Encrypted backup of `config/ca.json`, `certs/*.crt`, and `secrets/intermediate.key` |
| `restore-issuer.sh` | Validates and restores an issuer backup into an empty step-ca directory |
| `check-fleet.sh` | Offline self-test: inventory sync, renderer, staged rollover, backup and restore |

## Validate offline

`python3` and the `openssl` CLI are the only requirements. The check opens no
socket, needs no cluster, and leaves both the checkout and your issuer
directories untouched.

```sh
deploy/fleet/check-fleet.sh
```

It proves the SAN inventory equals the `SERVICES` table, the contract and
manifests carry the 24-hour TTL and exact names, the renderer produces the
contract layout with public roots first and `ca.key` absent, a staged rollover
keeps both roots trusted during the overlap and rejects old-root leaves after
commit, and an encrypted issuer backup restores into a clean directory and
re-issues every leaf into the same shape.

## Render contract material

```sh
deploy/fleet/render-tls-material.py \
  --inventory deploy/fleet/san-inventory.json \
  --public-roots /secure/public-roots.pem \
  --root /etc/step-ca/certs/root.crt \
  --leaves-dir /secure/leaves \
  --out /secure/material/staging \
  --secret-out /secure/material/secret.yaml \
  --secret-name marula-fleet-tls \
  --namespace marula
```

`--out` must be a fresh directory. The renderer refuses a leaf whose SAN set
does not equal the inventory, a key that does not match its leaf, a chain that
does not verify under `ca.crt`, a bundle whose public roots and internal roots
are out of order, and any `ca.key`. Leaf keys are written `0600`, certificates
`0644`, the directory `0700`, and the Secret YAML `0600`. Add
`--previous-root path/to/old-root.crt` during a staged rollover. The new root
is listed first and the previous root second in `ca.crt` and `bundle.crt`.

Re-check a delivered directory without changing it:

```sh
deploy/fleet/render-tls-material.py \
  --inventory deploy/fleet/san-inventory.json \
  --public-roots /secure/public-roots.pem \
  --check /secure/material/staging
```

## Back up and restore the issuer

The scripts expect the step-ca directory layout:

```text
/etc/step-ca/config/ca.json
/etc/step-ca/certs/root.crt
/etc/step-ca/certs/intermediate.crt
/etc/step-ca/secrets/intermediate.key
```

```sh
export MARULA_FLEET_BACKUP_PASSPHRASE='a long passphrase stored offline'
# If secrets/intermediate.key is encrypted, also export
# MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE='the intermediate key passphrase'
deploy/fleet/backup-issuer.sh \
  --issuer-dir /etc/step-ca \
  --out /secure/offline/issuer-backup.enc
unset MARULA_FLEET_BACKUP_PASSPHRASE MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE

MARULA_FLEET_BACKUP_PASSPHRASE='a long passphrase stored offline' \
MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE='the intermediate key passphrase' \
  deploy/fleet/restore-issuer.sh \
  --input /secure/offline/issuer-backup.enc \
  --issuer-dir /etc/step-ca
```

Supply `MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE` to restore as well when the
archived `intermediate.key` is encrypted. Omit it for an unencrypted key.
The backup verifies the intermediate chain and key match, encrypts with
AES-256-CBC and PBKDF2, writes mode `0600`, and refuses to overwrite an
existing archive. It accepts an encrypted `intermediate.key` when
`MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE` is set and preserves the encrypted
key bytes. An unencrypted key needs no extra variable. The restore refuses a
wrong passphrase, a damaged archive, an unexpected entry, a broken chain, a
key mismatch, and a non-empty target. It writes only after validation and
keeps `intermediate.key` at `0600`. When
the intermediate key lives in a KMS or HSM, restore the provider key and
access policy instead of a file, and preserve the root signing capability the
same way.

The issuer KMS/HSM backup, root ceremony, restore drill, and rollover
procedure are in the
[fleet certificate issuance reference](../../docs/site/reference/fleet-certificate-issuance.md).
