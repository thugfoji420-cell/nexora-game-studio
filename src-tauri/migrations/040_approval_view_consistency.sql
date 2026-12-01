-- Approval view consistency + a forward-only trusted clock (040).
--
-- Three defects from the independent review are closed here, all in the two
-- views that decide what an approval may do:
--
-- 1. The gate (`valid_asset_approvals`) and the state read
--    (`asset_approval_states`) disagreed for a `system` row whose
--    `decision_source` is not `autonomy_consent`: the gate excluded it, the
--    state read called it `approved`. A state read must never claim an
--    authorization the gate refuses, so the state view now applies the same
--    `decision_source` predicate. A row that is not backed by an autonomy
--    consent is reported `invalid_consent`, never trusted.
--
-- 2. `expires_at_ms` is compared through CAST(... AS INTEGER). SQLite's type
--    affinity makes a TEXT value compare *greater* than every integer, so a
--    malformed value would have read as a live grant. Casting turns anything
--    that is not a number into 0, which is in the past: it fails closed.
--
-- 3. Expiry was judged against the wall clock alone, so setting the machine's
--    clock back could revive a grant that had already lapsed (a revoked grant
--    was safe — `revoked_at_ms` latches). `trusted_clock` keeps a high-water
--    mark that only moves forward; both views compare against whichever of it
--    and the wall clock is later. An expired grant stays expired once this app
--    has observed time pass its expiry.
--
-- Historical facts are untouched: no approval row, consent row or delivery row
-- is rewritten. The table is additive and seeded idempotently, so replaying
-- this file (or running it over a schema that already has the table) is safe.

PRAGMA foreign_keys = OFF;
BEGIN;

CREATE TABLE IF NOT EXISTS trusted_clock (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    high_water_ms INTEGER NOT NULL
);

-- Seed with the wall clock; the runner advances it on every open and every
-- consent write, and it never moves backwards.
INSERT INTO trusted_clock (id, high_water_ms)
VALUES (1, CAST(strftime('%s', 'now') AS INTEGER) * 1000)
ON CONFLICT(id) DO UPDATE
SET high_water_ms = MAX(trusted_clock.high_water_ms, excluded.high_water_ms);

DROP VIEW IF EXISTS valid_asset_approvals;

-- The single definition of an approval that may open a mandatory gate.
--
-- Unchanged from 039 except that "now" is the later of the wall clock and the
-- persisted high-water mark, and the expiry is cast to an integer so a
-- malformed value cannot read as live.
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
                AND CAST(c.expires_at_ms AS INTEGER) > MAX(
                    CAST(strftime('%s', 'now') AS INTEGER) * 1000,
                    COALESCE((SELECT MAX(t.high_water_ms) FROM trusted_clock t WHERE t.id = 1), 0)
                )
          )
      )
  );

DROP VIEW IF EXISTS asset_approval_states;

-- What a user (and the Dashboard) should be told about an asset's approval.
--
-- Column set unchanged from 039. The `state` CASE now mirrors the gate exactly:
-- a `system` row is `approved` only when it is backed by a live grant *and* its
-- decision source is `autonomy_consent`, so this read can never report an
-- authorization the gate refuses.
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
                   SELECT 1 FROM autonomy_consents c
                   WHERE c.consent_id = a.consent_id
                     AND c.revoked_at_ms IS NULL
                     AND CAST(c.expires_at_ms AS INTEGER) > MAX(
                         CAST(strftime('%s', 'now') AS INTEGER) * 1000,
                         COALESCE((SELECT MAX(t.high_water_ms) FROM trusted_clock t WHERE t.id = 1), 0)
                     )
               )
           ) THEN 'invalid_consent'
           ELSE 'approved'
       END AS state,
       CASE
           WHEN COALESCE(a.actor_type, 'legacy') <> 'system' THEN 'not_applicable'
           WHEN a.consent_id IS NULL OR consent.consent_id IS NULL THEN 'missing'
           WHEN consent.revoked_at_ms IS NOT NULL THEN 'revoked'
           WHEN CAST(consent.expires_at_ms AS INTEGER) <= MAX(
                   CAST(strftime('%s', 'now') AS INTEGER) * 1000,
                   COALESCE((SELECT MAX(t.high_water_ms) FROM trusted_clock t WHERE t.id = 1), 0)
               )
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
VALUES (40, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
