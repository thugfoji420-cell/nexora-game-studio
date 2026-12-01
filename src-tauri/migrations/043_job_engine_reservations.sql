-- Durable job rows reserved before any engine side effect (043)
--
-- A local image job has to start A1111 before it can pin a checkpoint or be
-- admitted: the engine must answer before those facts exist. That ordering used
-- to mean the start (and the launched python child behind it) could happen with
-- no job record at all, so a crash mid-startup left an engine running for a job
-- nothing could name, cancel, retry or explain.
--
-- `reserved_at_ms` marks a row the creating command holds. The row is durable
-- from before the start, committed with the user's own request, and NOT
-- claimable by the worker until the same row is released in place after
-- admission. NULL means "not reserved", which is every row this column did not
-- exist for and every row after release.
--
-- Only a queued row carries a hold: release and every failure clear it, and
-- `claim` never sees a reserved row, so a retry can never inherit a stale hold.
-- A hold that outlives its TTL belongs to a command that is gone; the worker
-- fails it instead of leaving a row nothing can claim.
--
-- Version: 43

BEGIN;

ALTER TABLE jobs ADD COLUMN reserved_at_ms INTEGER;

CREATE INDEX idx_jobs_reserved ON jobs(reserved_at_ms) WHERE reserved_at_ms IS NOT NULL;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (43, strftime('%s', 'now') * 1000);

COMMIT;
