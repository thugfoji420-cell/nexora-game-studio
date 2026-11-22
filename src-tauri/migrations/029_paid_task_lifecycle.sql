-- Paid texture task lifecycle
-- Version: 29
--
-- A Meshy retexture costs credits, so the job must remember what was sent and
-- what the provider answered, even across a crash:
--
-- submission_state  requested | accepted | unknown | rejected
--                   'requested' is written before the create request leaves the
--                   machine and 'unknown' when a transport failure leaves the
--                   outcome ambiguous. Either way the job is never resubmitted
--                   automatically, because the provider may already have billed.
-- submission_at_ms  when the create request was first attempted.
-- remote_state      the last provider status seen for provider_task_id.
-- cancel_state      local_only | confirmed | refused | not_reached. A local stop
--                   is never recorded as a cancelled remote task.
-- recovery_state    submission_unknown | not_submitted | remote_running |
--                   remote_unavailable | recovered | failed, so an interrupted
--                   job can be reattached to the task it already paid for.
--
-- All columns are additive and nullable; no existing row is rewritten.
PRAGMA foreign_keys = OFF;
BEGIN;

ALTER TABLE material_texture_jobs ADD COLUMN submission_state TEXT;
ALTER TABLE material_texture_jobs ADD COLUMN submission_at_ms INTEGER;
ALTER TABLE material_texture_jobs ADD COLUMN remote_state TEXT;
ALTER TABLE material_texture_jobs ADD COLUMN cancel_state TEXT;
ALTER TABLE material_texture_jobs ADD COLUMN recovery_state TEXT;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (29, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
