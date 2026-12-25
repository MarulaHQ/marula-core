-- no-transaction
-- Concurrent partial index for direct project cost lines. CONCURRENTLY
-- avoids blocking reads and writes while the index is built; the file is
-- marked no-transaction so sqlx does not wrap it in a transaction block.
-- run_migrations repairs an invalid leftover concurrently before this runs,
-- preserving a valid pre-existing index.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_ticket_cost_lines_project
  ON ticket_cost_lines (org_id, project_id)
  WHERE project_id IS NOT NULL;
