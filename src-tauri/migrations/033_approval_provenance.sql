-- Approval provenance and autonomy consent
-- Version: 33
--
-- Phase 1 (integrity and governance). An approval row must say WHO decided and
-- WHY it was allowed, because the Dashboard could previously call the approval
-- command itself and the row still read `approved_by = 'user'`.
--
-- decision_source  user | autonomy_consent | legacy
-- actor_type       user | system | legacy
-- approval_stage   image_handoff | model3d_final | texture_output | unknown
-- consent_id       the autonomy consent that authorized a system decision
-- provenance_json  bounded evidence (surface, plan reference, migration note)
--
-- All columns are additive and nullable. Existing rows are labelled `legacy`,
-- never `user`: their provenance cannot be reconstructed, so claiming a human
-- decision for them would be exactly the defect this migration fixes.
PRAGMA foreign_keys = OFF;
BEGIN;

ALTER TABLE asset_approvals ADD COLUMN decision_source TEXT;
ALTER TABLE asset_approvals ADD COLUMN actor_type TEXT;
ALTER TABLE asset_approvals ADD COLUMN actor_id TEXT;
ALTER TABLE asset_approvals ADD COLUMN approval_stage TEXT;
ALTER TABLE asset_approvals ADD COLUMN consent_id TEXT;
ALTER TABLE asset_approvals ADD COLUMN decision_at_ms INTEGER;
ALTER TABLE asset_approvals ADD COLUMN provenance_json TEXT;
ALTER TABLE asset_approvals ADD COLUMN revoked_at_ms INTEGER;

-- Row-level backfill: no history is rewritten, only labelled.
UPDATE asset_approvals
SET actor_type = 'legacy',
    decision_source = 'legacy',
    decision_at_ms = COALESCE(approved_at_ms, updated_at_ms),
    provenance_json = '{"migrated":"033","note":"approval predates provenance recording"}'
WHERE actor_type IS NULL;

-- Stage follows the asset's media kind, which is what the gate checked before.
UPDATE asset_approvals
SET approval_stage = COALESCE((
    SELECT CASE assets.media_kind
        WHEN 'image' THEN 'image_handoff'
        WHEN 'model3d' THEN 'model3d_final'
        ELSE 'texture_output'
    END
    FROM assets WHERE assets.asset_id = asset_approvals.asset_id
), 'unknown')
WHERE approval_stage IS NULL;

-- One explicit autonomy grant, scoped to a plan and time-bounded. A grant is
-- never inferred: it is created by a user action in the Dashboard, recorded
-- here, and required by every system-sourced approval.
CREATE TABLE autonomy_consents (
    consent_id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    plan_ref TEXT,
    surface TEXT NOT NULL,
    granted_at_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    revoked_at_ms INTEGER
);
CREATE INDEX idx_autonomy_consents_scope ON autonomy_consents(scope, expires_at_ms);

-- The single definition of an approval that may open a mandatory gate.
-- A system decision is only valid while it still names its consent; a row with
-- no provenance is `legacy` (pre-Phase-1) and is accepted as historical fact,
-- never as a new decision.
CREATE VIEW valid_asset_approvals AS
SELECT a.asset_id,
       a.status,
       -- A legacy row (written before this migration, or by an older fixture)
       -- has no stage, so it resolves from the asset's media kind: exactly the
       -- predicate the old gates used. New rows always write their stage.
       COALESCE(a.approval_stage, CASE assets.media_kind
           WHEN 'image' THEN 'image_handoff'
           WHEN 'model3d' THEN 'model3d_final'
           ELSE 'texture_output'
       END) AS approval_stage,
       a.actor_type,
       a.decision_source,
       a.consent_id,
       a.approved_job_id,
       a.approved_at_ms,
       a.updated_at_ms
FROM asset_approvals a
LEFT JOIN assets ON assets.asset_id = a.asset_id
WHERE a.status = 'approved'
  AND COALESCE(a.actor_type, 'legacy') IN ('user', 'system', 'legacy')
  AND (
      COALESCE(a.actor_type, 'legacy') <> 'system'
      OR (a.decision_source = 'autonomy_consent' AND a.consent_id IS NOT NULL)
  );

INSERT INTO schema_version (version, applied_at_ms)
VALUES (33, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
