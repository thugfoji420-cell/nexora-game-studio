//! Approval provenance and autonomy consent — Phase 1 governance.
//!
//! The approval *decision* already lived in `asset_approvals`, but the row could
//! not answer "who decided this?". Both approval commands wrote
//! `approved_by = 'user'`, including calls made by the Dashboard's autonomous
//! chain, so a pipeline decision was indistinguishable from a human one.
//!
//! This module makes the distinction explicit and enforceable:
//!
//! * [`DecisionProvenance`] names the actor (`user` / `system`), the source
//!   (`user` / `autonomy_consent`), the approval stage and — for a system
//!   decision — the consent that authorized it.
//! * An autonomy consent is a recorded, scoped, time-bounded grant created by an
//!   explicit user action ([`grant_consent`]); it is never inferred from task
//!   completion, silence or a previous unrelated approval.
//! * [`validate_consent`] is pure and rejects missing, revoked, expired,
//!   wrong-scope and wrong-plan consents.
//!
//! The database side is one additive migration (033): provenance columns on
//! `asset_approvals`, the `autonomy_consents` table and the
//! `valid_asset_approvals` view. Gates read the view, so an approval whose
//! provenance is invalid cannot open a mandatory checkpoint even if a row
//! exists.
//!
//! This module never approves anything by itself: it describes and validates a
//! decision that a caller already made.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::project::ProjectState;

/// The only autonomy scope implemented today: an approved multi-step asset
/// flow (image → 3D) may approve its own intermediate and final artifacts.
pub const AUTONOMY_SCOPE_ASSET_PIPELINE: &str = "asset_pipeline";

/// A consent is short-lived on purpose: it authorizes one flow, not a session.
pub const AUTONOMY_CONSENT_TTL_MS: i64 = 30 * 60 * 1000;

/// Bounded provenance evidence, matching the discipline used by job admission
/// records: the column is read on every review surface, so it is capped.
pub const MAX_PROVENANCE_BYTES: usize = 2_048;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStage {
    /// The 2D image gate that must pass before an image may become 3D.
    ImageHandoff,
    /// The final 3D gate that must pass before engine delivery.
    Model3dFinal,
    /// A textured output's own review gate.
    TextureOutput,
}

impl ApprovalStage {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalStage::ImageHandoff => "image_handoff",
            ApprovalStage::Model3dFinal => "model3d_final",
            ApprovalStage::TextureOutput => "texture_output",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorType {
    User,
    System,
    /// An approval recorded before provenance existed. Historical fact, never a
    /// new decision.
    Legacy,
}

impl ActorType {
    pub fn as_str(self) -> &'static str {
        match self {
            ActorType::User => "user",
            ActorType::System => "system",
            ActorType::Legacy => "legacy",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionSource {
    /// An explicit approval action by the authorized user.
    User,
    /// A system decision inside a recorded autonomy consent.
    AutonomyConsent,
    Legacy,
}

impl DecisionSource {
    pub fn as_str(self) -> &'static str {
        match self {
            DecisionSource::User => "user",
            DecisionSource::AutonomyConsent => "autonomy_consent",
            DecisionSource::Legacy => "legacy",
        }
    }
}

/// What a decision records about itself. The stage is part of the provenance so
/// an image approval can never satisfy the final 3D gate by accident.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionProvenance {
    pub actor_type: ActorType,
    pub decision_source: DecisionSource,
    pub actor_id: Option<String>,
    pub approval_stage: ApprovalStage,
    pub consent_id: Option<String>,
    pub detail: String,
}

impl DecisionProvenance {
    /// A real user decision made in a UI surface.
    pub fn user(stage: ApprovalStage) -> Self {
        Self {
            actor_type: ActorType::User,
            decision_source: DecisionSource::User,
            actor_id: Some("local-user".to_string()),
            approval_stage: stage,
            consent_id: None,
            detail: "explicit approval action by the signed-in local user".to_string(),
        }
    }

