# The pooler

PgBouncer in transaction mode, in front of Postgres, for every deployment that
runs more than one application instance. `docs/reference/connection-pooling.md`
is the reasoning and the measurements; this file is how to run it.

## Files

| File | What |
|---|---|
| `pgbouncer.ini` | The shipped config. Transaction pooling, `DISCARD ALL` after every transaction, no prepared-statement caching. Every line is load-bearing and carries its own note. The compose stack copies it through the `pooler-config` one-shot, which adds the TLS block when the install serves TLS. |
| `render-userlist.sh` | Writes PgBouncer's auth file (`"role" "password"`, one pair per line) from `POSTGRES_PASSWORD` and `MARULA_APP_PASSWORD`. The compose stack runs it in the `pooler-auth` one-shot and mounts the result at `/auth/userlist.txt`. |

**No credential is checked in.** The auth file is generated, in a volume, by
`render-userlist.sh` on every `up`, so the two database passwords have exactly
one source each: the environment. The file that used to live here held the
published dev values, which are also what migration 0114 mints for the app
role — a working login for anyone who had read the repository. It is gone,
along with the hand edit that used to be the only way to follow a rotation.

The alternative a deployment can use instead is `auth_query`: PgBouncer asks
the database to check a password rather than reading one, which needs a
`SECURITY DEFINER` function on the server. That is a schema change (a
migration), not a deployment one, and it is not in the chain today. Until it
is, the rendered file is the mechanism.

## Running the renderer yourself

A pooler that compose does not manage still needs the file. Run the same
script where the two variables are already exported; it takes the output path
as its only argument:

```sh
POSTGRES_PASSWORD=... MARULA_APP_PASSWORD=... \
  sh deploy/pooler/render-userlist.sh /auth/userlist.txt
```

It writes mode 644 — readable by the pooler's own uid, which is what a file
written by one container and read by another has to be once `CAP_CHOWN` is
dropped — and refuses to run with either variable empty, so a missing
password fails the container instead of producing a pooler that authenticates
nobody. On Kubernetes that is an `initContainer` beside the pooler (the
manifest below does it), or a step in the deploy job that writes a Secret the
pod mounts.

Rotating either password means running it again and restarting the pooler:
the file is read at startup, so a running instance keeps the old one.

## Compose

The `pooler` profile starts PgBouncer. Postgres keeps the published port
(`15432`) and the pooler takes `6432`. Starting the profile is half of it: the
application keeps dialing `postgres:5432` until the two URL variables name the
pooler, and a container keeps the environment it was created with.

Add these three lines to `marula.env`, replacing each bracketed name with the value
the installer wrote for it. They are literal lines: Compose replaces variables in
the compose file, not inside an env file, so an expression here would reach the
pooler as text. The statement cache line is required: a cached statement name
cannot survive the pooler's `DISCARD ALL` between transactions. If you enabled
this pooler before the unpooled `64` default, `marula update --apply` writes
`MARULA_DB_STATEMENT_CACHE=0` into `marula.env` for a split install whose URL
overrides name `pgbouncer:6432` and whose cache was unset; a compose-only
update should add the line and recreate `core-api` and `worker` itself.

```sh
MARULA_APP_DATABASE_URL=postgres://marula_app:<MARULA_APP_PASSWORD>@pgbouncer:6432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt
MARULA_WORKER_APP_DATABASE_URL=postgres://marula:<POSTGRES_PASSWORD>@pgbouncer:6432/marula?sslmode=verify-full&sslrootcert=/etc/marula/tls/ca.crt
MARULA_DB_STATEMENT_CACHE=0
```

