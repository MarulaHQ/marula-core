---
description: "Reference design for fleet internal TLS: offline root, per-cluster online intermediate, short-lived leaves, rollover with dual trust, and issuer restore."
---

# Fleet certificate issuance reference

> **Audience:** site — you run or host Marula and own its certificate material.

This page is the reference design for issuing, distributing, rolling over, and
recovering Marula's internal transport certificates in a fleet. It builds on
the [certificate lifecycle contract](../explanation/certificate-lifecycle-contract.md),
so every target still receives `ca.crt`, `bundle.crt`, and one
`<service>.crt`/`<service>.key` pair per inventory entry under
`/etc/marula/tls`. A single-host install and a fleet differ in who holds the
root and how material arrives. The application code and its paths do not
change.

The runnable reference files live in
[`deploy/fleet/`](../../../deploy/fleet/README.md). The offline check for them
is `deploy/fleet/check-fleet.sh`. It needs `python3` and `openssl`, opens no
socket, and runs no cluster.

## Reference files

| Path | Purpose |
|---|---|
| `deploy/fleet/contract.json` | Machine-readable layout, bundle order, lifetimes, reload map, and key-custody rules |
| `deploy/fleet/san-inventory.json` | SAN inventory data for the nine leaf identities, checked against `crates/core-tls/src/cert.rs` |
| `deploy/fleet/step-ca/ca.template.json` | Online intermediate configuration for step-ca with the `marula-leaf` ACME provisioner and a 24-hour TTL; the operator JWK provisioner is added by command |
| `deploy/fleet/k8s/issuer.yaml` | Cert-manager `ClusterIssuer` that signs from the issuer-only intermediate Secret and supports every inventory SAN |
| `deploy/fleet/k8s/certificates.yaml` | One cert-manager `Certificate` per inventory service, with exact SANs and the 24-hour leaf TTL |
| `deploy/fleet/render-tls-material.py` | Validates issued leaves, renders the contract directory, and emits the Kubernetes Secret YAML |
| `deploy/fleet/backup-issuer.sh` | Encrypted backup of the issuer directory with chain and key-match validation |
| `deploy/fleet/restore-issuer.sh` | Restores into an empty directory, refuses a wrong passphrase or damaged payload, and keeps the intermediate key private |
| `deploy/fleet/check-fleet.sh` | Offline self-test for layout, inventory drift, rollover, backup and restore |

## Trust hierarchy and lifetimes

Each tenant or trust domain has its own root. It is not shared across tenants.

| Tier | Holder | Lifetime | Key location | Signs |
|---|---|---|---|---|
| Offline root | Offline ceremony or KMS/HSM | 3650 days | Non-exportable KMS/HSM key, or offline encrypted key in a hardware-backed store | Per-cluster or per-cell online intermediates |
| Online intermediate | Fleet issuer for one cluster or cell | 90 days | Issuer KMS/HSM or issuer-only encrypted key file | Short-lived service leaves |
| Service leaf | Workload | 24 hours, renewed 8 hours before expiry | Service pod or terminator only | Nothing. Server authentication only |

The issuer produces a leaf for every entry in `san-inventory.json`:

- The leaf certificate contains the exact DNS set for its service, with no
  wildcard and no namespace-dependent name.
- The leaf key is ECDSA P-256 or stronger and is generated for that leaf.
- The leaf is server-auth only, with `CA:FALSE`.
- The leaf file holds the leaf certificate followed by the online intermediate.
  `ca.crt` holds the offline root certificate, plus the previous root during a
  staged rollover.

The fleet TTL targets a 24-hour leaf and an 8-hour renewal window. A stolen
leaf stops verifying after that window unless the issuer is compromised, which
is why the intermediate validity and key custody matter. Rotate the online
intermediate before its 90-day expiry through the staged rollover below.

## Offline root and online intermediate

### Root custody

Create the root key in the KMS or hardware store you use for signing, so the
private key never appears on disk. If your workflow uses the step CLI on an
offline, hardware-backed machine, a reference root ceremony looks like this.
The production equivalent signs the same certificate shape through KMS/HSM:

