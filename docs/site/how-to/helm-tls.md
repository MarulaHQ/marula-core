---
description: "Turn on internal TLS for the Helm chart: name the certificate Secret, read the render gates, and roll the workloads when material renews."
---

# Turn on internal TLS for the Helm chart

> **Audience:** site operator / MSP admin — you run Marula on Kubernetes and
> own the Kubernetes Secret that carries the internal certificate material.

The Helm chart can serve its in-chart Postgres and Valkey over verified TLS and
start core-api, the worker and the migration job against those endpoints. It
uses the same leaf, CA, combined trust bundle and container path as the
installer and compose stack: one internal root CA, one leaf per service, a
`bundle.crt` that carries the public roots before the internal CA, and
`/etc/marula/tls` inside every container that needs one of those files.

TLS is off by default. An install that does not set `tls.enabled` renders the
same plaintext Postgres, Valkey and URLs it rendered before.

The switch covers the in-chart Postgres and Valkey links. The worker's requests
to core-api remain plaintext inside the cluster: the chart sets both
`CORE_API_URL` (used by the email loop, which sends `EMAIL_INTERNAL_TOKEN`) and
`INTERNAL_API_URL` (used by machine calls, which send `MARULA_INTERNAL_TOKEN`)
to `http://<fullname>-core-api:<port>`. Core-api checks the tokens; that check
does not protect them in transit. On a network that is not trusted, put both
URLs behind a service mesh or a TLS-terminating proxy and override both through
`worker.extraEnv`. When `extraEnv` names `CORE_API_URL` or `INTERNAL_API_URL`,
the chart omits its own entry for that name, so the rendered pod carries one
value per variable:

```yaml
worker:
  extraEnv:
    - name: CORE_API_URL
      value: https://core-api.internal.example
    - name: INTERNAL_API_URL
      value: https://core-api.internal.example
```

Protect the proxy-to-core-api leg as well (TLS, mesh, or a loopback-only proxy
on the core-api pod): the proxy forwards the same tokens and request bodies.
The chart does not deploy an HTTP terminator for these calls.

## What the Secret must carry

Create one Kubernetes Secret in the release namespace. The default key names
are the fixed artefact names the installer uses:

| Secret key | Value | Who mounts it |
|---|---|---|
| `ca.crt` | Internal root CA certificate | Postgres, Valkey, core-api, worker, migration job, bootstrap job |
| `bundle.crt` | Public roots followed by `ca.crt` | core-api, worker, migration job and bootstrap job. The servers also receive a copy beside the CA. |
| `postgres.crt` | Postgres leaf certificate | Postgres pod only |
| `postgres.key` | Postgres leaf private key | Postgres pod only |
| `redis.crt` | Valkey leaf certificate | Valkey pod only |
| `redis.key` | Valkey leaf private key | Valkey pod only |

Do not put `ca.key` in the Secret. The chart never reads it, and no pod should
be able to.

The Postgres leaf has to name the Postgres Service the chart renders, which is
`marula-postgres` for the default full name, and the Valkey leaf has to name
`marula-redis`. Both leaves also name `localhost` in the installer inventory.
When you set `fullnameOverride`, issue certificates whose subject alternative
names cover the overridden Service names. Otherwise `verify-full` and the
Valkey readiness probe reject the connection.

If your Secret comes from another issuer and stores the files under different
keys, map them under `tls.secretKeys`:

```yaml
tls:
  enabled: true
  secretName: marula-internal-tls
  revision: "2026-12-22"
  secretKeys:
    ca: ca.crt
    bundle: bundle.crt
    postgresCert: postgres.crt
    postgresKey: postgres.key
    redisCert: redis.crt
    redisKey: redis.key
```

The defaults above match the contract, so most installs set only `enabled`,
`secretName` and `revision`. A cert-manager Secret that holds one shared leaf
under `tls.crt` and `tls.key` can point several service pairs at those keys
when that leaf covers both Service names. Keeping one leaf per service remains
the contract.

## Turn it on

