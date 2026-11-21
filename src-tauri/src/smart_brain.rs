//! Dashboard-facing routing for a natural-language goal.
//!
//! This module adds no intelligence of its own: it classifies a goal with a
//! deterministic keyword rule, then asks the existing planner for the real
//! ordered candidates and their evidence. Nothing here invents a model, a
//! provider, an availability fact or a capability — if the planner returns no
//! candidate, the decision says so and execution is reported as unsupported.

use serde::Serialize;

use crate::model_strategy::{self, Choice, Offers, Source, TaskKind};

/// The routing decision the Dashboard displays before anything runs.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingDecision {
    pub goal: String,
    pub task_kind: String,
    pub candidates: Vec<Choice>,
    pub selected: Option<Choice>,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    /// Capability evidence: where each fact came from. The planner's own reasons
    /// are the only evidence used, so this is never more confident than it is.
    pub evidence: Vec<String>,
    pub routing_reason: String,
    pub requires_confirmation: bool,
    /// Whether `start_task` can run this kind today, and why not when it can't.
    pub executable: bool,
    pub unsupported_reason: Option<String>,
    pub override_applied: bool,
}

/// Deterministic goal → task family. Small and explicit on purpose: a wrong
/// classification is visible in the routing preview before the user runs it.
pub fn classify(goal: &str) -> TaskKind {
    let text = goal.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if has(&["3d model", "3d asset", "glb", "mesh", "model 3d", "hunyuan"]) {
        return TaskKind::Model3d;
    }
    if has(&["video", "clip", "animation", "footage"]) {
        return TaskKind::Video;
    }
    if has(&[
        "image",
        "picture",
        "art",
        "concept art",
        "illustration",
        "render",
        "texture",
    ]) {
        return TaskKind::Image;
    }
    TaskKind::Coding
}

fn kind_name(task: TaskKind) -> String {
    format!("{task:?}").to_ascii_lowercase()
}

/// Build the decision from the real planner plus an optional validated override.
pub fn decide(
    goal: &str,
    offers: &Offers,
    provider_override: Option<&str>,
    model_override: Option<&str>,
) -> RoutingDecision {
    let task = classify(goal);
    let candidates = model_strategy::plan(task, offers);
    let mut override_applied = false;
    let mut override_error = None;

    let selected = match provider_override {
        Some(provider) => match candidates
            .iter()
            .find(|choice| choice.provider_id == provider)
        {
            Some(choice) => {
                override_applied = true;
                Some(choice.clone())
            }
            None => {
                override_error = Some(format!(
                    "{provider} has no available candidate for this task right now"
                ));
                // The override is refused, not silently replaced: the user must
                // see that their choice was not available.
                None
            }
        },
        None => candidates.first().cloned(),
    };

    // A model override is only accepted when it names a model the chosen
    // provider genuinely offers according to the planner.
    if let (Some(model), Some(choice)) = (model_override, selected.as_ref())
        && choice.model != model
    {
        override_error = Some(format!(
            "{model} is not an available model for {}",
            choice.provider_id
        ));
    }
    let base_executable = matches!(task, TaskKind::Image)
        && selected
            .as_ref()
            .is_some_and(|choice| choice.provider_id == crate::image_generation::PROVIDER_ID);

    // A refused override makes the task non-executable even when the default
    // candidate would have been runnable: the user's choice was not available.
    let executable = base_executable && override_error.is_none();
    let unsupported_reason = override_error.clone().or_else(|| {
        if executable {
            None
        } else if selected.is_none() {
            Some("no available provider satisfies this task right now".into())
        } else {
            Some(match task {
                TaskKind::Image => {
                    "only the local image engine can be started from here; enable it in the image provider settings".into()
                }
                _ => "this task family has no executable path wired to the Dashboard yet".into(),
            })
        }
    });

    RoutingDecision {
        goal: goal.trim().to_string(),
        task_kind: kind_name(task),
        evidence: candidates
            .iter()
            .map(|choice| {
                format!(
                    "{} / {} — {}",
                    choice.provider_id, choice.model, choice.reason
                )
            })
            .collect(),
        routing_reason: match selected.as_ref() {
            Some(choice) => {
                let source = match choice.source {
                    Source::Online => "online",
                    Source::Local => "local",
                };
                format!(
                    "{} chosen for {} — {} ({} of {} candidate(s))",
                    choice.model,
                    kind_name(task),
                    choice.reason,
                    source,
                    candidates.len()
                )
            }
            None => "no candidate: nothing is available for this task right now".to_string(),
        },
        candidates,
        selected,
        provider_id: None,
        model: None,
        requires_confirmation: false,
        executable,
        unsupported_reason,
        override_applied,
    }
    .with_selection()
}

