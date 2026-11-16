-- Deferrable retry window
--
-- A provider can answer 429 with a RetryInfo delay that is far longer than the
-- worker may hold a thread (observed live: 38,447s). Failing the job there
-- throws away a generation whose quota comes back hours later, so such a job is
-- re-queued and parked until the provider's own reset time instead. The gate has
-- to live on the row: the worker must not claim it before then, and nothing may
-- sit on a worker thread for hours waiting it out.
--
-- NULL means "claimable now", which is every job that is not waiting on a
-- provider window.
-- Version: 19

BEGIN;

ALTER TABLE jobs ADD COLUMN not_before_ms INTEGER;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (19, strftime('%s', 'now') * 1000);

COMMIT;