Before running the command, configure outbound mail for TLS. `tls.enabled=true`
sets `MARULA_REQUIRE_TRANSPORT_TLS=1` on core-api and the worker, so the chart
refuses to render `email.transport=smtp` (the default) without
`email.smtpTlsMode=starttls` or `implicit`. Set `email.smtpHost` and
`email.smtpPort` to a TLS-capable relay, `email.smtpTlsMode` to `starttls` or
`implicit`, and `email.smtpTlsCa` to the trust bundle its certificate verifies
against (`/etc/marula/tls/bundle.crt` contains the public roots and the
internal CA for an internal relay). If the deployment does not send mail, set
`email.transport=none` and omit the SMTP settings. The chart wires
`SMTP_TLS_MODE` and `SMTP_TLS_CA` into both core-api and the worker.

The command below enables internal TLS with a STARTTLS relay; replace the
example relay host and port, or pass `--set email.transport=none` instead of
the SMTP settings when mail is unused:

```sh
helm upgrade --install marula deploy/helm/marula \
  -n marula --create-namespace \
  -f values.yaml \
  --set tls.enabled=true \
  --set tls.secretName=marula-internal-tls \
  --set-string tls.revision=2026-12-22 \
  --set email.smtpHost=smtp.internal.example \
  --set email.smtpPort=587 \
  --set email.smtpTlsMode=starttls \
  --set email.smtpTlsCa=/etc/marula/tls/bundle.crt
```

When `tls.enabled` is true the chart renders the following.

**Postgres.** The StatefulSet starts with `ssl=on`,
`ssl_min_protocol_version=TLSv1.3`,
`ssl_groups=X25519MLKEM768:X25519:prime256v1`,
`ssl_cert_file=/etc/marula/tls/postgres.crt`,
`ssl_key_file=/etc/marula/tls/postgres.key`, and a generated `pg_hba.conf` that
allows only `hostssl` over TCP. An init container copies the leaf and key out
of the Secret into an emptyDir owned by the image's `postgres` user with the
key mode `0600`, because PostgreSQL refuses a key that group or others can
read. The server
container mounts only that prepared directory, never the Secret itself.

**Valkey.** A ConfigMap writes a TLS-only server config with `port 0`,
`tls-port 6380`, `bind 0.0.0.0`, `protected-mode no`,
`tls-protocols "TLSv1.3"`, and the CA, leaf and key paths. An init container
copies the leaf and key into the pod's emptyDir with the key mode `0600`
owned by uid 65532. The Deployment moves its container port and Service port
to 6380, and the readiness probe runs
`valkey-cli --tls --cacert /etc/marula/tls/ca.crt -h localhost` inside the
pod. Plaintext on 6379 is closed. Because protected mode is off (so the
in-cluster Service can reach Valkey), the chart renders a NetworkPolicy that
admits TCP 6380 only from pods in the release namespace; clusters whose CNI
does not enforce NetworkPolicy must use an authenticated or external Valkey
instead.

**Applications and migrations.** The core-api and worker Deployments, the
migrations Job and the Postgres bootstrap Job mount a Secret volume that
projects only `ca.crt` and `bundle.crt` into `/etc/marula/tls`. No application
pod mounts `postgres.key`, `redis.key` or any other private key. Their
in-chart database and cache URLs switch to
`?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt` and
`rediss://marula-redis:6380/0`, and the processes get
`MARULA_REQUIRE_TRANSPORT_TLS=1`. Core-api and the worker also get
`MARULA_REDIS_TLS_CA=/etc/marula/tls/ca.crt`, plus `SMTP_TLS_MODE` and
`SMTP_TLS_CA` when `email.smtpTlsMode` and `email.smtpTlsCa` are set. The
bootstrap Job sets `PGSSLMODE=verify-full` and
`PGSSLROOTCERT=/etc/marula/tls/ca.crt` for its `psql` calls.

**External and custom URLs stay whole.** `postgresql.externalUrl`,
`postgresql.externalAppUrl`, `pooler.*` and `redis.externalUrl` are not
rewritten. When `tls.enabled` is true they must already use a verified form:
append `sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt` to Postgres
URLs, or use `rediss://` for the cache. The CA and bundle are still mounted at
`/etc/marula/tls`, so that path resolves in the applications. A plaintext
external URL renders, and then the application boot check refuses to start
when `MARULA_REQUIRE_TRANSPORT_TLS=1` names it.

## Render gates

The chart refuses a TLS configuration before it produces unusable manifests:

- `tls.enabled=true` with an empty `tls.secretName` fails and names the value.
- `tls.secretName` must be a valid lowercase DNS subdomain Secret name.
- `tls.revision` must not be empty.
- Every `tls.secretKeys` entry must be non-empty. A blank required key fails.
- A misspelled key under `tls`, such as `tls.enabeld`, fails schema validation.
- When `helm install` or `helm upgrade` can reach the cluster and the named
  Secret exists, the chart checks its keys and fails when a required key is
  missing or empty. The required leaves follow what the release deploys:
  `postgres.crt` and `postgres.key` when `postgresql.deploy` is true, and
  `redis.crt` and `redis.key` when `redis.deploy` is true. Offline
  `helm template` cannot read cluster Secrets, so it checks the value shape and
  key map only; a Secret that does not exist is reported by the pod mount when
  Kubernetes starts the workloads.

`scripts/check-helm-tls.sh` runs these gates plus the TLS-off and TLS-on render
checks in CI.

## Renew the certificates and roll the workloads

Kubelet updates a mounted Secret when its contents change, but Postgres,
Valkey and the applications read their certificates and CA files at process
start. The chart therefore writes `tls.revision` as the
`marula.io/tls-revision` annotation on each pod template that reads the
material: Postgres, Valkey, core-api, the worker and the hook jobs. Changing
that value is what makes Kubernetes roll those pods and re-run the server copy
init containers.

1. Renew the leaves and update the Secret. With cert-manager, wait for the
   certificate to become Ready and for the Secret to carry the new leaf or CA.
   With a synced Secret, replace its files. Keep `ca.key` out of it.
2. Bump `tls.revision` in your values or pass a new timestamp through `--set`.
3. Run `helm upgrade` with the same release values. The annotation changes on
   the Postgres StatefulSet, the Valkey Deployment, core-api, the worker and
   the migration Job, so each rolls onto the new leaf and CA.
4. Watch the rollout and verify the served leaf against the deployment CA,
   expected hostname and intended fingerprint. Set the values below to match
   your release namespace, chart fullname, Secret name, `tls.secretKeys`
   mapping, and which services the release deploys before running the
   commands:

```sh
set -euo pipefail
NAMESPACE=marula
FULLNAME=marula              # release fullname, or fullnameOverride when set
SECRET=marula-internal-tls   # tls.secretName
CA_KEY=ca.crt                # tls.secretKeys.ca
POSTGRES_KEY=postgres.crt    # tls.secretKeys.postgresCert
REDIS_KEY=redis.crt          # tls.secretKeys.redisCert
POSTGRES_DEPLOY=true         # postgresql.deploy
REDIS_DEPLOY=true            # redis.deploy

kubectl -n "$NAMESPACE" rollout status "deployment/${FULLNAME}-core-api"
kubectl -n "$NAMESPACE" rollout status "deployment/${FULLNAME}-worker"
if [ "$POSTGRES_DEPLOY" = true ]; then
  kubectl -n "$NAMESPACE" rollout status "statefulset/${FULLNAME}-postgres"
fi
if [ "$REDIS_DEPLOY" = true ]; then
  kubectl -n "$NAMESPACE" rollout status "deployment/${FULLNAME}-redis"
fi

CA_FILE="$(mktemp)"
PG_SESSION="$(mktemp)"
REDIS_SESSION="$(mktemp)"
PG_PF=""
REDIS_PF=""
cleanup() {
  [ -n "$PG_PF" ] && kill "$PG_PF" 2>/dev/null || true
  [ -n "$REDIS_PF" ] && kill "$REDIS_PF" 2>/dev/null || true
  rm -f "$CA_FILE" "$PG_SESSION" "$REDIS_SESSION"
}
trap cleanup EXIT
kubectl -n "$NAMESPACE" get secret "$SECRET" \
  -o go-template="{{index .data \"$CA_KEY\"}}" | base64 -d > "$CA_FILE"
if [ "$POSTGRES_DEPLOY" = true ]; then
  WANT_PG="$(kubectl -n "$NAMESPACE" get secret "$SECRET" \
    -o go-template="{{index .data \"$POSTGRES_KEY\"}}" | base64 -d \
    | openssl x509 -noout -fingerprint -sha256)"
  [ -n "$WANT_PG" ]
fi
if [ "$REDIS_DEPLOY" = true ]; then
  WANT_REDIS="$(kubectl -n "$NAMESPACE" get secret "$SECRET" \
    -o go-template="{{index .data \"$REDIS_KEY\"}}" | base64 -d \
    | openssl x509 -noout -fingerprint -sha256)"
  [ -n "$WANT_REDIS" ]
fi

if [ "$POSTGRES_DEPLOY" = true ]; then
  kubectl -n "$NAMESPACE" port-forward "service/${FULLNAME}-postgres" 15432:5432 &
  PG_PF=$!
fi
if [ "$REDIS_DEPLOY" = true ]; then
  kubectl -n "$NAMESPACE" port-forward "service/${FULLNAME}-redis" 16380:6380 &
  REDIS_PF=$!
fi
sleep 2
if [ "$POSTGRES_DEPLOY" = true ]; then
  openssl s_client -starttls postgres -connect 127.0.0.1:15432 \
    -servername "${FULLNAME}-postgres" -CAfile "$CA_FILE" \
    -verify_hostname "${FULLNAME}-postgres" -verify_return_error \
    </dev/null >"$PG_SESSION" 2>/dev/null
  GOT_PG="$(openssl x509 -in "$PG_SESSION" -noout -fingerprint -sha256)"
  [ -n "$GOT_PG" ]
  [ "$GOT_PG" = "$WANT_PG" ]
  echo "postgres serves the intended leaf"
fi
if [ "$REDIS_DEPLOY" = true ]; then
  openssl s_client -connect 127.0.0.1:16380 \
    -servername "${FULLNAME}-redis" -CAfile "$CA_FILE" \
    -verify_hostname "${FULLNAME}-redis" -verify_return_error \
    </dev/null >"$REDIS_SESSION" 2>/dev/null
  GOT_REDIS="$(openssl x509 -in "$REDIS_SESSION" -noout -fingerprint -sha256)"
  [ -n "$GOT_REDIS" ]
  [ "$GOT_REDIS" = "$WANT_REDIS" ]
  echo "valkey serves the intended leaf"
fi
```

