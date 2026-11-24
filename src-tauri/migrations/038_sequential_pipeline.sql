-- Sequential pipeline orchestration (master pipeline task).
--
-- Additive only: two new tables for the automatic sequential lifecycle
-- A1111 -> Hunyuan3D -> Blender -> game-engine delivery with human approval
-- checkpoints. Nothing here alters jobs, assets, approvals, provenance,
-- deliveries or any existing table. Stage linkage references canonical
-- job/asset rows by id; no execution data is duplicated.

CREATE TABLE IF NOT EXISTS sequential_pipelines (
    pipeline_id            TEXT PRIMARY KEY,
    project_id             TEXT NOT NULL,
    state                  TEXT NOT NULL,
    spec_json              TEXT NOT NULL DEFAULT '{}',
    image_job_id           TEXT,
    image_asset_id         TEXT,
    image_checksum         TEXT,
    image_approval_at_ms   INTEGER,
    hunyuan_job_id         TEXT,
    model_asset_id         TEXT,
    model_checksum         TEXT,
    processing_job_id      TEXT,
    processed_asset_id     TEXT,
    processed_checksum     TEXT,
    final_approval_at_ms   INTEGER,
    delivery_id            TEXT,
    delivery_engine        TEXT,
    unity_project_root     TEXT,
    failure_reason         TEXT,
    created_at_ms          INTEGER NOT NULL,
    updated_at_ms          INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sequential_pipeline_events (
    event_id     INTEGER PRIMARY KEY AUTOINCREMENT,
    pipeline_id  TEXT NOT NULL REFERENCES sequential_pipelines(pipeline_id),
    from_state   TEXT NOT NULL,
    to_state     TEXT NOT NULL,
    detail       TEXT NOT NULL DEFAULT '',
    recorded_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_sequential_pipelines_project
    ON sequential_pipelines (project_id, created_at_ms);

CREATE INDEX IF NOT EXISTS idx_sequential_pipeline_events_pipeline
    ON sequential_pipeline_events (pipeline_id, event_id);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (38, strftime('%s', 'now') * 1000);
