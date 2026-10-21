-- Job-log retention (job history auto-deletes daily; manual delete per job).
--
-- Job rows could never be deleted when anything referenced them: provenance
-- held FOREIGN KEY (generating_job_id) REFERENCES jobs ON DELETE RESTRICT and
-- approvals held a plain REFERENCES jobs, so the record of any job that
-- generated an asset was un-deletable. The job id stays on both tables as
-- informational asset history (product decision: keep asset history, delete
-- the job record and its logs).
-- Version: 15

BEGIN;

CREATE TABLE asset_provenance_v15 (
    asset_id TEXT PRIMARY KEY,
    parent_asset_id TEXT,
    source_type TEXT NOT NULL CHECK (source_type = 'generated'),
    provider_id TEXT NOT NULL,
    provider_version TEXT NOT NULL,
    model_identifier TEXT,
    provider_license_state TEXT,
    provider_license_ref TEXT,
    model_license_state TEXT,
    model_license_ref TEXT,
    commercial_use_allowed INTEGER CHECK (commercial_use_allowed IN (0, 1) OR commercial_use_allowed IS NULL),
    prompt TEXT NOT NULL CHECK (length(prompt) BETWEEN 1 AND 2000),
    negative_prompt TEXT CHECK (length(negative_prompt) <= 2000),
    actual_seed INTEGER NOT NULL CHECK (actual_seed >= 0),
    generation_settings_version INTEGER NOT NULL CHECK (generation_settings_version = 1),
    generation_settings_json TEXT NOT NULL CHECK (length(generation_settings_json) BETWEEN 2 AND 16384),
    generating_job_id TEXT NOT NULL,
    generated_at_ms INTEGER NOT NULL,
    FOREIGN KEY (asset_id) REFERENCES assets(asset_id) ON DELETE CASCADE,
    FOREIGN KEY (parent_asset_id) REFERENCES assets(asset_id) ON DELETE SET NULL
);

INSERT INTO asset_provenance_v15 SELECT * FROM asset_provenance;
DROP TABLE asset_provenance;
ALTER TABLE asset_provenance_v15 RENAME TO asset_provenance;
CREATE INDEX idx_asset_provenance_job ON asset_provenance(generating_job_id, asset_id);

CREATE TABLE asset_approvals_v15 (
    asset_id TEXT PRIMARY KEY REFERENCES assets(asset_id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected')),
    approved_by TEXT,
    approved_at_ms INTEGER,
    rejection_reason TEXT,
    approved_job_id TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);

INSERT INTO asset_approvals_v15 SELECT * FROM asset_approvals;
DROP TABLE asset_approvals;
ALTER TABLE asset_approvals_v15 RENAME TO asset_approvals;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (15, strftime('%s', 'now') * 1000);

COMMIT;
