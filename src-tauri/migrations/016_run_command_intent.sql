-- Migration 16: allow the run_command step intent on code_agent_steps.
-- The chat agent can now run user-approved terminal commands (see
-- command_exec.rs), but the migration-14 CHECK constraint rejects the new
-- 'run_command' intent and would fail every command step's audit write.
-- The CHECK is widened via table rebuild (SQLite cannot alter constraints).

PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;

CREATE TABLE code_agent_steps_v16 (
    step_id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL REFERENCES code_agent_runs(run_id) ON DELETE CASCADE,
    step_index INTEGER NOT NULL CHECK (step_index >= 0),
    intent TEXT NOT NULL CHECK (intent IN ('plan', 'read_files', 'write_files', 'syntax_check', 'run_command', 'finalize', 'fail')),
    summary TEXT NOT NULL,
    files_involved TEXT NOT NULL DEFAULT '',  -- comma-separated relative paths
    model_input_tokens INTEGER,
    model_output_tokens INTEGER,
    duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
    error_message TEXT,
    created_at_ms INTEGER NOT NULL
);

INSERT INTO code_agent_steps_v16 (
    step_id, run_id, step_index, intent, summary, files_involved,
    model_input_tokens, model_output_tokens, duration_ms, error_message,
    created_at_ms
)
SELECT
    step_id, run_id, step_index, intent, summary, files_involved,
    model_input_tokens, model_output_tokens, duration_ms, error_message,
    created_at_ms
FROM code_agent_steps;

DROP TABLE code_agent_steps;
ALTER TABLE code_agent_steps_v16 RENAME TO code_agent_steps;

CREATE INDEX IF NOT EXISTS idx_code_agent_steps_run
    ON code_agent_steps(run_id, step_index);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (16, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
