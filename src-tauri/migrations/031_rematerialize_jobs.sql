-- Re-materialization jobs
-- Version: 31
--
-- Applying a procedural recipe to an asset that already exists is its own
-- operation: it reads a source asset, writes a new one, and must prove the
-- geometry did not move. Its row keeps the source, the recipe parameters and the
-- before/after geometry used for that proof.
--
-- The jobs CHECK constraint (rebuilt in migration 30) does not know the new type
-- yet, so it is rebuilt once more with the same layout plus `material.rematerialize`.

PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;

CREATE TABLE jobs_v31 (
    job_id TEXT PRIMARY KEY,
    job_type TEXT NOT NULL CHECK (job_type IN ('diagnostic.delay', 'provider.diagnostic', 'image.generate', 'video.generate', 'model3d.generate', 'model3d.processing', 'hunyuan.generate', 'material.texture', 'procedural.asset', 'material.rematerialize')),
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'completed', 'failed', 'cancelled')),
    payload_json TEXT NOT NULL,
    payload_version INTEGER NOT NULL DEFAULT 1,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    started_at_ms INTEGER,
    completed_at_ms INTEGER,
    progress INTEGER NOT NULL DEFAULT 0 CHECK (progress BETWEEN 0 AND 100),
    attempt_count INTEGER NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    max_attempts INTEGER NOT NULL CHECK (max_attempts BETWEEN 1 AND 5),
    error_code TEXT,
    error_message TEXT,
    cancellation_requested INTEGER NOT NULL DEFAULT 0 CHECK (cancellation_requested IN (0, 1)),
    retryable INTEGER NOT NULL DEFAULT 0 CHECK (retryable IN (0, 1)),
    owner_token TEXT,
    processing_stage TEXT,
    not_before_ms INTEGER,
    quota_parks INTEGER NOT NULL DEFAULT 0,
    quota_park_since_ms INTEGER
);

INSERT INTO jobs_v31 (
    job_id, job_type, status, payload_json, payload_version,
    created_at_ms, updated_at_ms, started_at_ms, completed_at_ms,
    progress, attempt_count, max_attempts, error_code, error_message,
    cancellation_requested, retryable, owner_token, processing_stage,
    not_before_ms, quota_parks, quota_park_since_ms
)
SELECT
    job_id, job_type, status, payload_json, payload_version,
    created_at_ms, updated_at_ms, started_at_ms, completed_at_ms,
    progress, attempt_count, max_attempts, error_code, error_message,
    cancellation_requested, retryable, owner_token, processing_stage,
    not_before_ms, quota_parks, quota_park_since_ms
FROM jobs;

DROP TABLE jobs;
ALTER TABLE jobs_v31 RENAME TO jobs;
CREATE INDEX idx_jobs_claim ON jobs(status, created_at_ms);

CREATE TABLE IF NOT EXISTS material_rematerialize_jobs (
    job_id TEXT PRIMARY KEY REFERENCES jobs(job_id),
    source_asset_id TEXT NOT NULL,
    preset TEXT NOT NULL,
    params_json TEXT NOT NULL,
    stage TEXT NOT NULL DEFAULT 'queued',
    asset_id TEXT,
    output_glb_path TEXT,
    report_path TEXT,
    log_path TEXT,
    geometry_before_json TEXT,
    geometry_after_json TEXT,
    error_code TEXT,
    error_message TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (31, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