```sh
# On the offline root host, with the root key in its KMS/HSM or encrypted
# offline store. The public certificate is safe to copy; the key is not.
step certificate create --profile root-ca \
  --password-file /secure/root-key-password \
  "Marula Fleet Root <tenant>" root.crt root.key
step certificate fingerprint root.crt
```

Record the root SHA-256 fingerprint and publish it through a channel the
clusters already trust. Store one current root backup and one previous root
backup in offline custody. A root backup that only exists on the issuer host
does not survive losing the issuer host.

### Per-cluster or per-cell intermediate

Run one online issuer per cluster or cell. Generate its intermediate key on
the issuer host or in the issuer KMS/HSM, create a CSR, and have the offline
root sign it:

```sh
# On the issuer host: generate the intermediate key and CSR.
step certificate create --csr \
  "Marula Fleet Intermediate <cluster>" intermediate.csr intermediate.key

# On the offline root host: sign the CSR with the root (90 days).
step certificate sign --profile intermediate-ca --not-after 2160h \
  intermediate.csr root.crt root.key > intermediate.crt
```

When the intermediate key lives in a KMS or HSM, use its signing API in place
of `step certificate sign`, and keep the intermediate path in the issuer
configuration as a PKCS#11 URI or provider key reference rather than a file
path. A file-held intermediate key is mode `0600` and readable only by the
issuer process. It is never mounted into a workload pod, never placed in the
cache or TLS Secret that workloads mount, and never printed by status or
backup commands.

The issuer directory the reference backup scripts expect is:

```text
/etc/step-ca/
  config/ca.json
  certs/root.crt          # offline root certificate (public)
  certs/intermediate.crt  # online intermediate certificate (public)
  secrets/intermediate.key
```

### step-ca configuration

Copy `deploy/fleet/step-ca/ca.template.json` to the issuer's
`/etc/step-ca/config/ca.json` and set the cluster DNS name, listen address,
and certificate paths. The template sets:

- `root`, `crt`, and `key` to the root certificate, intermediate certificate,
  and intermediate key.
- `db.type` to `badgerv2` under `/var/lib/step-ca/db`.
- `authority.claims` with `maxTLSCertDuration` and `defaultTLSCertDuration` at
  `24h`.
- An ACME provisioner named `marula-leaf` with `maxTLSCertDuration` and
  `defaultTLSCertDuration` at `24h`.
- TLS 1.3 only for the CA listener.

After copying the template, add the operator JWK provisioner so the `ca.json`
the CA loads has complete key material rather than a placeholder entry:

```sh
cp deploy/fleet/step-ca/ca.template.json /etc/step-ca/config/ca.json
step ca provisioner add fleet-ops --type JWK --create \
  --ca-config /etc/step-ca/config/ca.json
```

`step ca provisioner add` writes the complete provisioner entry (public key
and encrypted private key) into the copied file.

The ACME directory URL is
`https://<ca-host>:9000/acme/marula-leaf/directory` when an ACME client uses
the `marula-leaf` provisioner. The `fleet-ops` JWK provisioner is the
authenticated path for operator and automation issuance, including leaves
that carry `localhost`. Keep the issuer listener on the internal network. It
never needs a public address.

### Issue leaves and render contract material

Request each service leaf with the exact DNS names from
`san-inventory.json`. The `--san` flags must repeat every `dnsNames` entry for
the service, because Smallstep otherwise uses the subject as the only SAN.
The authenticated `fleet-ops` JWK provisioner works for every inventory name,
including `localhost`:

```sh
# Write the operator's JWK provisioner password to /secure/fleet-ops-password
# (mode 0600) before running this loop. It issues all nine inventory leaves.
python3 - <<'PY' | sh
import json, shlex
for service in json.load(open("deploy/fleet/san-inventory.json"))["services"]:
    name = shlex.quote(service["name"])
    sans = " ".join(f"--san {shlex.quote(dns)}" for dns in service["dnsNames"])
    print(
        f"step ca certificate {name} {name}.crt {name}.key "
        "--ca-url https://step-ca.fleet.internal:9000 "
        "--root /etc/step-ca/certs/root.crt "
        "--provisioner fleet-ops "
        "--provisioner-password-file /secure/fleet-ops-password "
        f"--not-after 24h {sans}"
    )
PY
```

