-- 044: one project-wide ownership epoch, used to fence writes made by a session
-- whose project ownership has been superseded.
--
-- A lock file proves which session owns the project, but a file read cannot be
-- part of the same atomic step as a SQLite write. This row is that step: every
-- successful open advances `epoch` inside its own write transaction, and every
-- pack write names the epoch its session published. Because the advance and the
-- fenced write are both SQLite writes on this database, SQLite orders them: a
-- superseded session's statement either commits before the advance or affects no
-- rows after it. Additive only: one table, one row, no data rewritten.

CREATE TABLE IF NOT EXISTS project_fence (
    id    INTEGER PRIMARY KEY CHECK (id = 1),
    epoch INTEGER NOT NULL DEFAULT 0 CHECK (epoch >= 0)
);

INSERT OR IGNORE INTO project_fence (id, epoch) VALUES (1, 0);

INSERT OR IGNORE INTO schema_version (version, applied_at_ms)
VALUES (44, strftime('%s', 'now') * 1000);
