---
description: "The shared internal TLS contract: file layout, bundle order, SAN inventory, reload semantics, key custody, and the path from one host to a fleet."
---

# The certificate lifecycle contract

> **Audience:** site — you run or host Marula and own its certificate material.

Marula's own services talk to each other over TLS. The installer and Compose
stack, a Helm release, and a fleet issuer all serve the same set of files to the
same container path and follow the same rules for renewing and loading them.
This page defines that shared contract. The [fleet certificate issuance
reference](../reference/fleet-certificate-issuance.md) is the reference design
built on it, and [Keep the transport TLS certificates
healthy](../how-to/tls-lifecycle.md) is the operator guide for a single host.

## What the contract covers

The contract covers the internal transport links that terminate TLS:

- Postgres, PgBouncer, Valkey (`redis`), and the Garage S3 terminator.
- The internal HTTP seams: `core-api`, `worker`, `ollama`, and
  `otel-collector`.
- The `smtp` leaf. SMTP plaintext is refused at service startup and at send
  time; its reload slot is still pending, so the contract carries the leaf
  without claiming an apply action.

The public front door certificate is a separate trust chain, described in
[Reverse proxy and TLS](../reference/reverse-proxy-tls.md). Application-level
secrets and tenant data encryption are outside this contract.

## Artifact layout

Every target presents the same file names under `/etc/marula/tls` inside the
process. On a single host the directory is `$TLS_DIR` (the installer uses
`$INSTALL/tls` and sets `MARULA_TLS_DIR`). A Kubernetes target mounts a Secret
whose keys are those file names. A fleet issuer produces the same directory
before it renders the Secret.

| Path | Contents | Mode | Who reads it |
|---|---|---|---|
| `ca.crt` | Internal root certificate(s), active root first, previous root second during a staged rollover | `0644` | Servers and clients that verify against the internal CA |
| `ca.key` | Active root private key | `0600` | Host operator only. Never mounted into a workload or placed in a Secret |
| `bundle.crt` | Public roots first, then the same internal root certificate(s) as `ca.crt` | `0644` | Clients that must verify public and internal endpoints through one PEM bundle |
| `<service>.crt` | Service leaf certificate. A fleet leaf carries its issuing intermediate certificate after the leaf | `0644` | The process or terminator serving that identity |
| `<service>.key` | Private key for `<service>.crt` | `0600` | Only the process or terminator serving that identity |
| `staging/` | Copy of `ca.crt`, `bundle.crt`, and the leaf pairs. Never `ca.key` | `0700` directory | Compose copy one-shots, read-only at `/src` |
| `generations/<id>/`, `current` | Complete certificate generations and the symlink to the active one | Host-managed | The host and services through their mounts |
| `ca.previous.crt`, `ca.rollover.json` | Previous root and staged rollover record while an overlap is open | Public metadata | Status and rollover tooling |
| `schedule.json`, `renewal.json` | Installed renewal schedule and the last run result | Public metadata | Status and doctor checks |

The directory itself is `0700`, and a directory writable by group or others is
refused because the root signing key lives there. Certificate and bundle files
are public material. Private keys stay `0600`.

`bundle.crt` has an order that is part of the contract. Public roots come
first, then the deployment's internal root certificate(s). Setting
`SSL_CERT_FILE` to a bundle replaces the platform trust store rather than
extending it, so a private-CA-only file would break every outbound HTTPS client
in the process. Keeping the public half as a reproducible prefix also makes a
bundle update a readable diff, with the one deployment-specific anchor at the
end. During a staged rollover the internal half lists the new root first and
the previous root second.

In a fleet, the leaf file holds the leaf certificate followed by the online
intermediate that issued it, and `ca.crt` holds the offline root
certificate(s). A server that reads a chain file presents the full chain to
clients, while clients keep only the root as their trust anchor. A single-host
install signs leaves directly with its root, so the leaf file holds one
certificate.

## SAN inventory as data

Each leaf carries exactly the DNS names listed for its service. The inventory
lives in two places that must agree: the `SERVICES` table in
`crates/core-tls/src/cert.rs` is what the installer and Compose issue, and
[`deploy/fleet/san-inventory.json`](../../../deploy/fleet/san-inventory.json)
is the machine-readable copy consumed by the fleet renderer and its checks.
`deploy/fleet/check-fleet.sh` compares the two and fails on drift.