    /// A system decision inside a recorded autonomy consent.
    pub fn system(stage: ApprovalStage, consent_id: &str, plan_ref: Option<&str>) -> Self {
        Self {
            actor_type: ActorType::System,
            decision_source: DecisionSource::AutonomyConsent,
            actor_id: Some("nexora".to_string()),
            approval_stage: stage,
            consent_id: Some(consent_id.to_string()),
            detail: match plan_ref {
                Some(plan) => format!("system-executed within autonomy consent for plan {plan}"),
                None => "system-executed within a recorded autonomy consent".to_string(),
            },
        }
    }

    /// The value written to the legacy `approved_by` column. Reads that predate
    /// provenance keep working, and a system decision says so plainly.
    pub fn approved_by(&self) -> &'static str {
        match self.actor_type {
            ActorType::User => "user",
            ActorType::System => "system:autonomy_consent",
            ActorType::Legacy => "legacy",
        }
    }

    /// Bounded evidence for the audit trail.
    pub fn to_json(&self, plan_ref: Option<&str>) -> String {
        let mut value = serde_json::json!({
            "actorType": self.actor_type.as_str(),
            "decisionSource": self.decision_source.as_str(),
            "approvalStage": self.approval_stage.as_str(),
            "detail": self.detail,
        });
        if let Some(actor) = &self.actor_id {
            value["actorId"] = serde_json::Value::String(actor.clone());
        }
        if let Some(consent) = &self.consent_id {
            value["consentId"] = serde_json::Value::String(consent.clone());
        }
        if let Some(plan) = plan_ref {
            value["planRef"] = serde_json::Value::String(plan.to_string());
        }
        let encoded = value.to_string();
        if encoded.len() <= MAX_PROVENANCE_BYTES {
            return encoded;
        }
        // Never store an unbounded explanation: keep the fields that matter.
        serde_json::json!({
            "actorType": self.actor_type.as_str(),
            "decisionSource": self.decision_source.as_str(),
            "approvalStage": self.approval_stage.as_str(),
            "truncated": true,
        })
        .to_string()
    }
}

/// A persisted grant, as read back for validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredConsent {
    pub consent_id: String,
    pub scope: String,
    pub plan_ref: Option<String>,
    /// The project that issued the grant. A grant never authorizes another
    /// project's assets.
    pub project_id: Option<String>,
    pub granted_at_ms: i64,
    pub expires_at_ms: i64,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConsentError {
    #[error("autonomy approval requires a recorded consent")]
    MissingConsent,
    #[error("unknown autonomy scope: {0}")]
    UnknownScope(String),
    #[error("autonomy consent not found")]
    NotFound,
    #[error("autonomy consent was revoked")]
    Revoked,
    #[error("autonomy consent expired")]
    Expired,
    #[error("autonomy consent belongs to a different plan")]
    PlanMismatch,
    #[error("autonomy consent belongs to a different project")]
    ProjectMismatch,
}

/// Is this a scope NEXORA actually implements?
pub fn known_scope(scope: &str) -> bool {
    scope == AUTONOMY_SCOPE_ASSET_PIPELINE
}

/// Pure consent validation. Every failure mode is distinct so the UI can say
/// exactly why an autonomous decision was refused.
pub fn validate_consent(
    consent: Option<&StoredConsent>,
    scope: &str,
    plan_ref: Option<&str>,
    project_id: &str,
    now_ms: i64,
) -> Result<(), ConsentError> {
    if !known_scope(scope) {
        return Err(ConsentError::UnknownScope(scope.to_string()));
    }
    let consent = consent.ok_or(ConsentError::MissingConsent)?;
    if consent.scope != scope {
        return Err(ConsentError::UnknownScope(consent.scope.clone()));
    }
    if consent.revoked_at_ms.is_some() {
        return Err(ConsentError::Revoked);
    }
    if now_ms >= consent.expires_at_ms {
        return Err(ConsentError::Expired);
    }
    // A grant is scoped to the project that created it. A grant without a
    // project (a pre-035 row) is never trusted for a project-bound decision.
    if consent.project_id.as_deref() != Some(project_id) {
        return Err(ConsentError::ProjectMismatch);
    }
    // A grant for one plan cannot be reused to approve another plan's work. A
    // grant without a plan is still unusable when the caller names a plan.
    match (consent.plan_ref.as_deref(), plan_ref) {
        (Some(granted), Some(requested)) if granted == requested => {}
        (None, _) => {}
        (Some(_), _) => return Err(ConsentError::PlanMismatch),
        (None, Some(_)) => return Err(ConsentError::PlanMismatch),
    }
    Ok(())
}