For PostgreSQL, the command it generates requests `--san postgres --san
marula-postgres --san localhost`, and the same loop passes every inventory
name for PgBouncer, Valkey, Garage, SMTP, the collector, core-api, the worker,
and Ollama.

With cert-manager, create the issuer-only intermediate Secret in cert-manager's
cluster resource namespace (default `cert-manager`) and then apply
`deploy/fleet/k8s/issuer.yaml` and `deploy/fleet/k8s/certificates.yaml`.
cert-manager's CA issuer reads only unencrypted PEM and has no passphrase
input, so stage a protected mode-`0600` unencrypted copy of the intermediate
key from the issuer's encrypted key, load it into the Secret, and delete the
copy when the block ends. Keep the source key and its backup encrypted.
If the issuer's `intermediate.key` is encrypted, export its passphrase first:

```sh
export MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE='the intermediate key passphrase'
```

Run the block in a subshell so the `EXIT` trap removes the temporary key as
soon as the block finishes, then unset the passphrase:

```sh
(
set -euo pipefail
umask 077
SECRET_DIR=/secure/issuer-secret
TMP_KEY="$SECRET_DIR/intermediate.key"
cleanup() { rm -f "$TMP_KEY"; }
trap cleanup EXIT
install -d -m 0700 "$SECRET_DIR"
if grep -q 'ENCRYPTED' /etc/step-ca/secrets/intermediate.key; then
  : "${MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE:?export the passphrase for the encrypted intermediate key}"
  openssl pkey -in /etc/step-ca/secrets/intermediate.key \
    -passin env:MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE -out "$TMP_KEY"
  chmod 0600 "$TMP_KEY"
else
  install -m 0600 /etc/step-ca/secrets/intermediate.key "$TMP_KEY"
fi
kubectl -n cert-manager create secret generic marula-fleet-intermediate-ca \
  --from-file=tls.crt=/etc/step-ca/certs/intermediate.crt \
  --from-file=tls.key="$TMP_KEY"
kubectl apply -f deploy/fleet/k8s/issuer.yaml \
  -f deploy/fleet/k8s/certificates.yaml
)
unset MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE
```

The `ClusterIssuer` signs directly with the intermediate instead of using an
ACME challenge, so it supports every SAN in the inventory, including the
`localhost` names that HTTP-01 cannot validate. The Secret is read only by the
cert-manager controller and is never mounted into an application or server
pod; restrict RBAC to that controller and enable Secret encryption at rest or
an external Secret store for its namespace. Each `Certificate` writes a Secret
named `marula-leaf-<service>` with `tls.crt`, `tls.key`, and `ca.crt`. Use
`tls.crt` and `tls.key` as the leaf pair. If `tls.crt` does not already end
with the issuing intermediate, append the intermediate certificate before
rendering so the leaf file carries the full chain.

Create a working directory for the issuance output and place the leaf chain
as `<service>.crt` and its key as `<service>.key`. The renderer checks that the
SAN set equals the inventory, the key matches the leaf, the chain verifies
under the root, and the bundle order is right. It writes nothing when one of
those checks fails. A public roots PEM is the Mozilla root set matching the
image's trust store. In a single-host install it is the public prefix of
`bundle.crt`.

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

The output directory contains `ca.crt`, `bundle.crt`, nine `<service>.crt`
files, and nine `<service>.key` files, with keys at mode `0600`, certificates
at `0644`, and the directory at `0700`. It never contains `ca.key`. The
Secret YAML carries the same keys as base64 `data`, is mode `0600`, and is not
committed to a repository. Re-validate any delivered directory with:

```sh
deploy/fleet/render-tls-material.py \
  --inventory deploy/fleet/san-inventory.json \
  --public-roots /secure/public-roots.pem \
  --check /secure/material/staging
```

`--check` rejects a missing leaf, SAN drift, a key that does not match its
leaf, a leaf that does not verify under `ca.crt`, a bundle whose public roots
and internal roots are out of order, group-readable leaf keys, and any
`ca.key`.

## Kubernetes delivery and reload

Three delivery choices fit the same contract. Pick one per cluster or cell.
The file names and container path do not change.