| Leaf stem | DNS names |
|---|---|
| `postgres` | `postgres`, `marula-postgres`, `localhost` |
| `pgbouncer` | `pgbouncer`, `marula-pgbouncer`, `localhost` |
| `redis` | `redis`, `marula-redis`, `localhost` |
| `garage` | `garage`, `marula-garage`, `localhost` |
| `smtp` | `smtp`, `mailpit`, `marula-mailpit` |
| `otel-collector` | `otel-collector`, `marula-otel-collector`, `otel-collector-tls` |
| `core-api` | `core-api`, `marula-core-api`, `core-api-tls` |
| `worker` | `worker`, `marula-worker`, `worker-tls` |
| `ollama` | `ollama`, `marula-ollama`, `ollama-tls` |

The names cover the Compose service name, the Helm service name rendered from
the default `marula.fullname`, and the terminator alias for each HTTP seam.
A release-namespace `*.svc.cluster.local` FQDN is deliberately absent because a
leaf issued before the release cannot know the namespace. A certificate with
a missing or extra DNS name is reported as SAN drift and reissued even when it
is not near expiry.

## Lifetimes, renewal and drift

| Setting | Single host | Fleet reference |
|---|---|---|
| Root validity | 3650 days | 3650 days |
| Online intermediate validity | Not used. Root signs leaves directly | 90 days per cluster or cell |
| Leaf validity | 90 days | 24 hours |
| Renewal window | 30 days | 8 hours before expiry |
| Rollover overlap | 7 days | 168 hours |
| Not-before clock skew | 1 hour | 1 hour |

Renewal reissues every leaf that is missing, has a key that does not match its
certificate, fails verification under the active CA, expires inside the window,
or drifts from the inventory. Renewal never replaces the root. An expired root
is refused with a pointer to the staged rollover. A renewal run with nothing due
is an idempotent no-op.

Short-lived fleet leaves bound the time a stolen leaf remains useful. Before
mutual TLS exists between internal services, containing a compromised issuer
relies on retiring the signing root through the staged rollover below (or an
effective revocation control every workload enforces), and on the leaf TTL
bounding exposure. Replacing an intermediate under the retained root restores
issuance but does not make the old intermediate untrusted.

## Reload and APPLY contract

A rotation builds a complete generation before any running process sees it:

1. Issue every leaf and write `ca.crt`, `bundle.crt`, and the leaf pairs into a
   staging directory. A new certificate never sits beside an old key.
2. Publish the staging directory as `generations/<id>` and swap `current`
   atomically. Keep the previous generation for rollback.
3. Deliver the public material to each service. Compose runs copy one-shots
   that read only `staging/`. Kubernetes and fleet targets mount or roll a
   Secret with the same keys.
4. Run the per-service action, prove the new certificate is live, and roll back
   on failure.

| Leaf | Action | Live proof |
|---|---|---|
| `postgres` | On a direct mount, reload with `select pg_reload_conf()`; Helm rolls the pod by `tls.revision` | Served fingerprint on `postgres:5432` with Postgres STARTTLS |
| `pgbouncer` | Restart `pgbouncer` | Served fingerprint on `pgbouncer:6432` with Postgres STARTTLS |
| `redis` | Restart `redis` | Served fingerprint on `redis:6380` |
| `garage` | Restart the `s3-tls` terminator | Served fingerprint on `garage:3900` |
| `core-api`, `worker`, `ollama`, `otel-collector` | Restart `http-proxy` once for all four leaves | Served fingerprints on `core-api-tls:8443`, `worker-tls:8443`, `ollama-tls:8443`, `otel-collector-tls:8443` |
| `smtp` | Pending slot. Not claimed by apply; plaintext is refused | None yet |

Configuration that changes a URL is not the same as reloading a leaf. The
processes also need the shared CA for clients that read it at start:

- Restart `core-api` and `worker` after a copy when S3 TLS or HTTP TLS is on,
  because both hold object-store, HTTP, or OTLP clients built from the CA bytes
  they read at boot.
- Restart `worker` when Valkey TLS is on so its cache client rebuilds trust
  from the current CA.
- The shared HTTP proxy restarts once and proves each of its four served
  leaves separately.

A live proof is a handshake that verifies the hostname against `ca.crt` and
compares the served certificate's SHA-256 fingerprint with the leaf just
issued. A TCP port check is not proof. The proof step has a bounded retry
window, and its failure names the service.

If a copy, reload, restart, or proof fails, apply restores the generation the
running services last accepted, copies it again through the one-shots, reloads
or restarts the services it touched, and verifies them again. It exits
non-zero naming the failed service. If the rollback or its proof also fails, the
error names that failure rather than claiming the previous generation is live.
The accepted generation is recorded in `services-applied.json`, and the next
`marula tls renew --apply` reconciles a host generation that services never
loaded. `--dry-run` prints every service and action before writing anything.

