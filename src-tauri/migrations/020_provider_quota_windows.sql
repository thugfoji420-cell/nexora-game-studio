-- Per-provider quota windows
--
-- One job refused by a provider's 429 names the reset time. Without a record
-- per provider, every other queued job for that provider still submits, burns
-- an attempt and is refused identically. The window lives here once, and both
-- the claim gate and the failover chain honour it: nothing is submitted to a
-- provider while its stated window is shut.
--
-- A row only ever moves forward (MAX on resume_at_ms): a later, longer claim
-- from the same provider wins, a shorter one cannot reopen a window early.
-- Version: 20

BEGIN;

CREATE TABLE IF NOT EXISTS provider_quota_windows (
    provider_id TEXT PRIMARY KEY,
    resume_at_ms INTEGER NOT NULL,
    message TEXT NOT NULL,
    recorded_at_ms INTEGER NOT NULL
);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (20, strftime('%s', 'now') * 1000);

COMMIT;
