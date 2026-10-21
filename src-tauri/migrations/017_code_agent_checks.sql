-- Migration 17: post-run auto-check results per code-agent run.
-- Version: 17
--
-- After every code-agent run the dashboard runs the project's own Build /
-- Test / Lint commands and shows a green/red badge. Those results used to
-- live only in the chat; the Autopilot self-fix watch now needs them
-- persisted so a scan can notice that the LAST run left red checks and
-- start an automatic maintenance fix run for them.
--
-- Recording is idempotent per run (the writer replaces the run's rows), and
-- a run that is itself a maintenance fix run is recognized by its task text
-- (see `maintenance::FIX_TASK_PREFIX`) so Autopilot never loops on it.

CREATE TABLE IF NOT EXISTS code_agent_checks (
    check_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL REFERENCES code_agent_runs(run_id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    command TEXT NOT NULL,
    ok INTEGER NOT NULL CHECK (ok IN (0, 1)),
    failure TEXT,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_code_agent_checks_run
    ON code_agent_checks(run_id, created_at_ms DESC);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (17, strftime('%s', 'now') * 1000);