Each enabled service's `s_client` call exits non-zero unless the served chain
verifies against `ca.crt` for the expected hostname; the fingerprint
comparison then proves the pod is serving the intended leaf rather than an old
but still valid certificate from the previous trust generation. The script
also stops when an enabled service's Secret fingerprint or served fingerprint
is empty, and the `EXIT` trap stops both port forwards on success or failure
so a retry can bind the same local ports. After changing `tls.revision`, an
old pod may still answer for a moment. Wait for the rollout status to report
the new revision before comparing fingerprints.

Postgres in this chart copies its leaf into an emptyDir at pod initialization,
so `select pg_reload_conf()` alone would reload the old file. The
`marula.io/tls-revision` annotation, not a SQL reload, is the adoption path;
bump and apply it whenever the Secret material changes.

Enabling TLS on an existing plaintext installation recreates Postgres as a
pre-upgrade hook before the bootstrap and migration jobs and the application
pod templates apply. If a later hook fails or the upgrade is interrupted
after Postgres starts, the old core-api and worker pods can remain in place
while the new Postgres rejects their plaintext connections. Complete the TLS
upgrade, or explicitly restore a matching server and client configuration; a
failed release status does not roll Postgres back to plaintext.

For a root CA rollover, put the dual-trust `ca.crt` and `bundle.crt` in the
Secret first and bump `tls.revision` so every pod trusts both roots. Then
issue the leaves from the new root, update the Secret and bump `tls.revision`
again. Once every pod is on the new leaf, replace the Secret with the
new-root-only CA and bundle and bump the revision once more.

To turn internal TLS off, set `tls.enabled=false` and run `helm upgrade`. The
chart returns to plaintext listeners, URLs without TLS parameters and pods
without the CA volume. When `email.transport=smtp` stays enabled, set
`email.smtpTlsCa` in that same upgrade to a PEM trust bundle accessible in
both core-api and the worker containers: the stock image's public roots are at
`/etc/ssl/certs/ca-certificates.crt`, while a relay with a private CA needs a
deployment that mounts its bundle into both containers because the chart
mounts no extra trust files once internal TLS is off. Do not clear
`email.smtpTlsCa` to select system trust: an unset value falls back to
`/etc/marula/tls/ca.crt`, which this upgrade unmounts, so sends fail when the
sender reads it. Set `email.transport=none` when mail is unused. Replace or
drop the Secret yourself. The chart does not delete it.
