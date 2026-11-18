-- Configuration evidence for the provider availability ladder
--
-- `Tested` is a claim about an exact provider/model/endpoint configuration,
-- not about a provider id in general. A finished job proves nothing unless it
-- records what it actually ran with, so creation writes the stable fingerprint
-- here. Jobs without a row (legacy work, out-of-band inserts) stay at their
-- probed rung: historical success is never retroactively treated as proof.
--
-- No foreign key, deliberately: job retention deletes job rows while this
-- evidence is meaningless without its job, and the evidence query joins the
-- jobs table, so orphan rows simply stop counting.
-- Version: 22

BEGIN;

CREATE TABLE IF NOT EXISTS job_configurations (
    job_id TEXT PRIMARY KEY,
    provider_id TEXT NOT NULL,
    configuration_fingerprint TEXT NOT NULL,
    recorded_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_job_configurations_provider
    ON job_configurations(provider_id, configuration_fingerprint);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (22, strftime('%s', 'now') * 1000);

COMMIT;
