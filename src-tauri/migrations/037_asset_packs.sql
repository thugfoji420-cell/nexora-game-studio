-- R10-G3: genre-agnostic asset pack orchestration.
--
-- Additive only: two new tables for pack plans and pack members.
-- Nothing here alters jobs, assets, orchestration plans/tasks, approvals
-- or provenance. Pack members link to canonical jobs by job_id and to
-- validated output assets through the existing asset_provenance table;
-- no linkage is duplicated into a parallel execution record.

CREATE TABLE IF NOT EXISTS pack_plans (
    pack_id            TEXT PRIMARY KEY,
    project_id         TEXT NOT NULL,
    goal               TEXT NOT NULL,
    state              TEXT NOT NULL,
    revision           INTEGER NOT NULL DEFAULT 1,
    style_json         TEXT NOT NULL DEFAULT '{}',
    hard_constraints_json TEXT NOT NULL DEFAULT '[]',
    reference_ids_json TEXT NOT NULL DEFAULT '[]',
    approved_by        TEXT,
    approved_at_ms     INTEGER,
    approved_revision  INTEGER,
    pack_approval_required INTEGER NOT NULL DEFAULT 0,
    cancelled          INTEGER NOT NULL DEFAULT 0,
    validation_json    TEXT,
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS pack_members (
    member_id          TEXT PRIMARY KEY,
    pack_id            TEXT NOT NULL REFERENCES pack_plans(pack_id),
    position           INTEGER NOT NULL,
    capability         TEXT NOT NULL,
    prompt             TEXT NOT NULL,
    required           INTEGER NOT NULL DEFAULT 1,
    depends_on_json    TEXT NOT NULL DEFAULT '[]',
    optional_depends_on_json TEXT NOT NULL DEFAULT '[]',
    style_override_json TEXT NOT NULL DEFAULT '{}',
    task_id            TEXT,
    member_state       TEXT NOT NULL,
    job_id             TEXT,
    attempts           INTEGER NOT NULL DEFAULT 0,
    max_attempts       INTEGER NOT NULL DEFAULT 2,
    approval_required  INTEGER NOT NULL DEFAULT 0,
    approved_by        TEXT,
    approved_at_ms     INTEGER,
    approved_revision  INTEGER,
    output_asset_id    TEXT,
    error_kind         TEXT,
    error_detail       TEXT,
    validation_json    TEXT,
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_pack_members_pack
    ON pack_members (pack_id, position);

CREATE INDEX IF NOT EXISTS idx_pack_plans_project
    ON pack_plans (project_id, created_at_ms);

INSERT OR IGNORE INTO schema_version (version, applied_at_ms)
VALUES (37, strftime('%s', 'now') * 1000);