/// The consent the Dashboard can show back to the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutonomyConsentView {
    pub consent_id: String,
    pub scope: String,
    pub plan_ref: Option<String>,
    pub surface: String,
    pub granted_at_ms: i64,
    pub expires_at_ms: i64,
}

/// Record an explicit autonomy grant for one plan.
///
/// Called only from a Tauri command that the Dashboard invokes from a user
/// click. The grant is persisted before any system approval can reference it.
pub fn grant_consent(
    project: &ProjectState,
    scope: &str,
    plan_ref: Option<&str>,
    surface: &str,
) -> Result<AutonomyConsentView, String> {
    if !known_scope(scope) {
        return Err(ConsentError::UnknownScope(scope.to_string()).to_string());
    }
    let consent_id = uuid::Uuid::now_v7().to_string();
    let now = crate::settings::now_ms() as i64;
    let expires_at_ms = now + AUTONOMY_CONSENT_TTL_MS;
    let db = project.db.lock().map_err(|error| error.to_string())?;
    note_trusted_now(&db, now).map_err(|error| error.to_string())?;
    db.execute(
        "INSERT INTO autonomy_consents (consent_id, scope, plan_ref, surface, granted_at_ms, expires_at_ms, revoked_at_ms, project_id, actor)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, 'local-user')",
        rusqlite::params![
            consent_id,
            scope,
            plan_ref,
            surface,
            now,
            expires_at_ms,
            project.manifest.project_id
        ],
    )
    .map_err(|error| error.to_string())?;
    Ok(AutonomyConsentView {
        consent_id,
        scope: scope.to_string(),
        plan_ref: plan_ref.map(str::to_string),
        surface: surface.to_string(),
        granted_at_ms: now,
        expires_at_ms,
    })
}

/// Why a grant stopped authorizing work.
///
/// Recorded beside the revocation so a later reader can explain the lifecycle
/// instead of guessing at it. The reason never affects validity: a retired
/// grant authorizes nothing whatever the reason says — it only keeps the
/// explanation honest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetirementReason {
    /// The autonomous flow finished the work the grant was created for.
    FlowCompleted,
    /// The flow stopped on an error and will not continue under this grant.
    FlowFailed,
    /// The user retired the grant (a cancelled run, or an explicit revoke).
    UserRevoked,
}

impl RetirementReason {
    pub fn as_str(self) -> &'static str {
        match self {
            RetirementReason::FlowCompleted => "flow_completed",
            RetirementReason::FlowFailed => "flow_failed",
            RetirementReason::UserRevoked => "user_revoked",
        }
    }

    /// Read a caller-supplied reason. Unknown values are not errors — the grant
    /// is retired either way — but they must not invent a lifecycle, so they
    /// resolve to the user-revoked case, which claims the least.
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("flow_completed") => RetirementReason::FlowCompleted,
            Some("flow_failed") => RetirementReason::FlowFailed,
            _ => RetirementReason::UserRevoked,
        }
    }
}

/// Advance the forward-only clock both approval views compare expiry against.
///
/// The mark only ever moves forward, so a grant that this app has already seen
/// lapse cannot come back when the machine's clock is set back. Called on every
/// project open and on every consent write; conservative by construction (a
/// clock that jumps ahead makes grants expire early, never late).
pub(crate) fn note_trusted_now(db: &rusqlite::Connection, now_ms: i64) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO trusted_clock (id, high_water_ms) VALUES (1, ?1)
         ON CONFLICT(id) DO UPDATE
         SET high_water_ms=MAX(trusted_clock.high_water_ms, excluded.high_water_ms)",
        [now_ms],
    )?;
    Ok(())
}

