//! Phase 2A.22 — explicit user routing preferences.
//!
//! These are the *user's own* statements: "I prefer this provider", "never use
//! this model for image generation". They are stored in the settings file next
//! to the other user settings, never inferred, never learned, never modified by
//! the application on its own, and never mixed into routing history.
//!
//! ## Two different things, kept different
//!
//! * A **soft preference** (`prefer_provider` / `prefer_model`) adds at most one
//!   point to the existing `preference` term of a candidate's score. It can only
//!   break a tie between candidates that are *already* eligible, compatible and
//!   admitted. It can never lift a candidate above a better compatibility,
//!   availability or admission tier, and it can never make an unavailable or
//!   incompatible candidate eligible.
//! * A **hard exclusion** (`avoid_provider` / `avoid_model`) is a user
//!   constraint the router honours: the candidate is removed from ranking and
//!   reported in `blocked` with a `user_exclusion` blocker. It is applied
//!   *after* every system rule (provider disabled, capability, privacy,
//!   admission), so it can only ever remove candidates — never add one, never
//!   re-enable one, never override a system blocker.
//!
//! If every candidate is excluded, routing reports that honestly
//! ([`crate::routing::RoutingOutcome::NoCompatibleProvider`] with the exclusion
//! named per candidate). Nothing is silently executed against the user's stated
//! wish.
//!
//! ## Scope
//!
//! An entry applies either to every task (`task: null`) or to exactly one
//! [`TaskCategory`]. Only the categories the router actually supports are
//! allowed, so a preference can never reference an invented task.
//!
//! ## Conflicts
//!
//! "Prefer X" and "avoid X" in the same scope is a contradiction. Saving such a
//! configuration is rejected by [`RoutingPreferences::normalize`] with a message
//! naming the target. If a settings file is edited by hand into that state, the
//! exclusion wins (the safer reading of the user's wish) and the verdict reports
//! `conflict: true` so the decision can say so.

use crate::routing::TaskCategory;
use serde::{Deserialize, Serialize};

/// Bumping this would change the meaning of a stored configuration.
pub const ROUTING_PREFERENCES_SCHEMA_VERSION: u32 = 1;

/// A bounded list keeps the settings file small and every routing decision
/// cheap; 32 entries is far more than a person expresses deliberately.
pub const MAX_ENTRIES: usize = 32;

/// Provider ids and model ids in this codebase are short identifiers.
pub const MAX_TARGET_LEN: usize = 120;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PreferenceKind {
    /// Soft: "use this provider when you can".
    PreferProvider,
    /// Hard: "do not use this provider".
    AvoidProvider,
    /// Soft: "use this model when you can".
    PreferModel,
    /// Hard: "do not use this model".
    AvoidModel,
}

impl PreferenceKind {
    /// True for the two hard-exclusion kinds.
    pub fn is_exclusion(self) -> bool {
        matches!(
            self,
            PreferenceKind::AvoidProvider | PreferenceKind::AvoidModel
        )
    }

    /// True when the target names a provider rather than a model.
    pub fn is_provider(self) -> bool {
        matches!(
            self,
            PreferenceKind::PreferProvider | PreferenceKind::AvoidProvider
        )
    }

    /// The user-facing half of the sentence ("prefer" / "avoid").
    pub fn verb(self) -> &'static str {
        if self.is_exclusion() {
            "avoid"
        } else {
            "prefer"
        }
    }
}

/// One user statement. `task: None` means "for every task".
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreferenceEntry {
    pub kind: PreferenceKind,
    pub target: String,
    #[serde(default)]
    pub task: Option<TaskCategory>,
}

impl PreferenceEntry {
    /// Does this entry apply to `task`? An unscoped entry applies to all tasks.
    pub fn applies_to(&self, task: TaskCategory) -> bool {
        match self.task {
            None => true,
            Some(scope) => scope == task,
        }
    }

    /// Stable key used for duplicate and contradiction detection. Identity is
    /// compared case-insensitively because provider and model ids are.
    fn key(&self) -> (bool, String, Option<TaskCategory>) {
        (
            self.kind.is_provider(),
            self.target.trim().to_lowercase(),
            self.task,
        )
    }
}

/// The whole saved configuration. `entries: []` is the default and means "the
/// user has expressed no preference", which must leave routing exactly as it
/// was before this phase.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RoutingPreferences {
    #[serde(default)]
    pub entries: Vec<PreferenceEntry>,
}

/// What a saved configuration says about one provider/model for one task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    /// A soft preference matched.
    pub preferred: bool,
    /// A hard exclusion matched.
    pub excluded: bool,
    /// Both matched (only reachable from a hand-edited settings file).
    pub conflict: bool,
    /// The scope of the matching preference (`None` = all tasks).
    pub preferred_scope: Option<TaskCategory>,
    /// The scope of the matching exclusion (`None` = all tasks).
    pub excluded_scope: Option<TaskCategory>,
}