| Choice | Use when | How the contract material reaches the workload |
|---|---|---|
| Existing Secret | The fleet issuer or a delivery pipeline owns issuance | The renderer emits the contract Secret. The chart mounts that Secret at `/etc/marula/tls` and references its name in values. See the [Helm reference](../../../deploy/helm/README.md). |
| External issuer | The cluster already runs cert-manager or a Smallstep issuer | cert-manager signs the leaves with the issuer-only intermediate Secret in `issuer.yaml` and writes them according to `certificates.yaml`; a delivery job copies `tls.crt`/`tls.key` and the root into the contract Secret, or the issuer integration writes the same keys directly |
| Chart-managed single-node | One evaluation node has no external issuer | The chart creates or manages the same files for that single node. It is not a fleet issuer because a CA signing key must not live in chart values or a shared namespace Secret |

The Helm reference path in this repository is
[`deploy/helm/README.md`](../../../deploy/helm/README.md). Its values and schema
name the Secret the chart mounts. The product's admin surfaces for certificate
health and requests sit behind the same ownership boundary: the [transport TLS
lifecycle guide](../how-to/tls-lifecycle.md) covers the single-host commands
and the [self-hosted services page](../how-to/admin-self-host-services.md)
covers the admin read surface. A management-plane seam reports state and
accepts lifecycle requests. It never receives private key bytes, and a
deployment whose issuer is external keeps its keys in that issuer.

A Secret update alone does not reload a process. The delivery path has to
close the loop:

- After the contract Secret changes, roll or reload every consumer of the
  changed leaf or trust anchor. A checksum annotation on the pod template, a
  controller-driven rollout, or the chart's documented reload path is fine.
  Editing the Secret and assuming kubelet timing is not.
- On a host that mounts the contract directory directly, Postgres reloads its
  server leaf with `select pg_reload_conf()`. On the documented Helm
  deployment Postgres copies the leaf into an emptyDir at pod initialization,
  so `pg_reload_conf()` keeps reading the old copy; change `tls.revision` so
  the StatefulSet recreates the pod and its init container refreshes the files.
  Valkey, PgBouncer, the S3 terminator, and the shared HTTP proxy restart
  because they read their leaf at process start. `core-api` and `worker`
  restart when the changed material feeds a trust store they built at boot
  (Valkey, S3, or HTTP TLS).
- Prove a served certificate fingerprint against the new leaf with hostname
  verification through `ca.crt` for each affected service. Do not treat a pod
  in `Running` state or a TCP connection as proof.
- Mount only `ca.crt` and `bundle.crt` into client workloads. A server pod
  receives its own `<service>.crt` and `<service>.key` and no other service's
  key. `ca.key` is never a Secret key.

When a rollout follows a staged root change, update the trust material before
the new leaves and verify both trust paths before retiring the old root.

## Staged root and intermediate rollover

Rollover replaces the root or intermediate without a flag day. Both roots stay
trusted during an overlap so clients and servers can cross in either order.
The default overlap is 168 hours (7 days) for the fleet reference and 7 days
for the single-host installer.

Preconditions: the current issuer is healthy, every leaf verifies, a fresh
encrypted issuer backup exists, and you know which clients trust `ca.crt` or
`bundle.crt` outside the cluster.

### 1. Prepare the new root and intermediate

Create root B in the same offline KMS/HSM or offline ceremony as root A. Keep
root A's key recoverable until the commit is complete. Create a new online
intermediate B signed by root B on each cluster or cell issuer. Do not reuse
intermediate A's key.

### 2. Stage dual trust

Publish `ca.crt` and `bundle.crt` with the new root B first and the previous
root A second, while the old leaves remain in service. With the renderer,
point `--root` at root B and `--previous-root` at root A and keep the current
leaf directory:

```sh
deploy/fleet/render-tls-material.py \
  --inventory deploy/fleet/san-inventory.json \
  --public-roots /secure/public-roots.pem \
  --root /secure/roots/new/root.crt \
  --previous-root /secure/roots/old/root.crt \
  --leaves-dir /secure/leaves-old \
  --out /secure/material/staging-dual \
  --secret-out /secure/material/secret-dual.yaml \
  --secret-name marula-fleet-tls \
  --namespace marula
```

The renderer verifies the old leaves against the dual bundle because root A
is still present, and puts the public roots first, then root B, then root A.
Deliver the dual-trust material, roll or reload consumers, and confirm that
served leaves still verify. If outside clients verify against `ca.crt` or
`bundle.crt`, give them the dual bundle now. They then accept both root A and
root B leaves.