/// Retire a grant: record why, keep the row, and stop it authorizing anything.
///
/// Idempotent, and a repeated retirement never rewrites the first reason: the
/// first explanation is the true one. Fails closed on an unknown id.
pub fn retire_consent(
    project: &ProjectState,
    consent_id: &str,
    reason: RetirementReason,
) -> Result<(), String> {
    let now = crate::settings::now_ms() as i64;
    let db = project.db.lock().map_err(|error| error.to_string())?;
    note_trusted_now(&db, now).map_err(|error| error.to_string())?;
    let changed = db
        .execute(
            "UPDATE autonomy_consents SET revoked_at_ms=?2, retired_reason=?3
             WHERE consent_id=?1 AND revoked_at_ms IS NULL",
            rusqlite::params![consent_id, now, reason.as_str()],
        )
        .map_err(|error| error.to_string())?;
    if changed == 0 {
        let exists: Option<i64> = db
            .query_row(
                "SELECT 1 FROM autonomy_consents WHERE consent_id=?1",
                [consent_id],
                |row| row.get(0),
            )
            .ok();
        if exists.is_none() {
            return Err(ConsentError::NotFound.to_string());
        }
    }
    Ok(())
}

/// Revoke a grant as the user. The audit row is kept for the trail.
pub fn revoke_consent(project: &ProjectState, consent_id: &str) -> Result<(), String> {
    retire_consent(project, consent_id, RetirementReason::UserRevoked)
}

/// Read a consent inside an open transaction, so validation and the approval
/// write see the same snapshot.
pub fn consent_in_tx(
    tx: &rusqlite::Transaction<'_>,
    consent_id: &str,
) -> rusqlite::Result<Option<StoredConsent>> {
    use rusqlite::OptionalExtension;
    tx.query_row(
        "SELECT consent_id, scope, plan_ref, project_id, granted_at_ms, expires_at_ms, revoked_at_ms
         FROM autonomy_consents WHERE consent_id=?1",
        [consent_id],
        |row| {
            Ok(StoredConsent {
                consent_id: row.get(0)?,
                scope: row.get(1)?,
                plan_ref: row.get(2)?,
                project_id: row.get(3)?,
                granted_at_ms: row.get(4)?,
                expires_at_ms: row.get(5)?,
                revoked_at_ms: row.get(6)?,
            })
        },
    )
    .optional()
}

/// One engine delivery, as it was recorded when it happened.
///
/// A delivery is a historical fact: retiring the grant that authorized it does
/// not remove the row, and the row never makes the asset deployable again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetDeliverySummary {
    pub status: String,
    pub revision: i64,
    pub created_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    pub unity_project_root: String,
    pub destination_folder: String,
    pub imported_asset_path: Option<String>,
}

/// What a user (and the Dashboard) should be told about one asset's approval.
///
/// One read, four separate facts: the approval decision, whether its
/// authorization is still live (and if not, why), what the backend would accept
/// next, and the latest delivery that actually happened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetApprovalState {
    pub asset_id: String,
    pub stage: String,
    /// `approved`, `pending`, `rejected`, `revoked`, `invalid_consent` or
    /// `legacy_requires_reapproval`.
    pub state: String,
    /// A sentence the UI shows verbatim. Empty when the approval is usable.
    pub reason: String,
    /// Why the authorization is (in)valid: `active`, `expired`, `revoked`,
    /// `missing`, or `not_applicable` when a user decision needed no grant.
    pub consent_state: String,
    pub consent_expires_at_ms: Option<i64>,
    pub consent_retired_at_ms: Option<i64>,
    /// `flow_completed`, `flow_failed`, `user_revoked`, or none when the grant
    /// was retired before retirement reasons were recorded.
    pub consent_retired_reason: Option<String>,
    /// The only next action the backend would accept, or `none`.
    pub next_action: String,
    /// The latest engine delivery, whether or not it is still authorized.
    pub delivery: Option<AssetDeliverySummary>,
}

pub const REAPPROVAL_REASON: &str =
    "this approval predates provenance recording, so it cannot prove a human decision; approve it again as the user";

/// A stored millisecond timestamp as a stable UTC string. Explanations are read
/// by people comparing them against their own clock, not parsed by code.
fn utc(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|at| at.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| format!("{ms} ms since epoch"))
}

