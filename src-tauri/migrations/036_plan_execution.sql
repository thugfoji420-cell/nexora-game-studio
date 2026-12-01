-- R10-G1: plan execution loop foundation.
--
-- Additive only: two nullable approval-audit columns on the existing
-- orchestration_tasks table. Existing rows keep their exact semantics
-- (NULL means "never released through the plan approval path").
-- No change to jobs, assets, approvals or provenance.

ALTER TABLE orchestration_tasks ADD COLUMN approved_by TEXT;
ALTER TABLE orchestration_tasks ADD COLUMN approved_at_ms INTEGER;

INSERT OR IGNORE INTO schema_version (version, applied_at_ms)
VALUES (36, strftime('%s', 'now') * 1000);