impl Verdict {
    pub fn is_empty(&self) -> bool {
        !self.preferred && !self.excluded
    }
}

impl RoutingPreferences {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Trim, bound, deduplicate and reject contradictions. A configuration that
    /// cannot be honoured unambiguously is an error for the caller to show the
    /// user; it is never quietly rewritten.
    pub fn normalize(mut self) -> Result<Self, String> {
        if self.entries.len() > MAX_ENTRIES {
            return Err(format!(
                "at most {MAX_ENTRIES} routing preferences are supported"
            ));
        }
        for entry in &mut self.entries {
            entry.target = entry.target.trim().to_string();
            if entry.target.is_empty() {
                return Err("a routing preference needs a provider or model identifier".into());
            }
            if entry.target.len() > MAX_TARGET_LEN {
                return Err(format!(
                    "a routing preference identifier must be at most {MAX_TARGET_LEN} characters"
                ));
            }
            // Scope must be a task the router can actually decide.
            if let Some(task) = entry.task
                && !task.implemented()
            {
                return Err(format!(
                    "{} cannot be routed yet, so a preference cannot apply to it",
                    task.label()
                ));
            }
        }
        // Duplicates are a configuration mistake, not something to merge.
        for entry in &self.entries {
            let (is_provider, target, scope) = entry.key();
            let duplicate = self.entries.iter().filter(|other| {
                let (other_provider, other_target, other_scope) = other.key();
                other.kind == entry.kind
                    && other_provider == is_provider
                    && other_target == target
                    && other_scope == scope
            });
            if duplicate.count() > 1 {
                return Err(format!(
                    "{} {} {} is configured more than once",
                    entry.kind.verb(),
                    if is_provider { "provider" } else { "model" },
                    entry.target
                ));
            }
        }
        // Prefer + avoid of the same target in the same scope contradicts itself.
        for entry in &self.entries {
            if entry.kind.is_exclusion() {
                continue;
            }
            let (is_provider, target, scope) = entry.key();
            if self.entries.iter().any(|other| {
                let (other_provider, other_target, other_scope) = other.key();
                other.kind.is_exclusion()
                    && other.kind.is_provider() == is_provider
                    && other_provider == is_provider
                    && other_target == target
                    && other_scope == scope
            }) {
                return Err(format!(
                    "{} is both preferred and excluded for the same scope; remove one",
                    entry.target
                ));
            }
        }
        Ok(self)
    }

    /// What this configuration says about a provider, for `task`.
    pub fn provider_verdict(&self, provider_id: &str, task: TaskCategory) -> Verdict {
        self.verdict(true, provider_id, task)
    }

    /// What this configuration says about a model, for `task`.
    pub fn model_verdict(&self, model_id: &str, task: TaskCategory) -> Verdict {
        self.verdict(false, model_id, task)
    }

    fn verdict(&self, provider: bool, target: &str, task: TaskCategory) -> Verdict {
        let mut verdict = Verdict::default();
        for entry in &self.entries {
            if entry.kind.is_provider() != provider
                || !entry.target.eq_ignore_ascii_case(target)
                || !entry.applies_to(task)
            {
                continue;
            }
            if entry.kind.is_exclusion() {
                verdict.excluded = true;
                if verdict.excluded_scope.is_none() {
                    verdict.excluded_scope = entry.task;
                }
            } else {
                verdict.preferred = true;
                if verdict.preferred_scope.is_none() {
                    verdict.preferred_scope = entry.task;
                }
            }
        }
        verdict.conflict = verdict.preferred && verdict.excluded;
        verdict
    }

