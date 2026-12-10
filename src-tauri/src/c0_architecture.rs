//! C0 — Capability Architecture and Contracts
//!
//! This module establishes the single coherent contract for provider-capable
//! execution admission across NEXORA. It replaces the pre-R9-C ad-hoc
//! readiness checks with a unified, capability-scoped system that fails closed
//! and never fabricates evidence.
//!
//! ## Core Contracts
//!
//! 1. **Provider identity** — Every provider has a canonical `provider_id`
//!    string (e.g. `"local.hunyuan"`, `"local.a1111"`, `"local.blender"`).
//!    It is immutable per deployment and never derived from caller input.
//!
//! 2. **Capability identity** — Every capability has a serialized name that
//!    joins the registry's `providers::Capability` vocabulary (e.g.
//!    `"text_to_image"`, `"hunyuan.text_to_3d"`, `"model_processing"`).
//!    The pair `(provider_id, capability)` is the fundamental key for all
//!    readiness, gate and admission decisions.
//!
//! 3. **Probe evidence** — A readiness claim always carries provenance:
//!    - `probe_kind`: TCP, ApiOptions, Credential, or `Unprobed`.
//!    - `checked_at_ms`: epoch millisecond when the probe ran.
//!    - `detail`: user-safe diagnostic, never generation claims.
//!    Evidence is **never** forgeable through constructors, UI fields,
//!    arbitrary env vars, or caller-supplied readiness claims. The only way
//!    to obtain sealed evidence is via the canonical probe functions
//!    (`verify_a1111`, `blender_mesh_readiness`, etc.).
//!
//! 4. **Evidence provenance** — Every probe result is bound to the exact
//!    provider/capability/endpoint/config/checkpoint identity at collection
//!    time. The `A1111ProbeIdentity` struct (endpoint, enablement, timeout,
//!    provider_id, pinned checkpoint) is the key into the evidence cache;
//!    changing any field invalidates prior evidence. This prevents evidence
//!    reuse across configuration changes.
//!
//! 5. **Provider configuration identity** — The `ImageProviderConfig` struct
//!    (enabled, base_url, timeout_seconds, checkpoint) is part of the probe
//!    identity. Admission through `VerifiedA1111::admit` rejects evidence
//!    collected under a different configuration fingerprint.
//!
//! 6. **Endpoint identity** — Provider endpoints (e.g. `http://127.0.0.1:8081`)
//!    are bound into the probe identity. A different base_url means a
//!    different provider deployment, and evidence from one cannot authorize
//!    execution against the other.
//!
//! 7. **Model identity** — Model identifiers (e.g. `"tencent/Hunyuan3D-2mini"`)
//!    are part of the generation payload but are **not** readiness evidence.
//!    Readiness requires a canonical probe; a model name alone does not
//!    promote Unknown to Ready.
//!
//! 8. **Timeout and configuration fingerprint** — Each probe has a per-type
//!    timeout (Connect: 350ms, Read: 1200ms for A1111; server-specific for
//!    Hunyuan). The timeout value is part of the probe identity; a different
//!    timeout means different evidence.
//!
//! 9. **Evidence freshness / TTL** — Probe results are cached per identity
//!    with a TTL (5 seconds for A1111). After expiry, the probe re-runs.
//!    This prevents stale evidence from authorizing execution while avoiding
//!    per-keystroke probing. The TTL is part of the cache key comparison.
//!
//! 10. **Capability-specific verification** — Readiness answers *can this
//!     capability run here, right now?* — not *is this provider reachable?*. A
//!    running service that does not support the requested capability returns
//!    `Unknown`, not `Ready`. A reachable endpoint alone does not prove
//!    capability works (Requirement B).
//!
//! 11. **Ready / Degraded / Unknown / Refused / Unsupported** states:
//!     - `Ready` — probe confirmed the exact capability under the exact
//!       configuration.
//!     - `Degraded` — API answered but could not enumerate everything; the
//!       capability is usable but evidence is incomplete. Currently inert in
//!       production (collector marks `api_available` whenever a checkpoint is
//!       present, making Degraded unreachable through live observations);
//       the policy stays explicit so a future genuine probe inherits fail-closed.
//!     - `Unknown` — no canonical probe has proven this capability. Never
//!       admits execution. This is the default for every inventoried but
//!    unprobed pair. Configuration, health, reachability, compatibility,
//!    model files, and `AvailabilityStage` are diagnostic context only and
//!    can never promote Unknown to Ready (Requirement D).
//!     - `Refused` — canonical refusal code + detail for execution failure.
//!     - `Unsupported` — provider/capability pair the integration does not
//!       implement. These are Unknown rather than Ready, and stay Unknown even
//!       when the provider is verified for another capability.
//!
//! 12. **Resource admission** — Independent from provider readiness:
//!     - Provider may be Ready but execution resource-blocked.
//!     - Resource-blocked must not be mislabeled as provider Offline.
//!     - Resource checks must not create fake provider evidence.
//!     - `ResourceBlocked` is a machine condition, not a provider fault.
//!
//! 13. **Creation admission** — Every job creation path goes through the
//!     canonical gate (`SelectionGate::validate` → `admit_execution`).
//!     No creation path may bypass the gate and name a provider directly.
//!
//! 14. **Execution admission** — Every execution path uses `admit_execution`.
//!     Configuration, health, reachability, compatibility, installed models
//!    and `AvailabilityStage` are ignored as capability-promoting context.
//!    Supported, unsupported and unrecognized pairs all fail closed with
//!    Unknown (Requirement F).
//!
//! 15. **Retry admission** — Controlled by `max_attempts` per job type; an
//!    automatic retry may buy exactly one additional attempt beyond the
//!    initial submission. A refused gate cannot bind, substitute or fall
//!    back, and a verified gate cannot bind a producer choice naming a
//!    different provider.
//!
//! 16. **Dispatch-time revalidation** — Every execution gate validates
//!     evidence under the current configuration. A stale endpoint, timeout,
//     provider identity or checkpoint fails closed with Unknown. No prior
//!     evidence may authorize execution after a configuration change.
//!
//! ## No Second Parallel Readiness System
//!
//! Requirement J: All admission decisions flow through the single orchestration
//! authority (`bind` in `orchestrator.rs`). The pre-R9-C separate readiness
//! checks (`routing::recommend`, `creation_factory::route`, etc.) are
//! preserved as evidence sources but their results are consumed only through
//! the canonical gate. No new readiness enum or classifier is introduced;
//! the existing `ReadinessState` and `ProviderReadiness` are the sole
//! readiness representation.
//!
//! ## Architecture Tests
//!
//! Tests in this subphase verify:
//! - Readiness is capability-scoped (not provider-wide)
//! - Evidence identity binding prevents reuse across config changes
//! - Unsupported capabilities fail closed with Unknown
//! - Resource admission is independent from provider readiness
//! - Canonical refusal codes match the state
//! - No second parallel readiness system exists
//!
//! Subphase C0 is CLOSED when:
//! - All architecture contracts are encoded in the codebase
//! - Focused architecture tests pass
//! - All R9-A/R9-B/R9-B.1 guarantees are preserved
//! - `cargo check --lib` and `cargo check --all-targets` pass
//! - `git diff --check` is clean (no formatting churn)