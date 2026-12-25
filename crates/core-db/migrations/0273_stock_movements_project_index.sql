-- no-transaction
-- Concurrent partial index for movements anchored to a project. CONCURRENTLY
-- avoids blocking reads and writes while the index is built; the file is
-- marked no-transaction so sqlx does not wrap it in a transaction block.
-- run_migrations repairs an invalid leftover concurrently before this runs,
-- preserving a valid pre-existing index.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_stock_movements_project
  ON stock_movements (org_id, project_id)
  WHERE project_id IS NOT NULL;
