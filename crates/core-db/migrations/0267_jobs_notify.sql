-- Worker job-queue wakeups (efficiency epic #321). The `jobs` row stays the
-- authoritative queue; this trigger adds a same-transaction NOTIFY on insert
-- so an idle worker claims the job immediately instead of waiting out
-- QUEUE_IDLE_MS. `pg_notify` is transactional: the notification exists if and
-- only if the row commits, and rolls back with it. The payload is the job id
-- only; the worker does not read it — the row is the queue. Retries and
-- updates do not notify (the backstop poll covers their future run_after).
--
-- Channel name: `marula_jobs` (core_events::JOBS_NOTIFY_CHANNEL).
CREATE FUNCTION jobs_notify_worker() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('marula_jobs', NEW.id::text);
  RETURN NEW;
END;
$$;

CREATE TRIGGER trg_jobs_notify_worker
AFTER INSERT ON jobs
FOR EACH ROW EXECUTE FUNCTION jobs_notify_worker();
