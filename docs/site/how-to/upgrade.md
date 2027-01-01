---
description: "Marula guarantees you can always upgrade from either of the two previous tagged releases (the N−2 rule, policy §1/§3). This guide gets you there safely."
---

# How to upgrade to the latest release

> **Audience:** both — self-host operators run the upgrade, admins own release timing.

Marula guarantees you can always upgrade from either of the two previous
tagged releases (the **N−2 rule**, policy §1/§3). This guide gets you there
safely.

> [!WARNING]
> Take a backup that has restored once, and run `marula upgrade --check`
> before you touch the deployment. A failed upgrade is recoverable. A missing
> backup is not.

## Choose the update path

When the release publishes a signed update document, use `marula update` or the
installer's Update screen. The command checks the signature against the release
key, backs up the files the install owns, pins the signed image digests, applies
the new release through the same deployment target, and runs the doctor. A
failed apply or a failed doctor attempts to restore the files and reports the
rollback. If restoration cannot replace every file, the command says so and
names the retained backup.
`marula update --check --dir /srv/marula --manifest release.json --key <allowed_signers>`
reports whether an update exists. The
`marula update --apply --dir /srv/marula --manifest release.json --release <unpacked release directory> --key <allowed_signers>`
command applies it for a registry install. A build install updates from its
checkout and passes the checkout's Compose file instead:
`marula update --apply --dir /srv/marula --manifest release.json --compose-file <checkout>/deploy/docker-compose.yml --key <allowed_signers>`.
The Update screen takes the same signed document and unpacked directory and
shows the doctor and rollback result.

When you are installing from an unpacked release archive instead, the archive's
own installer can replace the release over the existing directory:

```sh
./install.sh --dir /srv/marula --images registry --apply
```

That path reads `install.json` and keeps the shape and values, and also
preserves the restart policy. `--images registry` switches a build install to
registry images, overriding its recorded image source. Leaving the flag off
does not preserve a build install: when `release.json` exists and no image
source is supplied, the archive's `install.sh` adds `--images registry`. To keep
building from the checkout, use the checkout-based signed update command with
`--compose-file` instead. Use the signed update path for an install that follows
a release's update document, and the archive path when you are placing a
release archive by hand. Whichever path you use, the preflight and backup below
still apply. Rollback restores files, not the database or object store.
[`docs/update.md`](../../update.md) has the signature and release directory
details.

## Prerequisites

- Shell access to the deployment or the `marula` CLI.
- A current backup — the [backup/restore runbook](../reference/backup-restore.md) first.
- Still on Postgres 17? Do the [one-time PG18 volume cut](../reference/pg18-upgrade.md)
  before or right after this upgrade. New installs are already on 18.


## 1. Check your version and the support window

Your version may be up to two releases behind. Further jumps apply the same
machinery sequentially — upgrade one release at a time.

## 2. Run the upgrade preflight

Export your organization's [customization
manifest](../explanation/customizations-are-data.md) from
`GET /api/v1/org/manifest`, or with `marula fixture --manifest --org-id
<org-uuid> --out customization-manifest.json` in a checkout. Then run the
preflight with that file:

```sh
marula upgrade --check --manifest customization-manifest.json
```

The preflight runs offline against the customization manifest and, when you
pass `--database-url`, a database copy. It reports exactly which customizations
touch constructs deprecated in the target version. Deprecated constructs are listed in
[`deprecations.json`](../../../deprecations.json) with their
`removal_target`.

## 3. Back up

Take a full `pg_dump`. The [upgrade
fixtures](../reference/upgrade-matrix.md) CI restores are production-like
snapshots — your backup is your own equivalent.

## 4. Read "Breaking & deprecated"

Every release carries a release-notes section **"Breaking & deprecated"**,
even when it is empty. Read it before applying anything.

## 5. Apply migrations

Migrations run automatically on container start, or manually:

```sh
marula migrate
```

The chain is forward-only and append-only. History is never edited, so any
deployed database replays it identically. Destructive steps are flagged
`--breaking` and only permitted in a major cycle after the deprecation
window has elapsed.

When your release ships new container images, pull the new tags **and**
their registry digests together — every image reference in the compose file
and the Helm chart is pinned to both. The digest is what actually runs, so
a tag bump without the digest bump changes nothing (and the Helm chart
refuses to render until you set both). Image uids did not change across
releases, so volumes written by an earlier release stay writable.

## 6. Verify

### Workflow defaults after upgrade

Releases that ship ticket lifecycle defaults mark existing organisations in
migration 0290. On the worker's first boot after upgrade, template sync adds
the new defaults once:

- The inbound email confirmation is enabled, with the organisation's stored
  confirmation copy moved into the workflow inputs.
- CSAT on close is enabled when `csat.send_on_resolve` was on. It stays paused
  when that setting was off. Its interval, link validity and quiet hours are
  copied into the workflow inputs.
- The arrival, status, board move and post-close defaults install paused.
- Every installation writes `workflow.template_installed` to the audit log.

New organisations register with all side-effecting defaults paused. Spot-check
**Automations → Workflows** and the audit log after upgrade. Edit or disable
the workflows there, not the retired settings paths. See
[Ticket lifecycle default workflows](admin-workflow-ticket-lifecycle.md) and
[CSAT surveys](admin-csat-surveys.md).