Kubernetes and fleet delivery use the same steps through different moving
parts. Updating a Secret does not reload a process. The target must show which
generation each consumer loaded, trigger a deterministic reload or rollout
after the Secret changes (for example a rollout annotation keyed to the
material, a controller that rolls the workloads, or the chart's documented
reload path), and prove the served fingerprint. Pods that keep serving an old
leaf after the new generation is committed are a failed apply, not a delayed
one. The chart's side of this contract is documented in the [Helm
reference](../../../deploy/helm/README.md).

Kubernetes mounts for client workloads carry `ca.crt` and `bundle.crt`, never
a server private key or `ca.key`. A server pod mounts only its own leaf key and
certificate. Secret keys map one-to-one to the contract file names.

## Ownership boundaries and key custody

| Party | Owns | Never receives |
|---|---|---|
| Tenant or self-host operator | The deployment's root CA key and the decision to roll it over | Another tenant's root material |
| Fleet issuer (per cluster or cell) | The online intermediate key and leaf issuance | The offline root private key in a workload, or another tenant's intermediate |
| Product or control plane | Key material and issuers for the deployments it hosts | A tenant install's private keys unless that tenant delegates the issuer to it |
| Workload process | Only the leaf key and trust files it needs | `ca.key`, the issuer intermediate key, or any other service's leaf key |

A tenant self-host keeps its own CA. A hosted or fleet deployment uses an
offline root in a KMS or hardware-backed store and one online intermediate per
cluster or cell. One global CA shared by every tenant is not allowed: a
compromised or misissued intermediate must have a bounded blast radius, and
each tenant's trust domain must be independently replaceable. A shared managed
HSM can hold separate per-tenant keys with scoped access. That is not a shared
CA.

The product and control plane manage their own key material for the deployments
they run. A management-plane lifecycle seam reports status and accepts renewal
or rollover requests for a deployment, scoped to the tenant, and never carries
private key bytes. The operator surfaces for that seam are the [transport TLS
lifecycle guide](../how-to/tls-lifecycle.md) and [watching self-hosted
services](../how-to/admin-self-host-services.md).

Other custody rules follow from the layout:

- Status and logs carry fingerprints, subjects and dates. They never carry
  file contents or key bytes.
- `ca.key` stays on the host with mode `0600`, never in `staging/`, a service
  volume, a Kubernetes Secret, or an image.
- Backups of a CA pair are encrypted and stored offline. The single-host
  `marula tls backup` uses an argon2id and AES-256-GCM envelope. The fleet
  reference encrypts the issuer directory before it leaves the issuer host or
  relies on KMS/HSM backup.
- The public reverse proxy certificate is a separate chain and is not moved by
  an internal root rollover.

## From one host to a fleet without code changes

Application code reads file paths and environment variables. It never chooses
the issuer or knows whether one host or a fleet signed the leaf. Moving from a
single-host install to a fleet changes who holds the root and how material is
delivered, while these stay fixed:

- `/etc/marula/tls` as the container path, with `ca.crt`, `bundle.crt`,
  `<service>.crt`, and `<service>.key`.
- The SAN inventory and file stems in this page.
- The public-roots-first bundle order and the new-root-first rollover order.
- The renewal and APPLY semantics, including the served-fingerprint proof.
- The existing environment switches and trust paths: `MARULA_TLS_DIR` on the
  host, `MARULA_POSTGRES_TLS_PARAMS`, `MARULA_REDIS_TLS_URL`,
  `MARULA_REDIS_TLS_CA`, `MARULA_S3_TLS_URL`, `MARULA_S3_TLS_CA`,
  `MARULA_HTTP_TLS`, `MARULA_HTTP_TLS_CA`, `SMTP_TLS_MODE`, `SMTP_TLS_CA`,
  and `MARULA_REQUIRE_TRANSPORT_TLS`.

The path between the two is:

1. A single host installs through the installer and gets a local root, direct
   leaves, and the `marula tls` lifecycle commands. The files already have the
   contract names and the same container mounts.
2. A fleet issuer holds an offline root in a KMS or hardware store, runs one
   online intermediate per cluster or cell, and issues short-lived leaves with
   the same SAN inventory. The [fleet certificate issuance
   reference](../reference/fleet-certificate-issuance.md) gives the reference
   configuration.
3. The renderer under `deploy/fleet/` validates issued leaves against the
   inventory and produces the same staging layout and a Kubernetes Secret with
   the contract keys. Run it in a pipeline or from the issuer host.
4. Point the deployment at that material: a Compose host can mount the rendered
   directory through its existing `MARULA_TLS_DIR` path, and a Kubernetes
   release mounts the Secret at `/etc/marula/tls`. Apply the contract's reload
   or rollout path and verify the served fingerprints.
5. No application image is rebuilt and no application setting is changed. The
   public front door keeps its own certificate chain.

The renderer, reference templates, and offline checks live in
[`deploy/fleet/`](../../../deploy/fleet/README.md).
