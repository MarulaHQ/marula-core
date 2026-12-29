---
description: "Everything in Marula lives in the Postgres database, and once S3 object storage is enabled also the object-storage (Garage/S3) bucket."
---

# Runbook: backup and restore

> **Audience:** site operator / MSP admin — you host Marula yourself and
> own its deployment.
>
> This is the first authored page of the `deploy/runbooks/` series. The
> scaffold and future runbook index live at `deploy/runbooks/README.md`.

Everything in Marula lives in the Postgres database, and once S3
object storage is enabled also the object-storage (Garage/S3) bucket. Back both up or
back neither up alone: document attachments (content-addressed uploads) and
versioned documents reference object storage, while everything else —
tickets, time, invoices, FX rates, the provenance and audit ledges, AI
decision answers, customization rows — is rows in Postgres.

> [!WARNING]
> Back up Postgres and object storage together. A database-only restore leaves attachments and versioned documents pointing at objects that are not there.

## Backup

Three tiers — pick by how much you can lose. The compose `backup` profile
(runner at `deploy/backup/`) automates every tier below:

| Tier | Tool | You get | Cost |
|---|---|---|---|
| 0 | manual `pg_dump` (below) | last-night-to-now restore point | minutes lost per backup |
| 1 | **restic** snapshots (`deploy/backup/restic.env.example`) | deduped, encrypted snapshots of the object store + the nightly dumps — `--keep-daily 7 --keep-weekly 4` | scheduled container, one passphrase |
| 2 | **WAL-G** (`deploy/backup/wal-g.env.example`) | **point-in-time recovery** — restore to any second, not any night; WAL shipped continuously to the same S3-compatible bucket | `archive_command` + retention discipline |

```sh
STAMP=$(date -u +%F)
docker compose -f deploy/docker-compose.yml exec postgres \
  psql -U marula -d marula -tAc \
  "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')" \
  > "marula-$STAMP.created_at"
docker compose -f deploy/docker-compose.yml exec postgres \
  pg_dump -U marula -d marula -Fc -f /tmp/marula.dump
docker cp marula-postgres-1:/tmp/marula.dump "marula-$STAMP.dump"
```

Keep `marula-$STAMP.created_at` beside the dump: it records the database
clock before the dump starts and is the recovery point for stream
reconciliation.

Notes the runbook enforces:

- Dump as the table owner (`marula`), not `marula_app` — the
  RLS-constrained app role must never be able to read across tenants, which
  also means it cannot produce a complete dump.
- Dump with a client that matches the server's major version. The backup
  runner runs inside the postgres image on purpose; a diverged local
  `pg_dump` refuses the archive outright.
- `backupd.sh` writes `<dump>.created_at` beside each nightly dump from the
  database clock at dump start. Keep that sidecar with the archive; a restore
  uses it to reconcile the retained Valkey stream. A PITR restore uses its
  chosen recovery target time instead.