The same conformance suites CI runs against the [upgrade
fixtures](../reference/upgrade-matrix.md) (API/event conformance) are what
you should sanity-check against your deployment. If something behaves
differently, check the read model first: behavior binds to semantic
categories, not labels, so renamed boards/statuses never change SLA,
billing, automation, or reporting behavior.

## If you are stuck

If an upgrade fails after migrations have committed, restoring the previous
application files is not a complete rollback: the previous release can refuse
to start against the newer schema. Restore the pre-upgrade database backup as
well, and reconcile any inventory, custody, or credit corrections recorded
after that backup was taken. Then roll back to your backup and open an issue with
your customization manifest attached. The manifest is a canonical, versioned
export of everything your org customized — it doubles as backup documentation.

The event stream must match the restored database too. The Helm chart keeps
Valkey's data on the `marula-redis-data` claim, so a post-backup event still in
`marula:events` can be consumed after the restore and deliver a webhook for a
change the database rollback removed. Stop the worker, write the signed
recovery point to `marula:restore:cutoff`, and restart as
[backup and restore](../reference/backup-restore.md) describes; the worker
removes entries newer than that point while keeping earlier pending entries and
their groups. Deleting the whole stream instead drops pre-backup pending work
too.

The first upgrade from a chart without that claim starts an empty stream.
Unpublished outbox rows are republished, but events written only to the old
pod's Valkey are not recoverable. Before that first upgrade, quiesce external
writes while keeping core-api and its internal endpoints running: stop new user
traffic at the ingress or load balancer, but leave the core-api Service
reachable by the worker.

Pause background producers before the final drain. Drain mode needs a worker
image that understands `WORKER_ROLES=drain`; an older parser rejects the value
and falls back to `all`. Deploy the target release's worker image
(`ghcr.io/marulahq/marula-worker:<version>@sha256:<digest>` from the release
document) while keeping the old Valkey pod and storage: in Helm, point
`images.worker.tag` and `images.worker.digest` at that release on the current
chart and roll only the worker Deployment; in Compose, recreate only the
`worker` service with that image and leave `redis` running. Then set
`WORKER_ROLES=drain` on the worker and roll it: through `worker.extraEnv` in
Helm, or the Compose environment (`docker compose up -d worker`). Drain mode
keeps the outbox relay, stream consumers, outbound email and internal endpoint
calls, and does not start the job queue, the CSAT deferred survey sweep or the
housekeeping sweeps, so timed workflow wakes, queued effects and scheduled
sweeps cannot emit new work after the drain checks. Wait for the rollout to
finish and confirm `/healthz` reports `"roles":"drain"` with the relay and
consumer loops alive. The previous worker does not finish its loops on
shutdown; run the drain checks below after the rollout completes.

Then wait until all three checks hold on two runs at least 30 seconds apart
while drain mode is active:

- `SELECT count(*) FROM outbox_events WHERE published_at IS NULL` returns `0`.
- `XINFO GROUPS marula:events` shows no lag or pending work for each group.
- This query returns no rows:

  ```sql
  SELECT d.consumer_group, count(*)
  FROM dead_events d
  WHERE d.replayed_at IS NULL
    AND NOT EXISTS (
      SELECT 1 FROM dead_work_cancellations c
      WHERE c.source = 'event' AND c.id = d.id
        AND c.org_id IS NOT DISTINCT FROM d.org_id)
  GROUP BY d.consumer_group
  ```

  Replay eligible rows with the full worker before switching to drain mode,
  or reconcile an effect by hand and cancel its row in Settings → Dead work
  with the reason; that cancellation is the recorded decision and removes
  the row from this check. The search indexer and notification consumer call
  core-api's internal endpoints, so stopping core-api before the drain makes
  them retry and eventually dead-letter and acknowledge their entries while
  Valkey reports zero lag. Resolve failed rows through
  [Recover work that gave up](operator-dead-work.md) before cutover.

Only after the checks stay clean, stop the worker and core-api and apply the
chart change. Keep both stopped until the new chart's Valkey pod is ready,
then start core-api and the worker and remove the `WORKER_ROLES=drain`
override.

Rolling back to a chart release that predates the claim runs that release's own
Valkey and does not mount the retained claim. Events published while the old
chart runs live only in its pod, not on the claim; when you roll forward, the
relay does not republish outbox rows that were already marked published
(`published_at` is set), so pending deliveries from that interval are lost.
Before rolling back, quiesce external writes, switch the worker to
`WORKER_ROLES=drain`, and wait for the same three checks to hold on two runs at
least 30 seconds apart; then stop the worker and core-api and roll back. Do not
treat a comparison of `outbox_events` with `jobs` and `dead_events` as proof
that rollback-window events were fully consumed: those tables cover only
job-backed work. Direct consumers such as the search indexer have no
per-event completion record in Postgres, and notification mail and CSAT
surveys have the same gap. Before rolling forward, either establish
per-consumer completion from the old pod's stream before it is removed, or
rebuild the search index and reconcile the direct consumers' side effects for
the rollback window. Without that verification, treat those deliveries as
lost. Keep the claim untouched while the old chart runs.

## Transport TLS after an update

An update reissues the internal transport TLS leaves when a leaf is inside the
renewal window, missing or drifted, and applies them with a verified reload.
Check the result with `marula doctor` or `marula tls status --dir <install>/tls`
(use the directory in `MARULA_TLS_DIR`, or `<install>/tls` when it is unset).
the full lifecycle is in
[Keep the transport TLS certificates healthy](tls-lifecycle.md).
