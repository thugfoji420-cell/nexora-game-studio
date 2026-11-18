-- Provider-window gate on the queue
--
-- A provider that refuses a request (429, quota) generates nothing, so the job
-- is re-queued behind the provider's own reset time instead of being failed: it
-- keeps its attempt and waits for its window. The gate has to live on the row
-- because the worker must not claim the job before then, and nothing may sit on
-- a worker thread for hours waiting it out.
--
-- NULL means "claimable now", which is every job not waiting on a provider
-- window. Only a queued row ever carries a value; `claim` clears it on the way
-- to running, so a failed job has none and a manual retry needs to clear none.
-- Version: 19

BEGIN;

ALTER TABLE jobs ADD COLUMN not_before_ms INTEGER;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (19, strftime('%s', 'now') * 1000);

COMMIT;