- If you run `OBJECT_STORE=s3` with Garage, the backup runner does **not**
  cover it: it mounts `objectdata` and `/pgdumps` only, and Garage's
  `garagedata` and `garagemeta` volumes belong to the `garage` service alone.
  Copy them yourself in the same window, with the store stopped so the two
  agree, and keep the archive beside the dump. Run this from the unpacked
  release directory, with `marula_compose` defined as [the install
  page](https://github.com/MarulaHQ/marula-core/blob/main/docs/install.md#running-commands-against-the-install) shows:

  ```sh
  # The compose file declares `name: marula`, so the volumes are marula_<name>.
  PROJECT=marula
  marula_compose stop garage
  for v in garagedata garagemeta; do
    docker run --rm -v "${PROJECT}_$v:/data:ro" -v "$PWD":/out alpine \
      tar czf "/out/garage-$v-$(date +%F).tar.gz" -C /data .
  done
  marula_compose start garage
  ```

  Attachments and rows are then as consistent as two separate stores allow,
  which is to say not atomic. Both directions of that drift have a repair
  path: the worker's object integrity pass (`MARULA_OBJECT_GC=on`) reclaims
  objects no row references and marks rows whose bytes are gone, and
  re-uploading the same file clears the mark, because the object key is that
  file's digest. See [data lifecycle](https://github.com/MarulaHQ/marula-core/blob/main/docs/reference/data-lifecycle.md) §3.
- The same pass snapshots the local object store, which lives in the
  `objectdata` volume now — it used to be a directory inside a read-only
  container, which could not survive a restart.
- Take a dump before every upgrade step (see [upgrade](../how-to/upgrade.md)
  step 3). The upgrade preflight runs against a database copy — supply it
  with a fresh one.

### WAL-G specifics (PITR)

1. Copy `deploy/backup/wal-g.env.example` → `wal-g.env` (compose: same for
   restic), fill in the Garage/S3 coordinates, and build with WAL-G:
   `docker compose --profile backup build --build-arg INSTALL_WAL_G=1 backup`.
   Both templates default to `http://garage:3900`, matching the direct Compose
   default where `MARULA_S3_SSL` is off. `backupd.sh` rewrites the shipped
   `garage:3900` endpoint and restic repository between HTTP and HTTPS (same
   bucket and path) as the switch changes, so a copy that names the shipped
   destination needs no URL edit. The switch and the env files are read when
   the container is created, so recreate the optional `backup` service once the
   stack changes the switch; a running container keeps the old values until it
   is recreated. A custom destination outside `garage:3900` keeps its URL and
   its trust settings exactly as written: set `WALG_S3_CA_CERT_FILE` or
   `RESTIC_CACERT` to its private CA, or leave them unset for the tool's
   default trust. For the shipped Garage destination with `MARULA_S3_SSL=on`,
   an unset `WALG_S3_CA_CERT_FILE` and `RESTIC_CACERT` default to
   `/etc/marula/tls/bundle.crt`. The bundle carries the public roots before
   the internal CA, so a public destination still verifies beside Garage. An
   explicit CA path is kept, and with the switch off no automatic bundle is
   selected. WAL-G backups and WAL must also be encrypted at rest: set
   `WALG_LIBSODIUM_KEY` (with `WALG_LIBSODIUM_KEY_TRANSFORM=base64` or `hex`)
   or `WALG_LIBSODIUM_KEY_PATH` for libsodium encryption, `WALG_PGP_KEY` or
   `WALG_PGP_KEY_PATH` for OpenPGP encryption, `WALG_CSE_KMS_ID` for KMS
   client-side encryption, or `WALG_S3_SSE=AES256`/`aws:kms` (with
   `WALG_S3_SSE_KMS_ID` for KMS) where the bucket supports server-side
   encryption. Without one of these, `backupd.sh` and the archiver wrapper
   refuse to push WAL-G data. Keep the same setting for restores; losing the
   libsodium key makes those backups unrecoverable. Restic encrypts natively
   with `RESTIC_PASSWORD`. The template also takes the
   database connection — `PGHOST`, `PGPORT`, `PGUSER`, `PGDATABASE`, and a
   `PGPASSWORD` or `PGPASSFILE`. Those are libpq's own names, so pg_dump,
   psql and wal-g all read the same values. On an install with
   `MARULA_POSTGRES_SSL=on`, the compose backup service passes the switch and
   `backupd.sh` exports `PGSSLMODE=verify-full` and
   `PGSSLROOTCERT=/etc/marula/tls/ca.crt` for the whole pass. Do not set either
   name in the env file, where a plaintext install would fail to verify. For a
   host-side `wal-g backup-fetch` or restic run against a TLS install, point the
   endpoint at `https://localhost:3900` (the garage leaf names `localhost` for
   the published port) and export `WALG_S3_CA_CERT_FILE` or `RESTIC_CACERT`
   pointing at `$INSTALL/tls/bundle.crt`. With `MARULA_S3_SSL=off`, use the
   plaintext `http://localhost:3900` endpoints and no CA.
2. The `PGUSER` role needs `REPLICATION` in addition to read access. A
   `backup-push` with no data directory streams the base backup over the
   `BASE_BACKUP` protocol, which Postgres accepts only from a role holding
   that attribute. The shipped `deploy/postgres/pg_hba.conf.template` already
   carries a `replication` rule for every address (as `hostssl` when the
   install serves TLS), and the rule grants no privilege of its own: only a role
   holding REPLICATION can use it, so there is no file to append.

   ```sql
   CREATE ROLE marula_backup LOGIN PASSWORD '<generated>' REPLICATION;
   GRANT CONNECT ON DATABASE marula TO marula_backup;
   GRANT pg_read_all_data TO marula_backup;
   ```

   The compose `marula` role is the cluster superuser and holds both, so a
   single-host install that uses it needs no extra grant. The restore drill is
   a different role: `restore.sh` creates and drops databases and roles, and
   its `PGUSER` needs `CREATEDB` and `CREATEROLE` for that.
3. Enable WAL archiving by starting postgres with
   `-c archive_command='wal-g wal-push %p'` — the compose override in
   `deploy/backup/compose.walg.example.yml` repeats the Postgres command and
   adds the archiving keys. The DHI pgvector pin has no `wal-g` binary, so use a
   Postgres image that carries WAL-G on PATH (or a sidecar design). The override
   sets `MARULA_S3_SSL`, `WALG_S3_PREFIX` and `WALG_S3_ENDPOINT` and routes
   `archive_command` through `deploy/backup/walg-archive.sh`. That wrapper
   normalizes a shipped `garage:3900` endpoint between HTTP and HTTPS as the
   switch changes, derives the HTTPS form from `MARULA_S3_TLS_URL` when the
   endpoint is unset, and defaults `WALG_S3_CA_CERT_FILE` to
   `/etc/marula/tls/bundle.crt` only for the Garage destination when the switch
   is on and no CA path is set. An explicit `WALG_S3_CA_CERT_FILE` is kept, and a
   custom endpoint keeps its URL and trust settings, so export its CA path and
   the S3 credentials before starting it. Because PostgreSQL reads its
   environment at container creation, recreate PostgreSQL after changing
   `MARULA_S3_SSL` or the archiver settings. Verify `pg_stat_archiver` advances
   after enabling it and that the shipped WAL can be replayed to the requested
   recovery point: a successful nightly `wal-g backup-push` or restore drill
   proves the base backup path, not that the WAL needed for PITR was shipped or
   can be replayed.
4. `wal-g backup-push` runs on the scheduled nightly pass. Retention via
   `WALG_RETAIN_FULL`: after each push the runner calls
   `wal-g delete retain FULL <n> --confirm`. The flag matters — without it
   `wal-g delete` only lists what it would remove, so a destination fills up
   while every night's log says retention ran. To rehearse before letting it
   delete, set `WALG_RETENTION_DRY_RUN=1`: the runner then calls the same
   command without `--confirm` and logs `retention DRY RUN`.
5. **Alert on archive_command silence.** A broken archive pipe fails
   silently and quietly degrades you from "any second" back to "last night."
   If WAL shipping shows no progress for >24h (check the archiver's
   `pg_stat_archiver` view), page yourself.

## Restore

1. Stop the services (`docker compose … stop core-api worker`).
2. For the last-night tier: plain `pg_restore` (below). For PITR: follow
   [wal-g restore](https://github.com/wal-g/wal-g/blob/master/README.md) —
   stop Postgres, `wal-g backup-fetch`, replay WAL to the recovery target,
   then start. Stop at a point **after** the damage, not before it
   (`recovery_target_time` defaults to "latest consistent state").
3. Rehearse before you need it:

   ```sh
   sh deploy/backup/restore.sh /tmp/marula.dump
   ```

   It restores into a scratch DB and asserts the restore is real: the schema
   lands (with RLS enabled on every org-scoped table), and when the source
   stack is reachable the row counts of every public table match, which catches
   a dump that loses rows in transit. Set `PGDATABASE=marula` (plus
   `PGSOURCE_HOST`/`PGSOURCE_PORT` against a different server) to turn the
   parity check on. Without it the leg stops after the schema checks. It
   drops the scratch DB when done — a backup that has never restored is not
   a backup. The `backup` profile already runs this drill on a cadence
   (`DRILL_EVERY_DAYS`, default 7) and records each run, with its duration, in
   `ops.backup_drill_runs`; [RPO and RTO](https://github.com/MarulaHQ/marula-core/blob/main/docs/reference/rpo-rto.md) explains
   what that duration is for and what the drill cannot prove.
4. Restore the garage data/meta volumes or bucket contents if you use object
   storage. A host-side restic restore against a TLS terminator
   (`MARULA_S3_SSL=on`) needs `RESTIC_CACERT=$INSTALL/tls/bundle.crt` and the
   endpoint `s3:https://localhost:3900/<bucket>`. A host-side WAL-G fetch needs
   `WALG_S3_CA_CERT_FILE=$INSTALL/tls/bundle.crt` and
   `WALG_S3_ENDPOINT=https://localhost:3900`. With `MARULA_S3_SSL=off` the
   terminator serves HTTP: use `s3:http://localhost:3900/<bucket>` or
   `WALG_S3_ENDPOINT=http://localhost:3900` and no CA variable. The garage leaf
   names `localhost` for the published port. Inside the Compose network the
   `garage` alias is also valid, and the restore drill runs in the same pass the
   backup does, so `wal-g backup-fetch` inherits the endpoint and CA there.
5. Reconcile the retained Valkey event stream with the restored database
   before starting the worker. Postgres and Valkey are separate stores: the
   Helm chart keeps Valkey on the `marula-redis-data` claim, so a database
   restore does not roll back stream entries or consumer groups. Deleting
   `marula:events` stops post-backup events from being consumed against
   rolled-back data, but it also removes pre-backup entries consumers never
   finished. The relay republishes only `outbox_events` rows with
   `published_at IS NULL`, so restarting the relay or recreating the stream
   does not restore a pending delivery for an already-published row.

   Use the worker's selective reconciliation. With the worker stopped:

   - Take the recovery point from `<dump>.created_at` for a nightly dump, or
     the `recovery_target_time` of a PITR restore (UTC, RFC 3339). Keep the
     Postgres and Valkey host clocks synchronized (NTP); the worker allows a
     five-minute skew margin and sends entries within five minutes before the
     boundary through the restored-outbox check.
   - Sign the recovery point with the dedicated `MARULA_RESTORE_KEY` set on
     the worker (Helm `secrets.restoreKey` or the existing Secret key; Compose
     environment) and write it to the same Valkey instance under
     `marula:restore:cutoff`. The worker uses the exact bytes of that value as
     the HMAC key, so sign with the same value it holds:

     ```sh
     CUTOFF='2026-12-27T03:00:00.000Z'
     SIG=$(printf 'v1:%s' "$CUTOFF" | openssl dgst -sha256 -hmac "$MARULA_RESTORE_KEY" | sed 's/^.* //')
     MARKER="v1:$CUTOFF:$SIG"
     # Compose, Valkey TLS on (default for new installs)
     docker compose exec redis sh -c 'valkey-cli --tls \
       --cacert /etc/marula/tls/ca.crt -h localhost -p 6380 \
       SET marula:restore:cutoff "$1"' _ "$MARKER"
     # Compose, Valkey TLS off
     docker compose exec redis sh -c \
       'valkey-cli -p 6379 SET marula:restore:cutoff "$1"' _ "$MARKER"
     # Helm, TLS on
     kubectl -n <namespace> exec deploy/<fullname>-redis -- sh -c \
       'valkey-cli --tls --cacert /etc/marula/tls/ca.crt -h localhost -p 6380 \
       SET marula:restore:cutoff "$1"' _ "$MARKER"
     # Helm, TLS off
     kubectl -n <namespace> exec deploy/<fullname>-redis -- sh -c \
       'valkey-cli -p 6379 SET marula:restore:cutoff "$1"' _ "$MARKER"
     ```

     The worker ignores an unsigned, non-string or incorrectly signed value
     with an error log so a Valkey writer cannot block startup. If startup logs
     that it ignored the marker during a real restore, set `MARULA_RESTORE_KEY`
     on the worker, rewrite the signed marker, and restart before allowing
     traffic. A correctly signed marker with an unparseable timestamp stops
     worker startup until you correct it or delete `marula:restore:cutoff`.
   - If you accept losing pre-backup pending deliveries, skip the marker and
     clear the whole key instead. Keep every worker stopped while deleting;
     never run this while a relay is active, because it can publish between
     the delete and its consumers recreating their groups:

     ```sh
     # Compose, Valkey TLS on (default for new installs)
     docker compose exec redis valkey-cli --tls \
       --cacert /etc/marula/tls/ca.crt -h localhost -p 6380 \
       DEL marula:events
     # Compose, Valkey TLS off
     docker compose exec redis valkey-cli -p 6379 DEL marula:events
     # Helm, TLS on
     kubectl -n <namespace> exec deploy/<fullname>-redis -- \
       valkey-cli --tls --cacert /etc/marula/tls/ca.crt -h localhost -p 6380 \
       DEL marula:events
     # Helm, TLS off
     kubectl -n <namespace> exec deploy/<fullname>-redis -- \
       valkey-cli -p 6379 DEL marula:events
     ```

     Start the workers afterwards; startup creates the required consumer
     groups before the relay publishes.
   - Otherwise start the worker or the full stack. Before trimming the stream,
     creating consumer groups, or starting the relay, the worker keeps entries
     whose event exists in the restored `outbox_events`, entries whose stream
     ID is more than five minutes before the boundary and whose event timestamp
     is at or before the boundary, and entries older than the outbox retention
     window whose outbox row may have been pruned. It sends entries within five
     minutes before the boundary through the restored-outbox check, and deletes
     the remaining entries (including an event from a transaction that started
     before the backup but committed after its snapshot), clears their IDs
     from each group's pending list, deletes the marker, and logs the counts.
     A failed reconciliation leaves the marker in place and retries with
     backoff before startup; fix the connection or permissions and restart if
     needed. Progress resumes from the saved cursor after a restart.
   - Verify that each expected group exists: `webhooks-out`, `notifier`,
     `automations`, `csat`, `project_billing`, `workflows`, `search-indexer`
     when `MARULA_INTERNAL_TOKEN` is configured, and `decision-triage` when
     the decision bot is configured.

     ```sh
     # Compose, Valkey TLS on
     docker compose exec redis valkey-cli --tls \
       --cacert /etc/marula/tls/ca.crt -h localhost -p 6380 \
       XINFO GROUPS marula:events
     # Compose, Valkey TLS off
     docker compose exec redis valkey-cli -p 6379 XINFO GROUPS marula:events
     # Helm, TLS on
     kubectl -n <namespace> exec deploy/<fullname>-redis -- \
       valkey-cli --tls --cacert /etc/marula/tls/ca.crt -h localhost -p 6380 \
       XINFO GROUPS marula:events
     # Helm, TLS off
     kubectl -n <namespace> exec deploy/<fullname>-redis -- \
       valkey-cli -p 6379 XINFO GROUPS marula:events
     ```

   Reconciliation preserves resident stream entries and group positions. It
   cannot recover entries already trimmed from Valkey, and it does not rewind
   consumers that acknowledged work between the backup point and the restore.
   For events published in that window, `jobs` and `dead_events` show only
   job-backed work. Direct consumers such as the search indexer have no
   per-event completion row in Postgres, and notification mail and CSAT
   surveys are direct consumers with the same gap. Rebuild the search index
   and check those side effects before you reopen the service to users. If
   per-consumer completion cannot be verified, replay the affected records
   deliberately or accept the loss.

   Do **not** re-run migrations between restore and start unless the restored
   dump predates a schema change you have since applied — migrations are
   forward-only and append-only, history is never edited, so any deployed
   database replays them identically.

## Verify a restore

Boot a scratch stack pointed at the restored volume and log in. Confirm: an
open ticket renders in the workbench, today's time entries exist, and
`/audit` shows the append-only ledger intact. The upgrade-fixture CI
restores are production-like snapshots — treat your restore rehearsal the
same way, not as a theoretical step.