### 3. Issue and deliver new leaves

Issue leaves from intermediate B under root B with the exact SAN inventory and
24-hour TTL. Render again with `--root rootB --previous-root rootA` and the new
leaf directory. The dual bundle verifies both old-root and new-root leaves
while the overlap is open. Apply the material with the contract's reload or
rollout path and verify every affected served fingerprint.

During the overlap an updated client trusts both roots. A client that has not
been updated yet still trusts the old root and therefore only old-root leaves.
Finish handing client trust updates out before commit.

### 4. Commit and retire the old root

When the overlap has elapsed and every consumer has loaded the dual bundle,
every server presents a new-root leaf, and outside clients trust the new root,
drop the previous root:

```sh
deploy/fleet/render-tls-material.py \
  --inventory deploy/fleet/san-inventory.json \
  --public-roots /secure/public-roots.pem \
  --root /secure/roots/new/root.crt \
  --leaves-dir /secure/leaves-new \
  --out /secure/material/staging-new \
  --secret-out /secure/material/secret-new.yaml \
  --secret-name marula-fleet-tls \
  --namespace marula
```

Commit requires every inventory leaf to verify under root B alone. Apply the
new-root-only material, roll or reload, and verify the served fingerprints.
Leaves issued under root A no longer verify. Destroy the retired root A and
intermediate A private keys and their old backups, record the new
fingerprints, and keep the previous dual-trust generation only until the
change is stable.

### Rollback

Before commit, rollback means delivering the previous material with both roots
still in the trust set. The old root was never removed, so old leaves remain
valid. After commit, rollback requires a new staged overlap to reintroduce the
old root. It cannot be done by editing `ca.crt` back on one host. That is why
commit waits for the overlap and for proof that every consumer loaded the
dual bundle. The single-host installer exposes the same two steps as
`marula tls ca rotate --stage` and `marula tls ca rotate --commit`. The
[transport TLS lifecycle guide](../how-to/tls-lifecycle.md) covers the exact
operator commands.

## Disaster-recovery restore of the fleet issuer

Losing one cluster's issuer is an availability problem if the offline root and
the issuer backup survive. Losing the root is a trust-domain rebuild. Back up
both tiers separately.

| Asset | Backup handling | Restore proof |
|---|---|---|
| Offline root certificate | Copy freely; publish fingerprint out of band | Compare fingerprint with the recorded value |
| Offline root private key | KMS/HSM backup or offline encrypted key in hardware-backed custody, never on the issuer host | KMS/HSM signs a test intermediate CSR |
| Online intermediate certificate, key, and `ca.json` | `deploy/fleet/backup-issuer.sh` encrypted file offline, or KMS/HSM key backup | Restored intermediate verifies under `root.crt` and matches its key |
| Public roots bundle and SAN inventory | Versioned in the deployment repository or delivery pipeline | Renderer `--check` passes |
| step-ca database | Rebuildable. ACME accounts and challenges are re-enrolled | A fresh leaf issues and verifies |

The reference backup and restore commands are:

```sh
export MARULA_FLEET_BACKUP_PASSPHRASE='a long passphrase stored offline'
# If secrets/intermediate.key is encrypted, also export its passphrase:
# export MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE='the intermediate key passphrase'
deploy/fleet/backup-issuer.sh \
  --issuer-dir /etc/step-ca \
  --out /secure/offline/issuer-backup.enc
unset MARULA_FLEET_BACKUP_PASSPHRASE MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE

# On the replacement issuer host, into an empty /etc/step-ca:
MARULA_FLEET_BACKUP_PASSPHRASE='a long passphrase stored offline' \
MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE='the intermediate key passphrase' \
  deploy/fleet/restore-issuer.sh \
  --input /secure/offline/issuer-backup.enc \
  --issuer-dir /etc/step-ca
```