impl RoutingDecision {
    fn with_selection(mut self) -> Self {
        if let Some(choice) = self.selected.clone() {
            self.provider_id = Some(choice.provider_id);
            self.model = Some(choice.model);
        }
        self
    }
}

/// What `start_task` actually did.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedTask {
    pub job_id: String,
    pub status: String,
    pub task_kind: String,
    pub provider_id: String,
    pub model: String,
    pub goal: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offers(online: bool, key: bool, local_image: bool) -> Offers {
        Offers {
            online,
            cloud_key: key,
            local_llm: false,
            local_image,
            local_video: true,
            local_3d: true,
        }
    }

    #[test]
    fn goals_classify_into_the_task_family_they_name() {
        assert_eq!(
            classify("write a Unity controller script"),
            TaskKind::Coding
        );
        assert_eq!(
            classify("make a concept image of a cyber city"),
            TaskKind::Image
        );
        assert_eq!(
            classify("generate a short video clip of rain"),
            TaskKind::Video
        );
        assert_eq!(classify("produce a 3D model of a sword"), TaskKind::Model3d);
    }

    #[test]
    fn the_decision_uses_the_real_local_candidate_when_the_engine_is_on() {
        let decision = decide(
            "an image of a neon street",
            &offers(false, false, true),
            None,
            None,
        );
        assert_eq!(decision.task_kind, "image");
        assert_eq!(decision.candidates.len(), 1);
        let chosen = decision.selected.expect("a candidate");
        assert_eq!(chosen.provider_id, "local.a1111");
        assert!(decision.executable, "the local image job can be started");
        assert!(
            decision
                .evidence
                .iter()
                .any(|line| line.contains("local.a1111") || line.contains("Automatic1111"))
        );
    }

    #[test]
    fn no_available_engine_is_reported_instead_of_inventing_one() {
        let decision = decide(
            "an image of a neon street",
            &offers(false, false, false),
            None,
            None,
        );
        assert!(decision.candidates.is_empty());
        assert!(decision.selected.is_none());
        assert!(!decision.executable);
        assert!(decision.unsupported_reason.is_some());
    }

    #[test]
    fn an_unavailable_override_is_refused_rather_than_swapped_silently() {
        let decision = decide(
            "an image of a neon street",
            &offers(false, false, true),
            Some("cloud.gemini"),
            None,
        );
        assert!(
            decision.selected.is_none(),
            "the refused override must not fall back"
        );
        assert!(
            decision
                .unsupported_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("cloud.gemini"))
        );
    }

    #[test]
    fn a_wrong_model_for_the_chosen_provider_is_reported() {
        let decision = decide(
            "an image of a neon street",
            &offers(false, false, true),
            None,
            Some("some-other-model"),
        );
        assert!(!decision.executable);
        assert!(
            decision
                .unsupported_reason
                .as_deref()
                .is_some_and(|reason| reason.contains("some-other-model"))
        );
    }

    #[test]
    fn coding_is_routed_but_not_executable_from_the_dashboard_yet() {
        let mut offers = offers(true, true, true);
        offers.local_llm = true;
        let decision = decide("refactor this controller", &offers, None, None);
        assert_eq!(decision.task_kind, "coding");
        assert!(
            decision.selected.is_some(),
            "a real candidate is still shown"
        );
        assert!(!decision.executable, "no job path is wired for coding yet");
        assert!(decision.unsupported_reason.is_some());
    }
}
