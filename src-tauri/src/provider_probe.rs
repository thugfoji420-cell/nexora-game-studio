//! Evidence-based provider availability translation (Smart AI Brain Phase 2).
//!
//! A provider climbs one rung at a time:
//! `Configured -> Reachable -> Authenticated -> Tested`.
//!
//! The rules this module encodes:
//! - an HTTP 200 from a health endpoint proves reachability and nothing more;
//! - an accepted credential on a model-list request proves authentication;
//! - only a finished, successful task proves a provider can do the work.
//!
//! Probes themselves already exist and stay where they are: the engine health
//! checks (`image_generation::health_for`, `video_generation::provider_state`,
//! the Hunyuan HTTP/TCP probe) and the chat model-list probes
//! (`llm::chat_model_report`). They are bounded to a few seconds and this
//! module only translates their outcome, so a refresh can never send a
//! completion request or spend quota.

use crate::providers::{AvailabilityStage, HealthState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub stage: AvailabilityStage,
    pub detail: Option<String>,
    pub latency_ms: u64,
}

impl ProbeOutcome {
    fn new(stage: AvailabilityStage, detail: Option<String>, latency_ms: u64) -> Self {
        Self {
            stage,
            detail,
            latency_ms,
        }
    }

    /// The provider exists in configuration but has no live evidence.
    pub fn configured(detail: impl Into<String>) -> Self {
        Self::new(AvailabilityStage::Configured, Some(detail.into()), 0)
    }

    /// The endpoint answered. This says nothing about credentials.
    pub fn reachable(latency_ms: u64) -> Self {
        Self::new(AvailabilityStage::Reachable, None, latency_ms)
    }

    /// A credential was accepted (model list). Still not a task success.
    pub fn authenticated(detail: impl Into<String>, latency_ms: u64) -> Self {
        Self::new(
            AvailabilityStage::Authenticated,
            Some(detail.into()),
            latency_ms,
        )
    }

    /// A real task finished successfully against this provider.
    pub fn tested(detail: impl Into<String>) -> Self {
        Self::new(AvailabilityStage::Tested, Some(detail.into()), 0)
    }
}

/// Translate the engine health states the app already computes into
/// availability evidence. Keyless local engines top out at `Reachable`:
/// there is no credential to authenticate and no task proof here.
pub fn from_health(health: HealthState, detail: Option<String>) -> ProbeOutcome {
    match health {
        HealthState::Healthy | HealthState::Degraded => ProbeOutcome::reachable(0),
        HealthState::Misconfigured => ProbeOutcome::configured(
            detail.unwrap_or_else(|| "provider is misconfigured".to_string()),
        ),
        HealthState::Unavailable => ProbeOutcome::configured(
            detail.unwrap_or_else(|| "provider is unavailable".to_string()),
        ),
        HealthState::Unknown => {
            ProbeOutcome::configured(detail.unwrap_or_else(|| "no probe has run yet".to_string()))
        }
    }
}

/// Chat providers: their health is computed from a keyed model-list request,
/// so `Healthy`/`Degraded` means the credential was accepted. A rate limit
/// (`Degraded` + "rate limited") still proves the key was accepted, but a
/// rejected key or an unreachable endpoint must never leave `Configured`.
pub fn chat_evidence(health: HealthState, detail: Option<String>) -> ProbeOutcome {
    match health {
        HealthState::Healthy | HealthState::Degraded => {
            ProbeOutcome::authenticated("model list accepted the credential", 0)
        }
        _ => from_health(health, detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthy_engine_is_reachable_never_authenticated() {
        let outcome = from_health(HealthState::Healthy, None);
        assert_eq!(outcome.stage, AvailabilityStage::Reachable);
    }

    #[test]
    fn degraded_engine_is_still_only_reachable() {
        assert_eq!(
            from_health(HealthState::Degraded, None).stage,
            AvailabilityStage::Reachable
        );
    }

    #[test]
    fn unavailable_engine_reports_its_detail() {
        let outcome = from_health(HealthState::Unavailable, Some("engine offline".into()));
        assert_eq!(outcome.stage, AvailabilityStage::Configured);
        assert_eq!(outcome.detail.as_deref(), Some("engine offline"));
    }

    #[test]
    fn unknown_health_stays_configured() {
        assert_eq!(
            from_health(HealthState::Unknown, None).stage,
            AvailabilityStage::Configured
        );
    }

    #[test]
    fn accepted_model_list_is_authenticated() {
        assert_eq!(
            chat_evidence(HealthState::Healthy, None).stage,
            AvailabilityStage::Authenticated
        );
    }

    #[test]
    fn rejected_key_does_not_reach_authenticated() {
        let outcome = chat_evidence(HealthState::Misconfigured, Some("invalid api key".into()));
        assert_eq!(outcome.stage, AvailabilityStage::Configured);
        assert_eq!(outcome.detail.as_deref(), Some("invalid api key"));
    }

    #[test]
    fn unreachable_chat_provider_never_reaches_authenticated() {
        let outcome = chat_evidence(HealthState::Unavailable, Some("dns failure".into()));
        assert_eq!(outcome.stage, AvailabilityStage::Configured);
    }
}
