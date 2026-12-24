-- no-transaction
-- Clear a previous or failed concurrent build so the next migration can
-- rebuild an invalid leftover instead of letting IF NOT EXISTS skip it.
DROP INDEX CONCURRENTLY IF EXISTS idx_stock_movements_project;