Those are the TLS form. The applications verify the pooler's leaf against the
same CA, and the pooler requires TLS from its clients: a URL with
`sslmode=disable` is refused. A URL with no `sslmode` still negotiates TLS
(libpq defaults to `prefer`) but verifies nothing, and the API's boot check
refuses it when `MARULA_REQUIRE_TRANSPORT_TLS=1`. `MARULA_POSTGRES_SSL=off` is
an install without a CA, where the same two lines carry no query string. Here
the URLs are written by hand, so they do not inherit
`MARULA_POSTGRES_TLS_PARAMS` — the compose defaults do, and these override them.

To read the admin console from the host, use the same CA and a verifying URL.
The pooler's leaf names `localhost` for the published port (a leaf issued before
this release needs one `marula tls rotate`):

```sh
psql "host=localhost port=6432 dbname=pgbouncer user=marula \
  sslmode=verify-full sslrootcert=$INSTALL/tls/ca.crt" -c 'show pools'
```

Then start the pooler and the application services through the helper the
install defines, which
[the install page](../../docs/install.md#running-commands-against-the-install)
sets up. It carries the env file and the overlays that install wrote, and a bare
`docker compose -f deploy/docker-compose.yml` would miss them: the release images
are pinned in `marula.images.yml`, and without it Compose tries to build from
sources a bundle does not ship.

```sh
marula_compose --profile pooler up -d pgbouncer pooler-config pooler-auth core-api worker
```

Naming `core-api` and `worker` in the same run is what recreates them against the
new URLs. `up -d` on the pooler services alone would leave both on the
environment they were created with, still dialing `postgres:5432`.

This is a `split` setting. The `all-in-one` overlay replaces `DATABASE_URL` and
`MARULA_WORKER_DATABASE_URL` with Postgres URLs of its own, and the `demo`
overlay does the same to `DATABASE_URL` and `MARULA_LISTEN_DATABASE_URL` on
`core-api` and `worker`. A service-level value beats the env file, so on those
shapes the profile starts a pooler that nothing dials. Running pooled there means
overriding those values in an extra `-f` file as well.

Now count what Postgres holds:

```sh
marula_compose exec postgres psql -U marula -d marula \
  -c "select count(*) from pg_stat_activity where datname = 'marula'"
```

That count is the database's total sessions, not the pooler's: both role pools,
the direct `LISTEN` of every API instance and of the worker, and the `psql`
session running the query are all in it. The direct connections never reach the
pooler, because a notification cannot ride a transaction-pooled session. For the
ceiling and the pooled side, which should stay near `default_pool_size` per pair
however many clients connect:

```sh
marula_compose exec postgres psql -U marula -d marula -c "show max_connections"
# and, on a machine with psql, the pooler's own console:
psql "postgres://marula@127.0.0.1:6432/pgbouncer" -c "SHOW POOLS" -c "SHOW STATS"
```

## Kubernetes

The chart does not deploy a pooler: it declines to deploy production Postgres
for the same reason (`deploy/helm/README.md`). Point `pooler.enabled` at yours
and the chart rewires the environment — `DATABASE_URL` to the pooler,
`MARULA_LISTEN_DATABASE_URL` straight at Postgres, and the statement cache off.
A pooler that runs exactly this config:

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: pgbouncer
data:
  pgbouncer.ini: |
    [databases]
    marula = host=postgres port=5432 dbname=marula
    [pgbouncer]
    listen_addr = 0.0.0.0
    listen_port = 6432
    auth_type = scram-sha-256
    auth_file = /auth/userlist.txt
    pool_mode = transaction
    server_reset_query = DISCARD ALL
    server_reset_query_always = 1
    max_prepared_statements = 100
    default_pool_size = 15
    reserve_pool_size = 5
    max_db_connections = 40
    max_client_conn = 400
---
# The renderer, shipped once: kubectl create configmap pgbouncer-scripts \
#   --from-file=render-userlist.sh=deploy/pooler/render-userlist.sh
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: pgbouncer
spec:
  replicas: 2            # two, so a rollout is not an outage
  selector:
    matchLabels: { app: pgbouncer }
  template:
    metadata:
      labels: { app: pgbouncer }
    spec:
      # The auth file lives in an emptyDir this group owns, so the renderer and
      # the pooler — different containers, same uid — can both use it.
      securityContext:
        fsGroup: 65532
      initContainers:
        # Runs on every pod start, so a rotated Secret reaches a new pooler pod
        # without anyone hand-editing a file. Restart a pooler to pick it up.
        - name: render-userlist
          image: dhi.io/pgvector:0.8-pg18@sha256:069119d1ad25e1155e165786230ef3b4a570f1857b315166924b895c4d2c6946
          command: ["sh", "/pooler/render-userlist.sh", "/auth/userlist.txt"]
          env:
            - name: POSTGRES_PASSWORD
              valueFrom:
                secretKeyRef: { name: marula-secrets, key: POSTGRES_OWNER_PASSWORD }
            - name: MARULA_APP_PASSWORD
              valueFrom:
                secretKeyRef: { name: marula-secrets, key: POSTGRES_APP_PASSWORD }
          securityContext:
            runAsNonRoot: true
            runAsUser: 65532
            runAsGroup: 65532
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities: { drop: ["ALL"] }
          volumeMounts:
            - { name: pooler-scripts, mountPath: /pooler, readOnly: true }
            - { name: auth, mountPath: /auth }
      containers:
        - name: pgbouncer
          image: dhi.io/pgbouncer:1.26@sha256:17157120154cd111541281b39e9ad846e567e7fc1ea2e964abdc8c4bf4547fff
          ports: [{ containerPort: 6432 }]
          securityContext:
            runAsNonRoot: true
            runAsUser: 65532
            allowPrivilegeEscalation: false
            readOnlyRootFilesystem: true
            capabilities: { drop: ["ALL"] }
          readinessProbe:
            tcpSocket: { port: 6432 }
            periodSeconds: 5
          volumeMounts:
            - { name: config, mountPath: /etc/pgbouncer, readOnly: true }
            - { name: auth, mountPath: /auth, readOnly: true }
      volumes:
        - name: config
          configMap: { name: pgbouncer }
        - name: pooler-scripts
          configMap: { name: pgbouncer-scripts }
        - name: auth
          emptyDir: {}
---
apiVersion: v1
kind: Service
metadata:
  name: pgbouncer
spec:
  selector: { app: pgbouncer }
  ports: [{ port: 6432, targetPort: 6432 }]
```

The readiness probe is a TCP connect rather than `pg_isready`: the hardened
image carries the pooler and nothing else, so there is no client binary inside
it to ask.

## Sizing

`default_pool_size` is per (database, user) pair, and `max_db_connections` is
per pooler process, so both multiply by the replica count. The worker connects
as the owner role and core-api as `marula_app`, so two pairs, 15 each: 30 server
connections at rest from one pooler, 60 from the two this file deploys, and 80
as the hard stop before any queue reserve opens. A third replica adds 30 at rest
and another 40 to the ceiling.

What the pooler carries is not the whole Postgres budget. Each API instance
keeps one direct `LISTEN` connection and the worker keeps its own, because a
notification cannot ride a transaction-pooled session. Three API instances and
one worker therefore hold 60 at rest and 80 at the ceiling from the pooler, plus
four more from those direct connections: 64 in total, or 84 with the pooler's
ceiling fully open, before migrations and `pg_dump` open anything of their own. That total is what has to stay
under `max_connections`, not the pool of one application instance. Raise `default_pool_size` only against a measured queue, and
keep `max_db_connections` as the hard stop.

## Rollback

Point `DATABASE_URL` back at Postgres (`MARULA_APP_DATABASE_URL` overrides it
in compose), clear `MARULA_LISTEN_DATABASE_URL`, and remove
`MARULA_DB_STATEMENT_CACHE=0` so the unpooled default (64) applies (or keep 0
deliberately). The connection ceiling returns with it: one instance is 54, two
are 108 against a default Postgres of 100.
