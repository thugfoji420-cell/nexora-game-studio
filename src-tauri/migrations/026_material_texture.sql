-- Material & texture pipeline
-- Version: 26
--
-- One row per texture job: the model it textured, the texture image it sampled,
-- the separate output asset it produced, the UV decision that was made and the
-- maps that were actually generated. The source model is never referenced as an
-- output, so it cannot be overwritten by a texturing run.

PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;

CREATE TABLE IF NOT EXISTS material_texture_jobs (
    job_id TEXT PRIMARY KEY,
    source_asset_id TEXT NOT NULL,
    texture_asset_id TEXT,
    output_asset_id TEXT,
    mode TEXT NOT NULL,
    prompt TEXT,
    style TEXT NOT NULL,
    resolution INTEGER NOT NULL,
    quality TEXT NOT NULL,
    requested_maps_json TEXT NOT NULL,
    applied_maps_json TEXT,
    missing_maps_json TEXT,
    uv_method TEXT,
    uv_report_json TEXT,
    provider_id TEXT,
    provider_selection_json TEXT,
    blender_log_path TEXT,
    report_path TEXT,
    output_glb_path TEXT,
    processing_stage TEXT,
    error_code TEXT,
    error_message TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    started_at_ms INTEGER,
    completed_at_ms INTEGER
);

CREATE INDEX IF NOT EXISTS idx_material_texture_jobs_source
    ON material_texture_jobs(source_asset_id, created_at_ms DESC);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (26, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
