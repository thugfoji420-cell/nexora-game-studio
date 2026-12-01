-- Fail-closed grant timestamps and safe expiry exposure (042).
--
-- 041 validated `expires_at_ms` — its storage class and a 100-year ceiling
-- relative to `granted_at_ms` — but trusted `granted_at_ms` itself. An
-- independent review (AR-01) defeated the ceiling by corrupting that column:
-- with both columns holding '1e18', SQLite's INTEGER affinity stored two
-- genuine INTEGERs, the ceiling compared one garbage magnitude against another
-- and a long-dead grant authorized a delivery. A grant whose *grant time* is
-- not a real millisecond timestamp is not a grant, whatever its expiry says.
--
-- The contract below is taken from every writer in this codebase:
-- `approval::grant_consent` writes the wall clock and a 30-minute TTL, and the
-- migration/fixture rows write small positive integers. Nothing writes zero, a
-- negative value, a REAL, a BLOB or text.
--
--   granted_at_ms   INTEGER, 0 < value <= 253402300799999
--   expires_at_ms   INTEGER, 0 < value <= 253402300799999
--   expires_at_ms  <= granted_at_ms + 3153600000000   (one century)
--
-- 253402300799999 is 9999-12-31T23:59:59.999Z: the last millisecond this
-- product will represent as a date. It is a literal, so neither view depends on
-- the machine clock for its structural rule.
--
-- Every clause is a comparison. The century ceiling is reached only on rows
-- whose two timestamps are already inside a domain where
-- `granted_at_ms + 3153600000000` cannot leave i64, so the arithmetic can never
-- overflow or promote to REAL and the ceiling cannot be turned into a
-- tautology. AND is commutative, so the result does not depend on which term
-- SQLite happens to evaluate first.
--
-- AR-02: the same structural rule now decides what `asset_approval_states`
-- exposes as `consent_expires_at_ms`. A malformed or out-of-domain expiry is
-- refused by the gate *and* reported as no timestamp at all, so no consumer can
-- turn it into a date (`new Date(1e18).toISOString()` throws). A well-formed
-- timestamp that has merely lapsed is still exposed: "expired on <date>" is a
-- true statement the Dashboard must keep making.
--
-- One read-only view owns the structural rule (`valid_autonomy_consents`) and
-- both the gate and the lifecycle read consume it, so the two definitions can
-- no longer drift apart — which is how 040's cast and 041's class check ended
-- up disagreeing with the consent writer in the first place.
--
-- Historical facts are untouched: no approval row, consent row or delivery row
-- is rewritten. A stored grant that fails the contract stays on disk and reads
-- as `invalid_consent`, the same disposition 040/041 gave it, so it needs a
-- fresh user approval rather than a silent repair.
--
-- This is a new migration rather than an edit to 041 because 041 has already
-- been applied to existing projects (`schema_version` may be at 41); editing it
-- would leave those databases on the weaker view definitions. The runner applies
-- this file when the recorded version is below 42.

PRAGMA foreign_keys = OFF;
BEGIN;

DROP VIEW IF EXISTS valid_asset_approvals;
DROP VIEW IF EXISTS asset_approval_states;
DROP VIEW IF EXISTS valid_autonomy_consents;

-- The single structural definition of a grant that may participate in an
-- authorization: an INTEGER grant time and an INTEGER expiry, both inside the
-- supported domain, with an expiry no more than a century after the grant.
-- Retirement is a fact, not a structural defect, so `revoked_at_ms` is exposed
-- here and applied by the readers that need to distinguish "revoked" from
-- "invalid".
CREATE VIEW valid_autonomy_consents AS
SELECT c.consent_id,
       c.granted_at_ms,
       c.expires_at_ms,
       c.revoked_at_ms
FROM autonomy_consents c
WHERE typeof(c.granted_at_ms) = 'integer'
  AND c.granted_at_ms > 0
  AND c.granted_at_ms <= 253402300799999
  AND typeof(c.expires_at_ms) = 'integer'
  AND c.expires_at_ms > 0
  AND c.expires_at_ms <= 253402300799999
  AND c.expires_at_ms <= c.granted_at_ms + 3153600000000;

-- The single definition of an approval that may open a mandatory gate.
--
-- Column set unchanged from 041. A system decision needs a structurally valid
-- grant that is not retired and whose expiry is strictly later than the later of
-- the wall clock and the forward-only high-water mark.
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
              SELECT 1 FROM valid_autonomy_consents v
              WHERE v.consent_id = a.consent_id
                AND v.revoked_at_ms IS NULL
                AND v.expires_at_ms > MAX(
                    CAST(strftime('%s', 'now') AS INTEGER) * 1000,
                    COALESCE((SELECT MAX(t.high_water_ms) FROM trusted_clock t WHERE t.id = 1), 0)
                )
          )
      )
  );

-- What a user (and the Dashboard) should be told about an asset's approval.
--
-- Column set unchanged from 040/041. `state` mirrors the gate exactly — the
-- same view, the same liveness comparison — so this read can never report an
-- authorization the gate refuses. `consent_state` calls a grant that fails the
-- structural contract `expired` (it is not an active grant), and
-- `consent_expires_at_ms` is read straight from the structural view, so it is
-- either a timestamp that passed every authorization-shape check or NULL.
-- `consent_retired_at_ms` and the retirement reason come from the raw row:
-- retirement is a recorded fact shown even when the grant is otherwise invalid.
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
               OR IFNULL(a.decision_source, '') <> 'autonomy_consent'
               OR NOT EXISTS (
                   SELECT 1 FROM valid_autonomy_consents v
                   WHERE v.consent_id = a.consent_id
                     AND v.revoked_at_ms IS NULL
                     AND v.expires_at_ms > MAX(
                         CAST(strftime('%s', 'now') AS INTEGER) * 1000,
                         COALESCE((SELECT MAX(t.high_water_ms) FROM trusted_clock t WHERE t.id = 1), 0)
                     )
               )
           ) THEN 'invalid_consent'
           ELSE 'approved'
       END AS state,
       CASE
           WHEN COALESCE(a.actor_type, 'legacy') <> 'system' THEN 'not_applicable'
           WHEN a.consent_id IS NULL OR raw.consent_id IS NULL THEN 'missing'
           WHEN raw.revoked_at_ms IS NOT NULL THEN 'revoked'
           WHEN consent.consent_id IS NULL THEN 'expired'
           WHEN consent.expires_at_ms <= MAX(
                   CAST(strftime('%s', 'now') AS INTEGER) * 1000,
                   COALESCE((SELECT MAX(t.high_water_ms) FROM trusted_clock t WHERE t.id = 1), 0)
               )
               THEN 'expired'
           ELSE 'active'
       END AS consent_state,
       consent.expires_at_ms AS consent_expires_at_ms,
       CASE WHEN typeof(raw.revoked_at_ms) = 'integer'
            THEN raw.revoked_at_ms END AS consent_retired_at_ms,
       raw.retired_reason AS consent_retired_reason
FROM asset_approvals a
LEFT JOIN assets ON assets.asset_id = a.asset_id
LEFT JOIN autonomy_consents raw ON raw.consent_id = a.consent_id
LEFT JOIN valid_autonomy_consents consent ON consent.consent_id = a.consent_id;

-- `OR IGNORE`: the version table is keyed on version, so re-running this file
-- (a downgrade fixture, a manual repair, a retried batch) refreshes the view
-- definitions without failing on the ledger row it already wrote. The runner
-- still gates on `MAX(version) < 42`, so this is protection, not the guard.
INSERT OR IGNORE INTO schema_version (version, applied_at_ms)
VALUES (42, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
