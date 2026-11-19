-- Resource admission evidence for each job (Phase 2A.12)
--
-- A job's resource decision is historical evidence: it says what the machine
-- looked like and what the advisory layer recommended when the job was
-- created. It is never re-derived from the current machine, so a finished job
-- keeps the answer it was given even after RAM, VRAM or the provider changed.
--
-- Optional by design: jobs created before this migration (or by a build where
-- the advisory layer could not measure anything) have no row and read as
-- "no admission recorded", never as "safe".
--
-- No foreign key, deliberately, matching migration 022: job retention deletes
-- job rows, and an orphaned evidence row simply stops being read.
-- Version: 23

BEGIN;

CREATE TABLE IF NOT EXISTS job_resource_admissions (
    job_id TEXT PRIMARY KEY,
    schema_version INTEGER NOT NULL,
    recorded_at_ms INTEGER NOT NULL,
    record_json TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_job_resource_admissions_recorded
    ON job_resource_admissions(recorded_at_ms);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (23, strftime('%s', 'now') * 1000);

COMMIT;
