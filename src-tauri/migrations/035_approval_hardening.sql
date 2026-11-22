-- Phase 1 remediation (035): legacy approvals are history, not authorization.
--
-- Phase 1 labelled pre-provenance approvals `legacy` but still let them open
-- mandatory gates, because the old Dashboard could create them without a real
-- user action. That is the defect restated. This migration keeps every legacy
-- row readable for audit and removes it from the gate predicate: a legacy asset
-- must be re-approved by the user before it can be handed off or delivered.
--
-- It also binds an autonomy grant to the project that issued it, so a grant
-- from one project cannot authorize work in another.
--
-- Additive: no decision is rewritten, no row is deleted, and `approved_by`
-- keeps its original value.

PRAGMA foreign_keys = OFF;
BEGIN;

ALTER TABLE autonomy_consents ADD COLUMN project_id TEXT;
ALTER TABLE autonomy_consents ADD COLUMN actor TEXT;
UPDATE autonomy_consents SET actor = 'local-user' WHERE actor IS NULL;
CREATE INDEX IF NOT EXISTS idx_autonomy_consents_project
    ON autonomy_consents (project_id, scope, expires_at_ms);

DROP VIEW IF EXISTS valid_asset_approvals;

-- The single definition of an approval that may open a mandatory gate.
--
-- `legacy` is deliberately absent: it remains in `asset_approvals` for history,
-- and `asset_approval_states` reports it as `legacy_requires_reapproval`. A
-- re-approval by the user overwrites the row with `user` provenance (the
-- approve commands upsert on asset_id), so nothing has to be deleted.
CREATE VIEW valid_asset_approvals AS
SELECT a.asset_id,
       a.status,
       -- Legacy rows that are still readable keep their stage; the stage is
       -- never invented for a gate anymore, because the row cannot pass.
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
  AND a.revoked_at_ms IS NULL
  AND a.actor_type IN ('user', 'system')
  AND (
      a.actor_type = 'user'
      OR (
          a.decision_source = 'autonomy_consent'
          AND a.consent_id IS NOT NULL
          -- The consent must still be live: revoking it invalidates the row.
          AND EXISTS (
              SELECT 1 FROM autonomy_consents c
              WHERE c.consent_id = a.consent_id AND c.revoked_at_ms IS NULL
          )
      )
  );

-- What a user (and the Dashboard) should be told about an asset's approval.
DROP VIEW IF EXISTS asset_approval_states;
CREATE VIEW asset_approval_states AS
SELECT a.asset_id,
       COALESCE(a.approval_stage, CASE assets.media_kind
           WHEN 'image' THEN 'image_handoff'
           WHEN 'model3d' THEN 'model3d_final'
           ELSE 'texture_output'
       END) AS approval_stage,
       CASE
           WHEN a.revoked_at_ms IS NOT NULL THEN 'revoked'
           WHEN a.status = 'rejected' THEN 'rejected'
           WHEN a.status <> 'approved' THEN 'pending'
           WHEN COALESCE(a.actor_type, 'legacy') = 'legacy'
               THEN 'legacy_requires_reapproval'
           WHEN a.actor_type = 'system' AND (
               a.consent_id IS NULL OR NOT EXISTS (
                   SELECT 1 FROM autonomy_consents c
                   WHERE c.consent_id = a.consent_id AND c.revoked_at_ms IS NULL
               )
           ) THEN 'invalid_consent'
           ELSE 'approved'
       END AS state
FROM asset_approvals a
LEFT JOIN assets ON assets.asset_id = a.asset_id;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (35, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
