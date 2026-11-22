-- Phase 2: durable orchestration record.
--
-- One plan row per user request that the Smart Brain decomposed, and one task
-- row per unit of work. The plan stores the canonical routing decision so a
-- later reader can see which provider was chosen, by which authority and why;
-- tasks reference the real durable job once one exists rather than duplicating
-- its state.
--
-- Additive only: nothing here alters jobs, assets, approvals or provenance.

CREATE TABLE IF NOT EXISTS orchestration_plans (
    plan_id            TEXT PRIMARY KEY,
    project_id         TEXT NOT NULL,
    goal               TEXT NOT NULL,
    task_kind          TEXT NOT NULL,
    state              TEXT NOT NULL,
    route_provider     TEXT,
    route_model        TEXT,
    route_basis        TEXT NOT NULL,
    route_reason       TEXT NOT NULL,
    decision_authority TEXT NOT NULL,
    created_at_ms      INTEGER NOT NULL,
    updated_at_ms      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS orchestration_tasks (
    task_id          TEXT PRIMARY KEY,
    plan_id          TEXT NOT NULL,
    position         INTEGER NOT NULL,
    agent            TEXT NOT NULL,
    capability       TEXT NOT NULL,
    depends_on_json  TEXT NOT NULL DEFAULT '[]',
    provider_id      TEXT,
    model            TEXT,
    state            TEXT NOT NULL,
    attempts         INTEGER NOT NULL DEFAULT 0,
    max_attempts     INTEGER NOT NULL DEFAULT 2,
    input_refs_json  TEXT NOT NULL DEFAULT '[]',
    output_refs_json TEXT NOT NULL DEFAULT '[]',
    job_id           TEXT,
    error_kind       TEXT,
    error_detail     TEXT,
    started_at_ms    INTEGER,
    finished_at_ms   INTEGER,
    created_at_ms    INTEGER NOT NULL,
    updated_at_ms    INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_orchestration_tasks_plan
    ON orchestration_tasks (plan_id, position);

CREATE INDEX IF NOT EXISTS idx_orchestration_plans_created
    ON orchestration_plans (created_at_ms);