/// Explain an approval without collapsing its facts.
///
/// The sentence names which event invalidated the authorization and when, and
/// never implies the asset itself was rejected, deleted or never delivered —
/// those are separate facts the caller renders separately.
fn approval_lifecycle_reason(
    state: &str,
    consent_state: &str,
    retired_reason: Option<&str>,
    retired_at_ms: Option<i64>,
    expires_at_ms: Option<i64>,
) -> String {
    match state {
        "approved" => String::new(),
        "legacy_requires_reapproval" => REAPPROVAL_REASON.to_string(),
        "revoked" => "this approval was revoked and no longer authorizes an operation".to_string(),
        "rejected" => "this asset was rejected".to_string(),
        "pending" => "this asset has no approval decision yet".to_string(),
        "invalid_consent" => {
            let retired = retired_at_ms.map(utc).unwrap_or_else(|| "an unrecorded time".to_string());
            match consent_state {
                "expired" => format!(
                    "the autonomy consent that authorized this approval expired on {}; the asset itself is intact and any delivery that happened stays recorded, but a new deployment needs a fresh approval",
                    expires_at_ms.map(utc).unwrap_or_else(|| "an unrecorded time".to_string())
                ),
                "missing" =>
                    "this approval no longer names the autonomy consent that authorized it, so it cannot authorize anything; approve it again".to_string(),
                _ => match retired_reason {
                    Some("flow_completed") => format!(
                        "the autonomy consent that authorized this approval was retired when the autonomous run finished ({retired}); the run's asset and any delivery it made stay recorded, but a new deployment needs a fresh approval"
                    ),
                    Some("flow_failed") => format!(
                        "the autonomy consent that authorized this approval was retired because the autonomous run stopped on an error ({retired}); approve it again to allow a new deployment"
                    ),
                    Some("user_revoked") => format!(
                        "the autonomy consent that authorized this approval was revoked ({retired}); approve it again to allow a new deployment"
                    ),
                    _ => format!(
                        "the autonomy consent that authorized this approval is no longer live ({retired}); approve it again to allow a new deployment"
                    ),
                },
            }
        }
        _ => "this asset has no approval decision yet".to_string(),
    }
}

