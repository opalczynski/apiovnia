-- The History panel query is `... FROM request_history ORDER BY executed_at
-- DESC LIMIT ?` with no WHERE clause, so the existing composite index
-- `(request_id, executed_at DESC)` can't serve it — SQLite falls back to a
-- scan + top-N. A dedicated index on `executed_at DESC` lets the planner walk
-- the index in order and stop at LIMIT. Small win at the current 200/1000 cap,
-- free as history grows. Additive, index-only — no data change.
CREATE INDEX IF NOT EXISTS idx_history_executed_at
    ON request_history(executed_at DESC);
