-- Strict expiry storage class (041).
--
-- 040 cast `expires_at_ms` to INTEGER to defend the gate against malformed
-- values. The cast converts non-numeric text to 0 (in the past), which fails
-- closed — but it converts *numeric* text and REALs through their numeric
-- value, so a value that overflows i64 (`'1e18'`, `'999999999999999999999'`)
-- becomes a huge integer and read as a live grant. An independent review
-- confirmed that fail-open: the one malformed representation the CAST was
-- added for is the one it does not catch.
--
-- A grant's expiry is only meaningful as an integer millisecond timestamp, so
-- both views now require the *stored* storage class to be INTEGER before the
-- value is allowed to authorize anything. Any other storage class (TEXT,
-- REAL, BLOB — NULL cannot be stored, the column is NOT NULL) is treated as
-- "not a valid expiry": the gate refuses it and the lifecycle read calls the
-- grant expired, so the two views agree for every representation.
--
-- Storage class alone is not enough: INTEGER affinity converts a numeric
-- literal such as '1e18' into a genuine INTEGER (1000000000000000000), which
-- is then indistinguishable from a legitimate far-future timestamp. A second
-- invariant closes that: a grant may not be scheduled to expire more than a
-- century after it was granted. The app's own TTL is 30 minutes, so no real
-- grant comes close; a garbage magnitude does not pass.
--
-- Historical facts are untouched: no approval row, consent row or delivery row
-- is rewritten. Only the two view definitions change.
--
-- This is a new migration rather than an edit to 040 because 040 has already
-- been applied to existing projects (`schema_version` may be at 40); editing it
-- would leave those databases on the old, fail-open view definitions. The
-- runner applies this file when the recorded version is below 41.

PRAGMA foreign_keys = OFF;
BEGIN;

DROP VIEW IF EXISTS valid_asset_approvals;

-- The single definition of an approval that may open a mandatory gate.
--
-- Unchanged from 040 except for the storage-class predicate: a system decision
-- needs a live grant whose expiry is genuinely an INTEGER, compared against the
-- later of the wall clock and the forward-only high-water mark.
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
                AND typeof(c.expires_at_ms) = 'integer'
                AND c.expires_at_ms <= c.granted_at_ms + 3153600000000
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
-- Column set unchanged from 040. The `state` CASE mirrors the gate exactly,
-- including the storage-class predicate, so this read can never report an
-- authorization the gate refuses. `consent_state` calls a grant whose expiry is
-- not an INTEGER `expired` (it is not an active grant), and the timestamps are
-- only exposed when they really are integers so a malformed row cannot break
-- the read with a type error.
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
                     AND typeof(c.expires_at_ms) = 'integer'
                     AND c.expires_at_ms <= c.granted_at_ms + 3153600000000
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
           WHEN typeof(consent.expires_at_ms) <> 'integer'
               THEN 'expired'
           WHEN consent.expires_at_ms > consent.granted_at_ms + 3153600000000
               THEN 'expired'
           WHEN CAST(consent.expires_at_ms AS INTEGER) <= MAX(
                   CAST(strftime('%s', 'now') AS INTEGER) * 1000,
                   COALESCE((SELECT MAX(t.high_water_ms) FROM trusted_clock t WHERE t.id = 1), 0)
               )
               THEN 'expired'
           ELSE 'active'
       END AS consent_state,
       CASE WHEN typeof(consent.expires_at_ms) = 'integer'
            THEN consent.expires_at_ms END AS consent_expires_at_ms,
       CASE WHEN typeof(consent.revoked_at_ms) = 'integer'
            THEN consent.revoked_at_ms END AS consent_retired_at_ms,
       consent.retired_reason AS consent_retired_reason
FROM asset_approvals a
LEFT JOIN assets ON assets.asset_id = a.asset_id
LEFT JOIN autonomy_consents consent ON consent.consent_id = a.consent_id;

-- `OR IGNORE`: the version table is keyed on version, so re-running this file
-- (a downgrade fixture, a manual repair, a retried batch) refreshes the view
-- definitions without failing on the ledger row it already wrote. The runner
-- still gates on `MAX(version) < 41`, so this is protection, not the guard.
INSERT OR IGNORE INTO schema_version (version, applied_at_ms)
VALUES (41, strftime('%s', 'now') * 1000);

COMMIT;
PRAGMA foreign_keys = ON;
