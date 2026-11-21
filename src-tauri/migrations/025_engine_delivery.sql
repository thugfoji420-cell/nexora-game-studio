-- Engine-agnostic delivery history
-- Version: 25
--
-- `unity_deliveries` predates multi-engine delivery; rather than a second
-- parallel history table, the existing rows gain the engine they belong to and
-- the concrete file that was written. Unity columns keep their names and hold
-- the project/destination for every engine.

PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;

ALTER TABLE unity_deliveries ADD COLUMN engine TEXT NOT NULL DEFAULT 'unity';
ALTER TABLE unity_deliveries ADD COLUMN target_path TEXT;
ALTER TABLE unity_deliveries ADD COLUMN target_format TEXT;
ALTER TABLE unity_deliveries ADD COLUMN conversion_note TEXT;
ALTER TABLE unity_deliveries ADD COLUMN verification_note TEXT;

CREATE INDEX IF NOT EXISTS idx_unity_deliveries_engine
    ON unity_deliveries(engine, asset_id);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (25, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
