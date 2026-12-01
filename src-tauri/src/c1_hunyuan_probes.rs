//! C1 — Hunyuan3D Real Capability Probes (production-wired).
//!
//! This module is the C1 integration surface over the canonical sealed
//! evidence in [`crate::provider_readiness`]. It does not maintain a parallel
//! readiness system: every admission decision flows through
//! `run_hunyuan3d_capability_probe` → `VerifiedHunyuan::admit` →
//! `admit_execution`, and the production job creator calls this entry point
//! (see [`crate::jobs::create_hunyuan_generation_with_endpoint`]).
//!
//! Probe semantics (see `verify_hunyuan` for the implementation):
//! lightweight only — TCP connect plus one HTTP GET with bounded timeouts.
//! Never calls `/send`, never downloads weights, never loads models, never
//! triggers GPU inference. An HTTP answer for a supported 3D capability
//! yields `Degraded` (usable but evidence incomplete — the loaded checkpoint
//! cannot be enumerated without generation), never `Ready`. All other shapes
//! fail closed. Post-execution verification comes only from output GLB
//! validation plus asset provenance on the worker commit path.

use crate::provider_readiness::VerifiedHunyuan;

/// Canonical C1 probe entry point used by production.
///
/// Runs the real lightweight probe (TCP + one HTTP GET, bounded timeouts,
/// never `/send`, never downloads, never GPU) and seals the result with its
/// identity. Callers must pass the sealed evidence to `admit` — the returned
/// diagnostic alone never authorizes execution.
pub fn run_hunyuan3d_capability_probe(
    provider_id: &str,
    capability: &str,
    base_url: &str,
    timeout_seconds: u64,
    model_identifier: &str,
) -> VerifiedHunyuan {
    crate::provider_readiness::verify_hunyuan(
        provider_id,
        capability,
        base_url,
        timeout_seconds,
        model_identifier,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_readiness::{
        probe_cache_test_lock, ReadinessState, HUNYUAN_BASE_URL,
        HUNYUAN_MODEL_IDENTIFIER, HUNYUAN_PROBE_TIMEOUT_SECS, HUNYUAN_PROVIDER_ID,
    };

    #[test]
    fn c1_probe_is_identity_bound_to_canonical_constants() {
        assert_eq!(HUNYUAN_PROVIDER_ID, "local.hunyuan");
        assert_eq!(HUNYUAN_BASE_URL, "http://127.0.0.1:8081");
        assert_eq!(HUNYUAN_MODEL_IDENTIFIER, "tencent/Hunyuan3D-2mini");
    }

    #[test]
    fn c1_probe_without_server_fails_closed() {
        let _guard = probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        // Bind to a closed loopback port so no live server is needed and no
        // GPU work happens: TCP refusal must fail closed.
        let evidence = run_hunyuan3d_capability_probe(
            HUNYUAN_PROVIDER_ID,
            "hunyuan.text_to_3d",
            "http://127.0.0.1:9",
            15,
            HUNYUAN_MODEL_IDENTIFIER,
        );
        let diagnostic = evidence.diagnostic();
        assert!(
            !diagnostic.state.admits_execution(),
            "closed port must not admit, got {:?}",
            diagnostic.state
        );
        let refusal = evidence
            .admit(
                HUNYUAN_PROVIDER_ID,
                "hunyuan.text_to_3d",
                "http://127.0.0.1:9",
                15,
                HUNYUAN_MODEL_IDENTIFIER,
            )
            .expect_err("closed port must refuse admission");
        assert_eq!(refusal.code, "provider_unavailable");
    }

    #[test]
    fn c1_identity_mismatch_fails_closed() {
        let _guard = probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        // Isolated mock endpoint: identity binding must not depend on
        // ambient port-8081 state.
        let server = test_support::MockHttpServer::serve(vec![
            test_support::ok_response(b"ok"),
        ]);
        let evidence = run_hunyuan3d_capability_probe(
            HUNYUAN_PROVIDER_ID,
            "hunyuan.text_to_3d",
            server.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            HUNYUAN_MODEL_IDENTIFIER,
        );
        // Evidence bound to text_to_3d must not authorize image_to_3d or a
        // different endpoint/model.
        let err = evidence
            .admit(
                HUNYUAN_PROVIDER_ID,
                "hunyuan.image_to_3d",
                server.base_url(),
                HUNYUAN_PROBE_TIMEOUT_SECS,
                HUNYUAN_MODEL_IDENTIFIER,
            )
            .expect_err("capability mismatch must refuse");
        assert_eq!(err.code, "provider_readiness_unknown");
        let err = evidence
            .admit(
                HUNYUAN_PROVIDER_ID,
                "hunyuan.text_to_3d",
                "http://127.0.0.1:8082",
                HUNYUAN_PROBE_TIMEOUT_SECS,
                HUNYUAN_MODEL_IDENTIFIER,
            )
            .expect_err("endpoint mismatch must refuse");
        assert_eq!(err.code, "provider_readiness_unknown");
        server.join();
    }

    #[test]
    fn c1_unsupported_capability_never_admits() {
        let _guard = probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        let evidence = run_hunyuan3d_capability_probe(
            HUNYUAN_PROVIDER_ID,
            "mesh_processing",
            HUNYUAN_BASE_URL,
            HUNYUAN_PROBE_TIMEOUT_SECS,
            HUNYUAN_MODEL_IDENTIFIER,
        );
        let diagnostic = evidence.diagnostic();
        assert_eq!(diagnostic.state, ReadinessState::Unknown);
        assert!(!diagnostic.state.admits_execution());
    }

    #[test]
    fn c1_never_reports_ready_from_liveness() {
        // The sealed probe may return Degraded (admissible but incomplete) or
        // a fail-closed state, never Ready. Generation verification comes only
        // from post-execution output validation + provenance.
        let _guard = probe_cache_test_lock();
        crate::provider_readiness::clear_hunyuan_cache();
        for capability in ["hunyuan.text_to_3d", "hunyuan.image_to_3d"] {
            let evidence = run_hunyuan3d_capability_probe(
                HUNYUAN_PROVIDER_ID,
                capability,
                HUNYUAN_BASE_URL,
                HUNYUAN_PROBE_TIMEOUT_SECS,
                HUNYUAN_MODEL_IDENTIFIER,
            );
            let diagnostic = evidence.diagnostic();
            assert_ne!(
                diagnostic.state,
                ReadinessState::Ready,
                "probe must never claim Ready; capability={capability}"
            );
        }
    }
}
