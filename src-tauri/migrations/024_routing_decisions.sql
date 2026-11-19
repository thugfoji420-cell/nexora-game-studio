-- Routing decision evidence (Phase 2A.14)
--
-- One row per recommendation the Smart Brain produced, plus what the user did
-- with it and, when a real job was created from it, the job it was linked to.
-- Additive and optional: jobs and projects that never used the router have no
-- rows, and nothing is back-filled. Historical rows are evidence of what was
-- decided at a point in time; they are never re-derived from the current
-- provider/model registry.
--
-- The unique partial index makes a job belong to at most one decision, so a
-- link can never silently overwrite another decision's history. No foreign key
-- to jobs, matching migration 023: job retention deletes job rows, and an
-- orphaned decision simply reads as "job no longer present".
--
-- record_json is bounded (the writer refuses records over 8 KiB) and contains
-- only identifiers, outcome/confidence labels, candidate identities and the
-- evidence summary — never prompts, credentials or generated content.
-- Version: 24

BEGIN;

CREATE TABLE IF NOT EXISTS routing_decisions (
    decision_id TEXT PRIMARY KEY,
    schema_version INTEGER NOT NULL,
    decided_at_ms INTEGER NOT NULL,
    task_category TEXT NOT NULL,
    outcome TEXT NOT NULL,
    confidence TEXT NOT NULL,
    recommended_provider_id TEXT,
    recommended_model_id TEXT,
    selected_provider_id TEXT,
    selected_model_id TEXT,
    selection TEXT NOT NULL DEFAULT 'none'
        CHECK (selection IN ('none', 'recommended', 'alternative', 'dismissed')),
    job_id TEXT,
    output_evaluation TEXT NOT NULL DEFAULT 'unreviewed'
        CHECK (output_evaluation IN ('unreviewed', 'accepted', 'rejected', 'unknown')),
    rating INTEGER CHECK (rating IS NULL OR (rating BETWEEN 1 AND 5)),
    feedback_note TEXT,
    updated_at_ms INTEGER NOT NULL,
    record_json TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_routing_decisions_job
    ON routing_decisions(job_id) WHERE job_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_routing_decisions_decided
    ON routing_decisions(decided_at_ms);

CREATE INDEX IF NOT EXISTS idx_routing_decisions_task
    ON routing_decisions(task_category, decided_at_ms);

INSERT INTO schema_version (version, applied_at_ms)
VALUES (24, strftime('%s', 'now') * 1000);

COMMIT;
