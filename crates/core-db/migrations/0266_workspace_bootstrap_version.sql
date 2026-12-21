-- Per-org revision for the workspace bootstrap read model.
--
-- The shell needs one number that moves whenever anything it renders moves, so
-- a second load can be answered with `304 Not Modified` instead of the whole
-- snapshot. `entity_write_seqs` cannot serve this: it is keyed per entity and
-- only carries rows for entities that use the instant layer, so it has no
-- org-wide reading. `outbox_events` carries `occurred_at`, which is not unique
-- and can tie inside one transaction.
--
-- The counter is bumped by a trigger on every outbox insert rather than by an
-- allow-list of event families. An allow-list is a stale-cache bug waiting to
-- happen: the next feature that writes a shell-visible row emits a family
-- nobody added, the version stays put, and the client keeps its old snapshot
-- while the server thinks it is fresh. A false bump costs one snapshot read;
-- a missed bump costs correctness.
--
-- The row lock serializes writers inside one org for the rest of their
-- transaction. That is the price of a transactional, gapless revision: a
-- version that could move after its mutation committed would let a reader pair
-- a new version with an old body. Workbench orgs write at human pace, and the
-- lock is per org, not global.
--
-- The same assigned version is stored on the outbox row as its commit-order
-- position. Replay cannot order by `occurred_at` alone: `now()` is
-- transaction-start time, so a long transaction that started before a newer
-- one can commit AFTER a bootstrap snapshot and still sort before the
-- snapshot's cursor, silently dropping its event from the resume gap. The
-- version is handed out under the per-org row lock held until commit, so
-- committed versions are in commit order. Existing rows are backfilled once in
-- their old `(occurred_at, id)` order and future versions continue after it.

ALTER TABLE outbox_events ADD COLUMN bootstrap_version bigint;

-- Latest-cursor lookup and replay pages both order by the commit-order
-- version for one org; without this index they would scan every retained
-- outbox row of the org to satisfy LIMIT.
--
-- LOCK NOTE: plain CREATE INDEX holds a SHARE lock on outbox_events for the
-- build, so every mutation's outbox insert waits for it. On a fresh or demo
-- install the table is small; an install with a large retained outbox should
-- build this index out of band with CREATE INDEX CONCURRENTLY first, after
-- which this IF NOT EXISTS statement is a no-op.
CREATE INDEX IF NOT EXISTS idx_outbox_org_bootstrap_version
  ON outbox_events (org_id, bootstrap_version, id);

CREATE TABLE org_bootstrap_versions (
  org_id     uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
  version    bigint NOT NULL DEFAULT 0,
  updated_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE org_bootstrap_versions ENABLE ROW LEVEL SECURITY;
CREATE POLICY org_bootstrap_versions_org ON org_bootstrap_versions
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

WITH ranked AS (
  SELECT id,
         row_number() OVER (PARTITION BY org_id ORDER BY occurred_at, id) AS version
  FROM outbox_events
)
UPDATE outbox_events o
SET bootstrap_version = ranked.version
FROM ranked
WHERE o.id = ranked.id;

INSERT INTO org_bootstrap_versions (org_id, version, updated_at)
SELECT org_id, max(bootstrap_version), now()
FROM outbox_events
GROUP BY org_id
ON CONFLICT (org_id) DO UPDATE
  SET version = GREATEST(org_bootstrap_versions.version, EXCLUDED.version),
      updated_at = now();

-- SECURITY DEFINER for the same reason 0114's NOTIFY trigger is: the writer
-- may be a role that never bound `app.org_id` for this table (the outbox is
-- written from every mutation path), and the counter must not depend on that
-- bind being present.
CREATE FUNCTION org_bootstrap_version_bump() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
  next_version bigint;
BEGIN
  INSERT INTO public.org_bootstrap_versions (org_id, version, updated_at)
  VALUES (NEW.org_id, 1, now())
  ON CONFLICT (org_id) DO UPDATE
    SET version = public.org_bootstrap_versions.version + 1,
        updated_at = now()
  RETURNING version INTO next_version;
  NEW.bootstrap_version := next_version;
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_org_bootstrap_version
  BEFORE INSERT ON outbox_events
  FOR EACH ROW EXECUTE FUNCTION org_bootstrap_version_bump();

-- Notifications also change the snapshot's unread counter (insert on
-- delivery, read_at updates on mark-read, pruning on delete), and some
-- notification writers (deliver_report, retention) commit without an outbox
-- insert. Bump on every notification write so a cached validator is never
-- answered 304 with a stale count.
CREATE FUNCTION org_bootstrap_version_bump_notification() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  INSERT INTO public.org_bootstrap_versions (org_id, version, updated_at)
  VALUES (NEW.org_id, 1, now())
  ON CONFLICT (org_id) DO UPDATE
    SET version = public.org_bootstrap_versions.version + 1,
        updated_at = now();
  RETURN NEW;
END;
$$;

CREATE FUNCTION org_bootstrap_version_bump_delete() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
  -- Deleting the org cascades into notifications after the orgs row is gone;
  -- there is no cached snapshot left to invalidate in that case.
  IF EXISTS (SELECT 1 FROM public.orgs WHERE id = OLD.org_id) THEN
    INSERT INTO public.org_bootstrap_versions (org_id, version, updated_at)
    VALUES (OLD.org_id, 1, now())
    ON CONFLICT (org_id) DO UPDATE
      SET version = public.org_bootstrap_versions.version + 1,
          updated_at = now();
  END IF;
  RETURN OLD;
END;
$$;

CREATE TRIGGER trg_org_bootstrap_version_notifications_write
  AFTER INSERT OR UPDATE ON notifications
  FOR EACH ROW EXECUTE FUNCTION org_bootstrap_version_bump_notification();

CREATE TRIGGER trg_org_bootstrap_version_notifications_delete
  AFTER DELETE ON notifications
  FOR EACH ROW EXECUTE FUNCTION org_bootstrap_version_bump_delete();