    /// Entry counts for the UI, so the panel never has to guess.
    pub fn counts(&self) -> PreferenceCounts {
        let mut counts = PreferenceCounts::default();
        for entry in &self.entries {
            match entry.kind {
                PreferenceKind::PreferProvider => counts.prefer_providers += 1,
                PreferenceKind::AvoidProvider => counts.avoid_providers += 1,
                PreferenceKind::PreferModel => counts.prefer_models += 1,
                PreferenceKind::AvoidModel => counts.avoid_models += 1,
            }
        }
        counts
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferenceCounts {
    pub prefer_providers: usize,
    pub avoid_providers: usize,
    pub prefer_models: usize,
    pub avoid_models: usize,
}

impl PreferenceCounts {
    pub fn total(&self) -> usize {
        self.prefer_providers + self.avoid_providers + self.prefer_models + self.avoid_models
    }
}

/// One honest sentence for a decision, used by the router when a preference
/// changed what it ranked.
pub fn exclusion_detail(
    target_label: &str,
    target: &str,
    scope: Option<TaskCategory>,
    task: TaskCategory,
) -> String {
    match scope {
        Some(scope) => format!(
            "you excluded this {target_label} ({target}) for {}",
            scope.label()
        ),
        None => format!(
            "you excluded this {target_label} ({target}) for every task, including {}",
            task.label()
        ),
    }
}

/// Sentence used when a soft preference matched.
pub fn preference_detail(
    target_label: &str,
    scope: Option<TaskCategory>,
    task: TaskCategory,
) -> String {
    match scope {
        Some(scope) => format!("matches a {target_label} you prefer for {}", scope.label()),
        None => format!(
            "matches a {target_label} you prefer for every task, including {}",
            task.label()
        ),
    }
}

/// Shorthand used by the UI and the tests: the set of task categories a
/// preference may be scoped to.
pub fn scoped_task_categories() -> Vec<TaskCategory> {
    TaskCategory::ALL
        .iter()
        .copied()
        .filter(|task| task.implemented())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: PreferenceKind, target: &str, task: Option<TaskCategory>) -> PreferenceEntry {
        PreferenceEntry {
            kind,
            target: target.into(),
            task,
        }
    }

    fn prefs(entries: Vec<PreferenceEntry>) -> RoutingPreferences {
        RoutingPreferences { entries }
    }

    #[test]
    fn no_preferences_is_the_default_and_says_nothing() {
        let empty = RoutingPreferences::default();
        assert!(empty.is_empty());
        assert_eq!(empty.counts().total(), 0);
        let verdict = empty.provider_verdict("local.a1111", TaskCategory::TextToImage);
        assert!(verdict.is_empty());
        assert!(!verdict.excluded);
        assert!(!verdict.preferred);
    }

    #[test]
    fn a_preference_scoped_to_a_routable_task_is_accepted() {
        let scoped = prefs(vec![entry(
            PreferenceKind::PreferProvider,
            "local.a1111",
            Some(TaskCategory::TextToImage),
        )])
        .normalize()
        .expect("text to image is routable");
        assert_eq!(
            scoped
                .provider_verdict("local.a1111", TaskCategory::TextToImage)
                .preferred_scope,
            Some(TaskCategory::TextToImage)
        );
    }

    #[test]
    fn a_preferred_provider_is_soft_and_matches_case_insensitively() {
        let prefs = prefs(vec![entry(
            PreferenceKind::PreferProvider,
            " Local.A1111 ",
            None,
        )])
        .normalize()
        .unwrap();
        assert_eq!(
            prefs.entries[0].target, "Local.A1111",
            "trimmed, not rewritten"
        );
        let verdict = prefs.provider_verdict("local.a1111", TaskCategory::TextToImage);
        assert!(verdict.preferred);
        assert!(!verdict.excluded);
        assert_eq!(verdict.preferred_scope, None);
        assert!(
            prefs
                .provider_verdict("cloud.gemini", TaskCategory::TextToImage)
                .is_empty()
        );
    }

    #[test]
    fn a_preferred_model_never_matches_a_provider_of_the_same_name() {
        let prefs = prefs(vec![entry(PreferenceKind::PreferModel, "sdxl", None)]);
        assert!(
            prefs
                .provider_verdict("sdxl", TaskCategory::TextToImage)
                .is_empty()
        );
        assert!(
            prefs
                .model_verdict("sdxl", TaskCategory::TextToImage)
                .preferred
        );
    }

    #[test]
    fn an_exclusion_is_hard_and_reported() {
        let prefs = prefs(vec![entry(
            PreferenceKind::AvoidProvider,
            "cloud.gemini",
            None,
        )]);
        let verdict = prefs.provider_verdict("cloud.gemini", TaskCategory::Chat);
        assert!(verdict.excluded);
        assert!(!verdict.preferred);
        assert_eq!(verdict.excluded_scope, None);
    }

    #[test]
    fn a_task_scope_only_applies_to_that_task() {
        let prefs = prefs(vec![entry(
            PreferenceKind::AvoidModel,
            "slow-model",
            Some(TaskCategory::TextToImage),
        )]);
        assert!(
            prefs
                .model_verdict("slow-model", TaskCategory::TextToImage)
                .excluded
        );
        assert!(
            prefs
                .model_verdict("slow-model", TaskCategory::PromptGeneration)
                .is_empty()
        );
        assert_eq!(
            prefs
                .model_verdict("slow-model", TaskCategory::TextToImage)
                .excluded_scope,
            Some(TaskCategory::TextToImage)
        );
    }

    #[test]
    fn the_same_target_may_be_scoped_differently() {
        let prefs = prefs(vec![
            entry(PreferenceKind::AvoidProvider, "cloud.gemini", None),
            entry(
                PreferenceKind::PreferProvider,
                "cloud.gemini",
                Some(TaskCategory::PromptGeneration),
            ),
        ])
        .normalize()
        .expect("different scopes do not contradict each other");
        // The exclusion still wins for prompt generation: both matched.
        let verdict = prefs.provider_verdict("cloud.gemini", TaskCategory::PromptGeneration);
        assert!(verdict.excluded && verdict.preferred && verdict.conflict);
    }

    #[test]
    fn a_contradiction_in_one_scope_is_rejected() {
        let error = prefs(vec![
            entry(PreferenceKind::PreferProvider, "cloud.gemini", None),
            entry(PreferenceKind::AvoidProvider, "cloud.gemini", None),
        ])
        .normalize()
        .unwrap_err();
        assert!(error.contains("both preferred and excluded"), "{error}");
    }

    #[test]
    fn duplicates_are_rejected_rather_than_merged() {
        let error = prefs(vec![
            entry(PreferenceKind::PreferProvider, "local.a1111", None),
            entry(PreferenceKind::PreferProvider, "LOCAL.A1111", None),
        ])
        .normalize()
        .unwrap_err();
        assert!(error.contains("more than once"), "{error}");
    }

    #[test]
    fn empty_and_oversized_targets_are_rejected() {
        assert!(
            prefs(vec![entry(PreferenceKind::PreferModel, "   ", None)])
                .normalize()
                .is_err()
        );
        assert!(
            prefs(vec![entry(
                PreferenceKind::PreferModel,
                &"x".repeat(MAX_TARGET_LEN + 1),
                None
            )])
            .normalize()
            .is_err()
        );
        assert_eq!(
            prefs(vec![entry(
                PreferenceKind::PreferModel,
                &"x".repeat(MAX_TARGET_LEN),
                None
            )])
            .normalize()
            .unwrap()
            .entries
            .len(),
            1
        );
    }

    #[test]
    fn the_entry_list_is_bounded() {
        let entries = (0..=MAX_ENTRIES)
            .map(|index| entry(PreferenceKind::PreferProvider, &format!("p{index}"), None))
            .collect();
        assert!(prefs(entries).normalize().is_err());
    }

    #[test]
    fn an_unimplemented_task_scope_is_rejected() {
        let unimplemented = TaskCategory::ALL
            .iter()
            .copied()
            .find(|task| !task.implemented());
        if let Some(task) = unimplemented {
            let error = prefs(vec![entry(
                PreferenceKind::AvoidProvider,
                "local.a1111",
                Some(task),
            )])
            .normalize()
            .unwrap_err();
            assert!(error.contains("cannot be routed yet"), "{error}");
        }
    }

    #[test]
    fn counts_are_reported_per_kind() {
        let prefs = prefs(vec![
            entry(PreferenceKind::PreferProvider, "a", None),
            entry(PreferenceKind::PreferProvider, "b", None),
            entry(PreferenceKind::AvoidProvider, "c", None),
            entry(PreferenceKind::PreferModel, "d", None),
            entry(PreferenceKind::AvoidModel, "e", None),
        ]);
        let counts = prefs.counts();
        assert_eq!(counts.prefer_providers, 2);
        assert_eq!(counts.avoid_providers, 1);
        assert_eq!(counts.prefer_models, 1);
        assert_eq!(counts.avoid_models, 1);
        assert_eq!(counts.total(), 5);
    }

    #[test]
    fn scoped_categories_are_only_the_routable_ones() {
        let categories = scoped_task_categories();
        assert!(!categories.is_empty());
        assert!(categories.iter().all(|task| task.implemented()));
    }

    #[test]
    fn preference_and_exclusion_sentences_name_the_scope() {
        let global = exclusion_detail("provider", "cloud.gemini", None, TaskCategory::TextToImage);
        assert!(global.contains("cloud.gemini"));
        assert!(global.contains("every task"));
        let scoped = exclusion_detail(
            "model",
            "sdxl",
            Some(TaskCategory::TextTo3d),
            TaskCategory::TextTo3d,
        );
        assert!(scoped.contains("text to 3D"), "{scoped}");
        let soft = preference_detail("provider", None, TaskCategory::TextToImage);
        assert!(soft.contains("you prefer"));
    }

    #[test]
    fn a_hand_edited_conflict_resolves_to_the_exclusion() {
        // normalize() would reject this, but a settings file can be edited by
        // hand; the exclusion must still win and the conflict must be visible.
        let prefs = prefs(vec![
            entry(PreferenceKind::PreferProvider, "local.a1111", None),
            entry(PreferenceKind::AvoidProvider, "local.a1111", None),
        ]);
        let verdict = prefs.provider_verdict("local.a1111", TaskCategory::TextToImage);
        assert!(verdict.conflict);
        assert!(verdict.excluded, "the safer reading wins");
    }
}
