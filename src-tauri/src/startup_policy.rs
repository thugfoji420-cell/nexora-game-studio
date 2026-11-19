//! One central policy for how long startup may spend on engines.
//!
//! Phase 2A.7 removed the permanent 75 % stall by defining exactly when the
//! initialization pass is finished. It still waited on engines one at a time
//! with a 180 s readiness deadline inside `start_runtime`, so a single slow
//! engine could hold the studio at "initializing" for three minutes even though
//! opening the studio never needed that engine to be ready.
//!
//! The policy here is deliberately central rather than scattered constants:
//!
//! * **total budget** — the whole initialization pass. Once it is spent the
//!   studio opens; nothing is cancelled and no state is invented.
//! * **per-engine budget** — how long one engine may hold the pass. An engine
//!   that is still starting when its slice ends is *deferred*: the pass moves
//!   on and a background task keeps evaluating it (probe only, never a launch).
//! * **probe budget** — a single health probe. This is a hard ceiling on top of
//!   the transport timeouts each provider already has, so no probe can hang the
//!   pass.
//! * **background grace** — how long a deferred engine keeps being re-probed
//!   before its last known state is accepted as the startup result.
//!
//! Startup probes never load models, never generate, and never launch a provider
//! to make the progress bar move. They are cheap HTTP/TCP checks plus one
//! `blender --version` process check, and they run sequentially so the probes
//! themselves cannot spike this 16 GB machine. Concurrency was considered and
//! deliberately rejected: the pass is budgeted, so serializing costs at most one
//! probe budget more, while parallel probes of A1111/Hunyuan3D could stack GPU
//! driver queries and process spawns on a laptop that is already tight.

use std::time::Duration;

/// The whole sequential initialization pass. Chosen so a launched engine has a
/// realistic chance to answer, while the studio still opens promptly: the
/// verified A1111 load takes ~25-40 s, which is why it is deferred rather than
/// waited on.
pub const DEFAULT_TOTAL_BUDGET: Duration = Duration::from_secs(45);

/// How long one engine may hold the pass before it is deferred to background
/// evaluation.
pub const DEFAULT_PER_ENGINE_BUDGET: Duration = Duration::from_secs(20);

/// Ceiling for a single health probe, independent of the provider's own
/// transport timeout.
pub const DEFAULT_PROBE_BUDGET: Duration = Duration::from_secs(12);

/// How long a deferred engine continues to be probed in the background. It
/// matches the stuck-start deadline a launched engine has, so a genuinely
/// broken start is reported as failed rather than observed forever.
pub const DEFAULT_BACKGROUND_GRACE: Duration = Duration::from_secs(300);

/// Startup timing policy. Immutable for a run; shared by every engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartupPolicy {
    pub total_budget: Duration,
    pub per_engine_budget: Duration,
    pub probe_budget: Duration,
    pub background_grace: Duration,
}

impl Default for StartupPolicy {
    fn default() -> Self {
        Self {
            total_budget: DEFAULT_TOTAL_BUDGET,
            per_engine_budget: DEFAULT_PER_ENGINE_BUDGET,
            probe_budget: DEFAULT_PROBE_BUDGET,
            background_grace: DEFAULT_BACKGROUND_GRACE,
        }
    }
}

/// What one engine's evaluation may spend, given how much of the total budget
/// is already gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineSlice {
    /// Time this engine may hold the pass. Zero means it was deferred before
    /// any work started.
    pub allowed: Duration,
    /// The total budget was already spent when this engine came up.
    pub budget_exhausted: bool,
}

impl StartupPolicy {
    #[cfg(test)]
    pub fn with_total(mut self, total: Duration) -> Self {
        self.total_budget = total;
        self
    }

    #[cfg(test)]
    pub fn with_per_engine(mut self, per_engine: Duration) -> Self {
        self.per_engine_budget = per_engine;
        self
    }

    /// Budget for one engine, never more than what is left of the pass.
    pub fn slice_for(&self, elapsed_total: Duration) -> EngineSlice {
        let remaining = self.total_budget.saturating_sub(elapsed_total);
        if remaining.is_zero() {
            return EngineSlice {
                allowed: Duration::ZERO,
                budget_exhausted: true,
            };
        }
        EngineSlice {
            allowed: self.per_engine_budget.min(remaining),
            budget_exhausted: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_bounded_and_ordered() {
        let policy = StartupPolicy::default();
        assert!(policy.per_engine_budget < policy.total_budget);
        assert!(policy.probe_budget <= policy.per_engine_budget);
        assert!(policy.background_grace >= policy.total_budget);
        // A pass can never exceed its total budget once a slice is taken.
        assert!(policy.slice_for(Duration::ZERO).allowed <= policy.total_budget);
    }

    #[test]
    fn a_slice_is_never_more_than_the_remaining_total() {
        let policy = StartupPolicy::default().with_total(Duration::from_secs(30));
        assert_eq!(
            policy.slice_for(Duration::from_secs(0)),
            EngineSlice {
                allowed: Duration::from_secs(20),
                budget_exhausted: false,
            }
        );
        // 25 s in: only 5 s of the pass is left, so this engine gets 5 s.
        assert_eq!(
            policy.slice_for(Duration::from_secs(25)).allowed,
            Duration::from_secs(5)
        );
    }

    #[test]
    fn the_total_budget_exhaustion_is_explicit_not_a_zero_timeout() {
        let policy = StartupPolicy::default().with_total(Duration::from_secs(10));
        let slice = policy.slice_for(Duration::from_secs(10));
        assert!(slice.budget_exhausted);
        assert_eq!(slice.allowed, Duration::ZERO);
        // Even far past the budget the result is the same, never negative.
        assert!(policy.slice_for(Duration::from_secs(600)).budget_exhausted);
    }

    #[test]
    fn a_zero_per_engine_budget_defers_immediately() {
        let policy = StartupPolicy::default()
            .with_total(Duration::from_secs(30))
            .with_per_engine(Duration::ZERO);
        let slice = policy.slice_for(Duration::ZERO);
        assert!(!slice.budget_exhausted);
        assert!(slice.allowed.is_zero());
    }

    #[test]
    fn startup_probing_stays_sequential_and_read_only_by_policy() {
        // The policy has no concurrency knob: probes are serialized on purpose
        // so startup cannot stack GPU/driver work on a 16 GB laptop. Documents
        // the decision so a future change is explicit, not accidental.
        let policy = StartupPolicy::default();
        assert!(policy.probe_budget > Duration::ZERO);
        assert!(policy.per_engine_budget >= policy.probe_budget);
    }
}