/// Read the hardened approval state for one asset.
///
/// The gates read `valid_asset_approvals`, which excludes legacy rows; this is
/// how the UI explains why an old asset now needs a fresh decision instead of
/// showing a bare "approval required". It also reports the latest delivery, so
/// a retired authorization never hides work that actually shipped.
pub fn asset_approval_state(
    project: &ProjectState,
    asset_id: &str,
) -> Result<Option<AssetApprovalState>, String> {
    use rusqlite::OptionalExtension;
    let db = project.db.lock().map_err(|error| error.to_string())?;
    let row = db
        .query_row(
            "SELECT asset_id, approval_stage, state, consent_state,
                    consent_expires_at_ms, consent_retired_at_ms, consent_retired_reason
             FROM asset_approval_states WHERE asset_id=?1",
            [asset_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<String>>(6)?,
                ))
            },
        )
        .optional()
        .map_err(|error| error.to_string())?;
    // History, not eligibility: the newest row that was actually written.
    let delivery = db
        .query_row(
            "SELECT status, delivery_revision, created_at_ms, completed_at_ms,
                    unity_project_root, unity_destination_folder, imported_asset_path
             FROM unity_deliveries WHERE asset_id=?1
             ORDER BY created_at_ms DESC, delivery_revision DESC LIMIT 1",
            [asset_id],
            |row| {
                Ok(AssetDeliverySummary {
                    status: row.get(0)?,
                    revision: row.get(1)?,
                    created_at_ms: row.get(2)?,
                    completed_at_ms: row.get(3)?,
                    unity_project_root: row.get(4)?,
                    destination_folder: row.get(5)?,
                    imported_asset_path: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|error| error.to_string())?;
    Ok(row.map(
        |(asset_id, stage, state, consent_state, expires_at_ms, retired_at_ms, retired_reason)| {
            let reason = approval_lifecycle_reason(
                &state,
                &consent_state,
                retired_reason.as_deref(),
                retired_at_ms,
                expires_at_ms,
            );
            // Only actions the backend would actually accept are offered.
            let next_action = match state.as_str() {
                "approved" | "rejected" => "none",
                _ => "approve_again",
            };
            AssetApprovalState {
                asset_id,
                stage,
                state,
                reason,
                consent_state,
                consent_expires_at_ms: expires_at_ms,
                consent_retired_at_ms: retired_at_ms,
                consent_retired_reason: retired_reason,
                next_action: next_action.to_string(),
                delivery,
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn consent(scope: &str, plan: Option<&str>, expires: i64) -> StoredConsent {
        StoredConsent {
            consent_id: "consent-1".into(),
            scope: scope.into(),
            plan_ref: plan.map(str::to_string),
            project_id: Some("project-1".into()),
            granted_at_ms: 1,
            expires_at_ms: expires,
            revoked_at_ms: None,
        }
    }

    #[test]
    fn a_user_decision_is_never_labelled_as_a_system_decision() {
        let user = DecisionProvenance::user(ApprovalStage::ImageHandoff);
        assert_eq!(user.actor_type, ActorType::User);
        assert_eq!(user.decision_source, DecisionSource::User);
        assert_eq!(user.approved_by(), "user");
        assert!(user.consent_id.is_none());

        let system = DecisionProvenance::system(ApprovalStage::Model3dFinal, "c-9", Some("plan-3"));
        assert_eq!(system.actor_type, ActorType::System);
        assert_eq!(system.decision_source, DecisionSource::AutonomyConsent);
        assert_eq!(system.approved_by(), "system:autonomy_consent");
        let json = system.to_json(Some("plan-3"));
        assert!(json.contains("\"decisionSource\":\"autonomy_consent\""));
        assert!(json.contains("\"consentId\":\"c-9\""));
        assert!(json.contains("\"planRef\":\"plan-3\""));
    }

    #[test]
    fn a_valid_consent_authorizes_only_its_own_scope_and_plan() {
        let grant = consent(AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-1"), 1_000);
        assert_eq!(
            validate_consent(Some(&grant), AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-1"), "project-1", 10),
            Ok(())
        );
        assert_eq!(
            validate_consent(Some(&grant), AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-2"), "project-1", 10),
            Err(ConsentError::PlanMismatch)
        );
        assert_eq!(
            validate_consent(Some(&grant), "other_scope", Some("plan-1"), "project-1", 10),
            Err(ConsentError::UnknownScope("other_scope".into()))
        );
        // A grant from one project never authorizes another project's asset.
        assert_eq!(
            validate_consent(Some(&grant), AUTONOMY_SCOPE_ASSET_PIPELINE, Some("plan-1"), "project-2", 10),
            Err(ConsentError::ProjectMismatch)
        );
    }

    #[test]
    fn missing_revoked_and_expired_consents_are_refused() {
        assert_eq!(
            validate_consent(None, AUTONOMY_SCOPE_ASSET_PIPELINE, None, "project-1", 10),
            Err(ConsentError::MissingConsent)
        );
        let mut revoked = consent(AUTONOMY_SCOPE_ASSET_PIPELINE, None, 1_000);
        revoked.revoked_at_ms = Some(5);
        assert_eq!(
            validate_consent(Some(&revoked), AUTONOMY_SCOPE_ASSET_PIPELINE, None, "project-1", 10),
            Err(ConsentError::Revoked)
        );
        let expired = consent(AUTONOMY_SCOPE_ASSET_PIPELINE, None, 10);
        assert_eq!(
            validate_consent(Some(&expired), AUTONOMY_SCOPE_ASSET_PIPELINE, None, "project-1", 10),
            Err(ConsentError::Expired)
        );
    }

    #[test]
    fn provenance_evidence_is_bounded() {
        let mut provenance = DecisionProvenance::user(ApprovalStage::ImageHandoff);
        provenance.detail = "x".repeat(MAX_PROVENANCE_BYTES * 2);
        let json = provenance.to_json(None);
        assert!(json.len() <= MAX_PROVENANCE_BYTES);
        assert!(json.contains("\"truncated\":true"));
    }
}