Supply `MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE` to restore as well when the
archived `intermediate.key` is encrypted; omit it for an unencrypted key.
`backup-issuer.sh` packs only `config/ca.json`, `certs/root.crt`,
`certs/intermediate.crt`, and `secrets/intermediate.key`, verifies the
intermediate chains to the root and matches its key, encrypts with AES-256-CBC
and PBKDF2, writes mode `0600`, and refuses to overwrite an existing archive
(including under concurrent invocations, by publishing the final name with an
atomic no-replace link). An encrypted `intermediate.key` is validated with
`MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE` when set and archived byte for byte;
an unencrypted key works without it. The backup passphrase comes from the
environment, never from argv, and the script prints no key material.
`restore-issuer.sh` decrypts into a private temporary directory, refuses a
wrong passphrase, a damaged archive, an unexpected entry, a broken chain, a key
mismatch, or a non-empty target. It writes the issuer directory only after
every check passes and keeps `intermediate.key` at `0600` (encrypted or not,
using `MARULA_FLEET_INTERMEDIATE_KEY_PASSPHRASE` when it is encrypted).
When the intermediate key is KMS/HSM-backed, restore the provider key and
access policy instead of a PEM file. The root signing capability is restored in
the KMS/HSM the same way.

### Restore drill procedure

Run this drill on a schedule and after any change to the issuer:

1. Back up the live issuer with `backup-issuer.sh` or the KMS/HSM backup.
2. Create an empty issuer directory on a scratch host or namespace. Restore
   the root certificate and root signing capability, then restore the
   intermediate backup with `restore-issuer.sh`.
3. Verify `openssl verify -CAfile root.crt intermediate.crt` succeeds and the
   intermediate key matches its certificate.
4. Start step-ca with the restored `ca.json`. Confirm the CA listener answers
   over verified TLS and the restored provisioner can issue.
5. Issue one leaf per inventory service or a scratch service leaf, assemble
   the contract directory with `render-tls-material.py`, and run `--check`.
6. Deliver the scratch material to a test workload and prove a verified
   handshake with `ca.crt` and the expected served fingerprint.
7. Record the drill date, restored fingerprints, issuance result, handshake
   result, and elapsed time. Delete scratch leaf keys when the drill ends.

If the issuer was lost to a compromise rather than a hardware failure, the
compromised intermediate must be made untrusted for every client. Replacing
the intermediate under the retained root restores issuance but does not contain
the compromise: workloads that trust that root still accept chains through the
old intermediate, and the template publishes no CRL that clients enforce. The
24-hour leaf TTL limits each issued leaf, not the holder of the intermediate
key, who can issue a fresh leaf at will.

Retire the root that signed the compromised intermediate: create a new root,
stage dual trust with the new root and the old root, then stand up new
intermediates under the new root and issue fresh leaves for every service.
Commit the new-root-only bundle so the old root and every chain through the
compromised intermediate fail verification. If the deployment instead operates an effective revocation
control that every workload enforces (for example a functioning CRL or OCSP
path with mandatory checking), revoke the intermediate there before issuing
replacements. Until one of those controls is complete, do not describe
intermediate replacement under the retained root as containment.

## Acceptance evidence

`deploy/fleet/check-fleet.sh` is the offline evidence for this reference. It
reads the repository files and reaches no network. A passing run shows:

- The SAN inventory in `deploy/fleet/san-inventory.json` equals the
  `SERVICES` table in `crates/core-tls/src/cert.rs`, and the contract,
  step-ca template, and Kubernetes manifests all carry the 24-hour TTL and
  exact names.
- The renderer produces the contract directory and Secret keys with the
  public roots first, internal roots after, `ca.key` absent, leaf keys `0600`,
  and the bundle order enforced. It refuses a leaf with a missing SAN, a
  reordered bundle, and leaves no partial output after a refusal.
- A staged rollover writes a dual-trust bundle with the new root first and
  the previous root second, verifies both old-root and new-root leaves during
  the overlap, and after commit verifies new leaves while refusing the old
  leaf.
- An encrypted issuer backup restores into an empty directory, refuses a
  wrong passphrase and a non-empty target, and the restored issuer re-issues
  every leaf into the same contract layout and Secret key set.

Run it from the repository root:

```sh
deploy/fleet/check-fleet.sh
```

The check does not run a live step-ca, cert-manager, KMS, or HSM, and it does
not start a Postgres, Valkey, or HTTP server. Run the issuer and Kubernetes
paths in a staging cluster for those integrations, and use the service
handshake probes and existing Compose TLS gates to exercise a live handshake
against the rendered material.
