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

CREATE TABLE org_bootstrap_versions (
  org_id     uuid PRIMARY KEY REFERENCES orgs(id) ON DELETE CASCADE,
  version    bigint NOT NULL DEFAULT 0,
  updated_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE org_bootstrap_versions ENABLE ROW LEVEL SECURITY;
CREATE POLICY org_bootstrap_versions_org ON org_bootstrap_versions
  USING (org_id = current_setting('app.org_id', true)::uuid)
  WITH CHECK (org_id = current_setting('app.org_id', true)::uuid);

-- SECURITY DEFINER for the same reason 0114's NOTIFY trigger is: the writer
-- may be a role that never bound `app.org_id` for this table (the outbox is
-- written from every mutation path), and the counter must not depend on that
-- bind being present.
CREATE FUNCTION org_bootstrap_version_bump() RETURNS trigger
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

CREATE TRIGGER trg_org_bootstrap_version
  AFTER INSERT ON outbox_events
  FOR EACH ROW EXECUTE FUNCTION org_bootstrap_version_bump();

-- Notifications also change the snapshot's unread counter (insert on
-- delivery, read_at updates on mark-read, pruning on delete), and some
-- notification writers (deliver_report, retention) commit without an outbox
-- insert. Bump on every notification write so a cached validator is never
-- answered 304 with a stale count.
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
  FOR EACH ROW EXECUTE FUNCTION org_bootstrap_version_bump();

CREATE TRIGGER trg_org_bootstrap_version_notifications_delete
  AFTER DELETE ON notifications
  FOR EACH ROW EXECUTE FUNCTION org_bootstrap_version_bump_delete();
