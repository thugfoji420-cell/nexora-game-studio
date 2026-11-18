-- Consecutive-quota-park streak on the job row
--
-- A refusal did no work, so the park hands its attempt back and the attempt
-- budget cannot end a job whose key is simply dead. Two values bound the wait
-- instead: how many parks the job has been through in a row, and when that run
-- started. Both are measured from the FIRST park of the streak, not from the
-- job's creation — a job that sat behind other work for hours must still get
-- its own bounded window of waiting, and a job parked for one long daily window
-- must not be failed for having waited that window.
--
-- `quota_parks` starts at 0 for every existing row; `quota_park_since_ms` is
-- NULL until the job's first park. A manual retry clears both, because a person
-- asking again is a fresh decision to wait.
-- Version: 21

BEGIN;

ALTER TABLE jobs ADD COLUMN quota_parks INTEGER NOT NULL DEFAULT 0;
ALTER TABLE jobs ADD COLUMN quota_park_since_ms INTEGER;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (21, strftime('%s', 'now') * 1000);

COMMIT;
