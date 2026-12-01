-- Consent retirement lifecycle (039).
--
-- Phase 2 follow-up to the full_game provenance fix. Two things were missing
-- once a grant was retired:
--
-- 1. The gate view treated a *revoked* consent as dead but never looked at its
--    expiry, so a grant that simply ran out of time kept authorizing system
--    approvals forever. The TTL was enforced when the decision was made
--    (approval::validate_consent) and then forgotten by every later read. The
--    view now requires a live grant: not revoked AND not expired.
--
-- 2. Every invalid grant was reported as one word — `invalid_consent` — with no
--    way to tell "you cancelled it" from "it timed out" from "the run finished
--    and retired it". `asset_approval_states` now also reports the consent's own
--    lifecycle, and `autonomy_consents.retired_reason` records why a grant was
--    retired so a later reader can explain it instead of guessing.
--
-- Historical facts are untouched: no approval row is rewritten, no delivery row
-- is deleted, and `approved_by` keeps its original value. A retirement reason is
-- recorded for future retirements only; grants retired before this migration
-- keep a NULL reason and are described as retired, without inventing a cause.
--
-- Additive and replay-safe: the views are dropped and recreated (so this file
-- can run against a schema that already carries the column), and the column
-- itself is added by the migration runner behind a presence check — SQLite has
-- no `ADD COLUMN IF NOT EXISTS`, and this project's downgrade fixtures replay
-- migrations over an existing schema.
--
-- Column (added by `ProjectState::run_migrations` when absent):
--   autonomy_consents.retired_reason TEXT
--   why a grant stopped authorizing work: flow_completed | flow_failed |
--   user_revoked. NULL means it was retired before this migration recorded a
--   reason, or it has not been retired at all.

PRAGMA foreign_keys = OFF;
BEGIN;

DROP VIEW IF EXISTS valid_asset_approvals;

-- The single definition of an approval that may open a mandatory gate.
--
-- Unchanged from 035 except for the last predicate: a system decision is valid
-- only while the consent that authorized it is live. `revoked_at_ms IS NULL`
-- covers explicit retirement; `expires_at_ms` covers the TTL. A grant that
-- lapsed is exactly as invalid as one that was taken away, and the gate must
-- not depend on when it happens to be read.
CREATE VIEW valid_asset_approvals AS
SELECT a.asset_id,
       a.status,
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
          AND EXISTS (
              SELECT 1 FROM autonomy_consents c
              WHERE c.consent_id = a.consent_id
                AND c.revoked_at_ms IS NULL
                AND c.expires_at_ms > CAST(strftime('%s', 'now') AS INTEGER) * 1000
          )
      )
  );

DROP VIEW IF EXISTS asset_approval_states;

-- What a user (and the Dashboard) should be told about an asset's approval.
--
-- `state` keeps its 035 vocabulary so existing readers do not change meaning.
-- The new columns answer the question that vocabulary could not: *why* is this
-- authorization invalid, and when did that happen?
--
--   consent_state  not_applicable (a user decision needs no grant)
--                  active         | expired | revoked | missing
--   consent_*      the grant's own timestamps and the recorded reason
--
-- `missing` is a system row that no longer names a grant it can find; it is
-- never treated as trusted.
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
               a.consent_id IS NULL
               OR NOT EXISTS (
                   SELECT 1 FROM autonomy_consents c
                   WHERE c.consent_id = a.consent_id
                     AND c.revoked_at_ms IS NULL
                     AND c.expires_at_ms > CAST(strftime('%s', 'now') AS INTEGER) * 1000
               )
           ) THEN 'invalid_consent'
           ELSE 'approved'
       END AS state,
       CASE
           WHEN COALESCE(a.actor_type, 'legacy') <> 'system' THEN 'not_applicable'
           WHEN a.consent_id IS NULL OR consent.consent_id IS NULL THEN 'missing'
           WHEN consent.revoked_at_ms IS NOT NULL THEN 'revoked'
           WHEN consent.expires_at_ms <= CAST(strftime('%s', 'now') AS INTEGER) * 1000
               THEN 'expired'
           ELSE 'active'
       END AS consent_state,
       consent.expires_at_ms AS consent_expires_at_ms,
       consent.revoked_at_ms AS consent_retired_at_ms,
       consent.retired_reason AS consent_retired_reason
FROM asset_approvals a
LEFT JOIN assets ON assets.asset_id = a.asset_id
LEFT JOIN autonomy_consents consent ON consent.consent_id = a.consent_id;

INSERT INTO schema_version (version, applied_at_ms)
VALUES (39, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
