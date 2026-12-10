//! R9-C production-path integration tests: C1/C2 wiring proof.
//!
//! These tests exercise the real production call chain with loopback mocks —
//! no GPU, no downloads, no live server:
//!
//!   verify_hunyuan → VerifiedHunyuan::admit → create_hunyuan_generation
//!       → run_hunyuan_generation → C2 GLB validation → asset commit
//!
//! and the canonical Smart Brain route via `SelectionGate::hunyuan` → `bind`.
//! Mocks stand in for HTTP only; they are never presented as generation.

#[cfg(test)]
mod tests {
    use crate::hardware::{Confidence, GpuSnapshot, HardwareSnapshot};
    use crate::hunyuan_generation::{
        self, HunyuanGenerationRequest, HunyuanJobPayload, HunyuanMode,
        HUNYUAN_MODEL_IDENTIFIER, HUNYUAN_PROFILE_ID,
    };
    use crate::jobs::{
        self, CreateHunyuanGenerationJobInput, HUNYUAN_MIN_FREE_VRAM_MIB,
    };
    use crate::project::ProjectState;
    use crate::provider_readiness::{
        self, ReadinessState, HUNYUAN_MODEL_IDENTIFIER as GATE_MODEL,
        HUNYUAN_PROBE_TIMEOUT_SECS,
    };
    use crate::providers::{Capability, ProviderRegistry};
    use tempfile::tempdir;

    fn project() -> (tempfile::TempDir, ProjectState) {
        let dir = tempdir().unwrap();
        let state = ProjectState::create(&dir.path().join("project"), "Models").unwrap();
        (dir, state)
    }

    fn text_request(quality: &str) -> HunyuanGenerationRequest {
        HunyuanGenerationRequest {
            schema_version: 1,
            mode: HunyuanMode::TextTo3d,
            prompt: "wooden crate".into(),
            negative_prompt: None,
            source_asset_id: None,
            profile: HUNYUAN_PROFILE_ID.into(),
            quality: quality.into(),
            seed: None,
            output_format: "glb".into(),
            generate_texture: Some(false),
        }
    }

    fn input(quality: &str) -> CreateHunyuanGenerationJobInput {
        CreateHunyuanGenerationJobInput {
            request: text_request(quality),
            provider_id: Some("local.hunyuan".into()),
        }
    }

    fn lock() -> crate::provider_readiness::ProbeCacheTestGuard {
        crate::provider_readiness::probe_cache_test_lock()
    }

    fn queued_count(project: &ProjectState) -> i64 {
        project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM jobs WHERE job_type='hunyuan.generate'",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap()
    }

    fn asset_count(project: &ProjectState) -> i64 {
        project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM assets WHERE media_kind='model3d'",
                    [],
                    |row| row.get(0),
                )
            })
            .unwrap()
    }

    fn low_vram_snapshot() -> HardwareSnapshot {
        let mut snapshot = HardwareSnapshot::unknown();
        snapshot.gpus = vec![GpuSnapshot {
            name: "test-nvidia".into(),
            vendor: "nvidia".into(),
            vram_total_mib: Some(4096),
            vram_used_mib: Some(3600),
            vram_free_mib: Some(HUNYUAN_MIN_FREE_VRAM_MIB - 512),
            driver: None,
            source: "test".into(),
            confidence: Confidence::High,
        }];
        snapshot
    }

    fn sufficient_snapshot() -> HardwareSnapshot {
        let mut snapshot = HardwareSnapshot::unknown();
        snapshot.gpus = vec![GpuSnapshot {
            name: "test-nvidia".into(),
            vendor: "nvidia".into(),
            vram_total_mib: Some(4096),
            vram_used_mib: Some(96),
            vram_free_mib: Some(4000),
            driver: None,
            source: "test".into(),
            confidence: Confidence::High,
        }];
        snapshot
    }

    /// Claim-path inputs carrying a fresh sufficient snapshot: since the
    /// claim-time VRAM re-check, executing through `run_claimed` requires
    /// post-claim evidence, exactly as the production worker supplies it.
    fn claim_inputs() -> crate::jobs::TickInputs<'static> {
        crate::jobs::TickInputs {
            hardware_snapshot: Some(sufficient_snapshot()),
            ..crate::jobs::TickInputs::default()
        }
    }

    /// 1. Verified capability + sufficient resources → creation permits.
    #[test]
    fn verified_capability_with_sufficient_resources_permits_creation() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let server = test_support::MockHttpServer::serve(vec![
            test_support::ok_response(b"hunyan3d"),
        ]);
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        // The test name promises sufficient resources: supply a probed
        // high-confidence snapshot above the VRAM floor (unknown snapshots
        // fail closed since C3-3).
        let mut snapshot = HardwareSnapshot::unknown();
        snapshot.gpus = vec![GpuSnapshot {
            name: "test-nvidia".into(),
            vendor: "nvidia".into(),
            vram_total_mib: Some(4096),
            vram_used_mib: Some(96),
            vram_free_mib: Some(4000),
            driver: None,
            source: "test".into(),
            confidence: Confidence::High,
        }];
        let result = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &snapshot,
            input("draft"),
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            server.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        )
        .expect("mock HTTP answer must admit creation");
        assert_eq!(queued_count(&project), 1);
        assert!(result.job.job_id.len() > 8);
        server.join();
    }

    fn event_count(project: &ProjectState, job_id: &str, event_type: &str) -> i64 {
        project
            .with_db(|db| {
                db.query_row(
                    "SELECT COUNT(*) FROM job_events WHERE job_id=?1 AND event_type=?2",
                    rusqlite::params![job_id, event_type],
                    |row| row.get(0),
                )
            })
            .unwrap()
    }

    /// The enqueue path's second half: a held row is released by its own
    /// admission, exactly once, with the admitted payload.
    #[test]
    fn a_reserved_job_is_released_by_its_admission_exactly_once() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        // Exactly one probe: the second admission below must be refused by the
        // hold predicate, not rescued by a second successful probe.
        let server = test_support::MockHttpServer::serve(vec![
            test_support::ok_response(b"hunyan3d"),
        ]);
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let manifest = registry
            .manifest("local.hunyuan")
            .cloned()
            .expect("phase8 registers local.hunyuan");
        let job_id = uuid::Uuid::now_v7();
        let reservation =
            jobs::reserve_hunyuan_generation(&project, &job_id, &input("draft"), &manifest)
                .expect("the reservation must commit the durable row");
        let id = reservation.id().to_string();
        assert!(jobs::holds_reservation(&project, &id));
        assert!(
            jobs::active_hunyuan_job(&project, Some(&id)).unwrap().is_none(),
            "the reserved row must be the only active one and must not block itself"
        );

        let created = jobs::admit_reserved_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &sufficient_snapshot(),
            input("draft"),
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            server.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
            &id,
        )
        .expect("a verified mock answer must admit the reserved row");
        assert_eq!(created.job.job_id, id);
        assert!(!jobs::holds_reservation(&project, &id));
        assert_eq!(queued_count(&project), 1);
        assert_eq!(event_count(&project, &id, "created"), 1);
        assert_eq!(event_count(&project, &id, "reservation_released"), 1);

        // The command is done: dropping its reservation must not re-open or
        // fail the released row.
        drop(reservation);
        assert_eq!(
            crate::jobs::expire_stale_engine_reservations(&project),
            0,
            "a released row is not an abandoned reservation"
        );
        assert_eq!(queued_count(&project), 1);

        // And the same hold cannot be admitted twice.
        let again = jobs::admit_reserved_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &sufficient_snapshot(),
            input("draft"),
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            server.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
            &id,
        );
        assert!(
            again.is_err(),
            "a released reservation must never be admitted a second time"
        );
        assert_eq!(event_count(&project, &id, "reservation_released"), 1);
        assert_eq!(queued_count(&project), 1);
        assert!(!jobs::holds_reservation(&project, &id));
        server.join();
    }

    /// 2. Missing probe evidence (closed port) → creation refused Unknown.
    #[test]
    fn missing_probe_evidence_refuses_creation() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let error = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &HardwareSnapshot::unknown(),
            input("draft"),
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            "http://127.0.0.1:9",
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        )
        .expect_err("closed port must refuse");
        assert!(
            error.to_string().contains("provider_readiness_unknown"),
            "must keep canonical refusal code, got: {error}"
        );
        assert_eq!(queued_count(&project), 0);
    }

    /// 3+4. Stale evidence / endpoint identity mismatch → admit refuses.
    #[test]
    fn stale_evidence_and_endpoint_mismatch_refuse_admission() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let server = test_support::MockHttpServer::serve(vec![
            test_support::ok_response(b"ok"),
        ]);
        let evidence = provider_readiness::verify_hunyuan(
            "local.hunyuan",
            "hunyuan.text_to_3d",
            server.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        );
        // Same identity admits only when the probe found the HTTP stack.
        let admitted = evidence.admit(
            "local.hunyuan",
            "hunyuan.text_to_3d",
            server.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        );
        assert!(admitted.is_ok(), "same identity must admit: {admitted:?}");
        // Different capability: refuse.
        let err = evidence
            .admit(
                "local.hunyuan",
                "hunyuan.image_to_3d",
                server.base_url(),
                HUNYUAN_PROBE_TIMEOUT_SECS,
                GATE_MODEL,
            )
            .expect_err("capability mismatch must refuse");
        assert_eq!(err.code, "provider_readiness_unknown");
        // Different endpoint: refuse.
        let err = evidence
            .admit(
                "local.hunyuan",
                "hunyuan.text_to_3d",
                "http://127.0.0.1:9",
                HUNYUAN_PROBE_TIMEOUT_SECS,
                GATE_MODEL,
            )
            .expect_err("endpoint mismatch must refuse");
        assert_eq!(err.code, "provider_readiness_unknown");
        server.join();
    }

    /// 5. Unsupported capability → Unknown, never admits.
    #[test]
    fn unsupported_capability_never_admits() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let evidence = provider_readiness::verify_hunyuan(
            "local.hunyuan",
            "mesh_processing",
            "http://127.0.0.1:9",
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        );
        let diagnostic = evidence.diagnostic();
        assert_eq!(diagnostic.state, ReadinessState::Unknown);
        assert!(!diagnostic.state.admits_execution());
    }

    /// 6. Provider unreachable → honest Offline diagnostic, creation Unknown.
    #[test]
    fn unreachable_provider_reports_offline_and_refuses() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let evidence = provider_readiness::verify_hunyuan(
            "local.hunyuan",
            "hunyuan.text_to_3d",
            "http://127.0.0.1:9",
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        );
        assert_eq!(evidence.diagnostic().state, ReadinessState::Offline);
        assert!(!evidence
            .admit(
                "local.hunyuan",
                "hunyuan.text_to_3d",
                "http://127.0.0.1:9",
                HUNYUAN_PROBE_TIMEOUT_SECS,
                GATE_MODEL
            )
            .is_ok());
    }

    /// 7. Insufficient resources → resource_blocked, no job, distinct from Offline.
    #[test]
    fn insufficient_resources_refuse_before_heavy_work() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let server = test_support::MockHttpServer::serve(vec![
            test_support::ok_response(b"ok"),
        ]);
        let (_dir, project) = project();
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let error = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &low_vram_snapshot(),
            input("high"),
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            server.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        )
        .expect_err("low VRAM high-quality must be resource-blocked");
        let message = error.to_string();
        assert!(
            message.contains("resource_blocked"),
            "resource gate must be explicit, got: {message}"
        );
        assert!(
            !message.contains("provider_unavailable"),
            "resource block must not masquerade as Offline: {message}"
        );
        assert_eq!(queued_count(&project), 0);
        server.join();
    }

    fn running_job(
        project: &ProjectState,
        request: HunyuanGenerationRequest,
    ) -> (String, HunyuanJobPayload) {
        let job_id = uuid::Uuid::now_v7().to_string();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request,
        };
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','running',?2,1,1,2,1,1,'worker')",
                    rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        (job_id, payload)
    }

    /// 8. Provider submission failure → honest job failure, no asset.
    #[test]
    fn provider_submission_failure_is_honest() {
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let server = test_support::MockHttpServer::serve(vec![
            test_support::json_response(500, "Internal Server Error", r#"{"error":"boom"}"#),
        ]);
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let error = hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
            .expect_err("500 /send must fail");
        assert!(
            error.to_string().contains("Hunyuan API error")
                || error.to_string().contains("Unavailable"),
            "unexpected: {error}"
        );
        assert_eq!(asset_count(&project), 0);
        server.join();
    }

    /// F7: a cancelled job must not produce a completed asset. The flag is
    /// set on a running row; the run fails closed and persists nothing. The
    /// pre-commit re-check in the completed branch guards the narrower
    /// window where the flag lands after the final poll (same flag, same
    /// error, reviewed; that window is not deterministically schedulable
    /// from a test).
    #[test]
    fn cancelled_job_produces_no_asset() {
        let (_dir, project) = project();
        let (job_id, payload) = running_job(&project, text_request("draft").normalize().unwrap());
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET cancellation_requested=1 WHERE job_id=?1",
                    [&job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let uid = format!("uid-{}", uuid::Uuid::now_v7());
        // Cancellation trips on the first loop check after submit, before any
        // status poll — the mock serves exactly the POST /send. (The
        // pre-commit check covers the narrower window where the flag lands
        // after the final poll; both fail with the same error.)
        let server = test_support::MockHttpServer::serve(vec![test_support::json_response(
            200,
            "OK",
            &format!(r#"{{"uid":"{uid}"}}"#),
        )]);
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let error =
            hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
                .expect_err("a cancelled job must not complete");
        assert!(
            error.to_string().contains("cancelled"),
            "unexpected: {error}"
        );
        assert_eq!(asset_count(&project), 0, "no asset for a cancelled job");
        server.join();
    }

    /// C3-1 status matrix: every non-success terminal state must fail the
    /// run with a named error and persist no asset — never Ok(completed).
    fn terminal_status_case(status_body: &str, expect_fragment: &str, exchanges: usize) {
        let _guard = lock();
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let uid = format!("uid-terminal-{}", uuid::Uuid::now_v7());
        let server = test_support::MockHttpServer::serve_with(exchanges, {
            let uid = uid.clone();
            let status_body = status_body.to_string();
            move |index, request| {
                let line = request.request_line().to_string();
                if index == 0 {
                    assert!(line.starts_with("POST /send"), "{line}");
                    test_support::json_response(200, "OK", &format!(r#"{{"uid":"{uid}"}}"#))
                } else {
                    assert!(line.starts_with("GET /status/"), "{line}");
                    test_support::ok_response(status_body.as_bytes())
                }
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let error = hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
            .expect_err("terminal status must not complete");
        assert!(
            error.to_string().contains(expect_fragment),
            "unexpected error for {status_body}: {error}"
        );
        assert_eq!(asset_count(&project), 0, "no asset for {status_body}");
        server.join();
    }

    #[test]
    fn remote_cancelled_status_fails_closed() {
        terminal_status_case(r#"{"status":"cancelled"}"#, "cancelled", 2);
    }

    #[test]
    fn remote_expired_status_fails_closed() {
        terminal_status_case(r#"{"status":"expired"}"#, "expired", 2);
    }

    #[test]
    fn unknown_status_fails_closed() {
        terminal_status_case(
            r#"{"status":"evaporated"}"#,
            "unexpected terminal status",
            2,
        );
    }

    #[test]
    fn missing_status_fails_closed() {
        terminal_status_case(r#"{"model_base64":"eA=="}"#, "unexpected terminal status", 2);
    }

    #[test]
    fn completed_with_empty_bytes_fails_closed() {
        terminal_status_case(
            r#"{"status":"completed","model_base64":""}"#,
            "empty",
            2,
        );
    }

    #[test]
    fn malformed_status_body_fails_closed_after_poll_budget() {
        // Invalid JSON fails every poll; 1 submit + 24 budgeted failures.
        terminal_status_case("not json{{{", "unreachable", 25);
    }

    /// 10. Provider reports failure → failure propagates, no asset.
    #[test]
    fn provider_reported_failure_propagates() {
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let uid = "uid-failed-1";
        let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
            if index == 0 {
                assert!(request.request_line().starts_with("POST /send"));
                test_support::json_response(200, "OK", &format!(r#"{{"uid":"{uid}"}}"#))
            } else {
                assert!(request.request_line().starts_with("GET /status/"));
                test_support::ok_response(br#"{"status":"failed","error":"shape exploded"}"#)
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let error = hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
            .expect_err("failed status must propagate");
        assert!(error.to_string().contains("shape exploded"));
        assert_eq!(asset_count(&project), 0);
        server.join();
    }

    /// 11. Completed without model → rejected, no asset.
    #[test]
    fn completed_without_model_is_rejected() {
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let uid = "uid-nomodel-1";
        let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
            if index == 0 {
                test_support::json_response(200, "OK", &format!(r#"{{"uid":"{uid}"}}"#))
            } else {
                assert!(request.request_line().starts_with("GET /status/"));
                test_support::ok_response(br#"{"status":"completed"}"#)
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let error = hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
            .expect_err("completed without model_base64 must be rejected");
        assert!(error.to_string().contains("No model"));
        assert_eq!(asset_count(&project), 0);
        server.join();
    }

    /// 12+13. Invalid / oversized GLB → C2 validation rejects, no asset.
    #[test]
    fn invalid_glb_output_is_rejected_before_persistence() {
        // Direct C2 gate proof plus worker-path proof.
        let bad = vec![0u8; 32];
        assert!(crate::c2_hunyuan_execution::validate_glb_bytes(&bad).is_err());
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let uid = "uid-badglb-1";
        let bad_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            vec![0u8; 32],
        );
        let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
            if index == 0 {
                test_support::json_response(200, "OK", &format!(r#"{{"uid":"{uid}"}}"#))
            } else {
                assert!(request.request_line().starts_with("GET /status/"));
                test_support::ok_response(
                    format!(r#"{{"status":"completed","model_base64":"{bad_b64}"}}"#).as_bytes(),
                )
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let error = hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
            .expect_err("bad GLB must be rejected");
        assert!(
            error.to_string().contains("magic") || error.to_string().contains("GLB"),
            "unexpected: {error}"
        );
        assert_eq!(asset_count(&project), 0);
        server.join();
    }

    /// 14. Valid GLB → validation passes, asset persisted with provenance.
    #[test]
    fn valid_glb_persists_asset_with_provenance() {
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let expected = crate::model3d_generation::fixture_output();
        assert!(crate::c2_hunyuan_execution::validate_glb_bytes(&expected).is_ok());
        let model_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &expected);
        let uid = "uid-good-1";
        let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
            if index == 0 {
                test_support::json_response(200, "OK", &format!(r#"{{"uid":"{uid}"}}"#))
            } else {
                assert!(request.request_line().starts_with("GET /status/"));
                test_support::ok_response(
                    format!(r#"{{"status":"completed","model_base64":"{model_b64}"}}"#).as_bytes(),
                )
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let result =
            hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
                .expect("valid GLB must persist");
        assert_eq!(result.status, "completed");
        assert_eq!(result.asset_ids.len(), 1);
        assert_eq!(asset_count(&project), 1);
        let (provider, model): (String, Option<String>) = project
            .with_db(|db| {
                db.query_row(
                    "SELECT provider_id, model_identifier FROM asset_provenance WHERE asset_id=?1",
                    [&result.asset_ids[0]],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(provider, "local.hunyuan");
        assert_eq!(model.as_deref(), Some(HUNYUAN_MODEL_IDENTIFIER));
        // F9: the persisted metadata must say `structural` — and only
        // because the canonical deep validator actually ran above.
        let (level, settings_json): (String, String) = project
            .with_db(|db| {
                db.query_row(
                    "SELECT a.validation_level, p.generation_settings_json FROM assets a JOIN asset_provenance p ON p.asset_id=a.asset_id WHERE a.asset_id=?1",
                    [&result.asset_ids[0]],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(level, "structural");
        let settings: serde_json::Value = serde_json::from_str(&settings_json).unwrap();
        assert_eq!(settings["validationLevel"], "structural");
        server.join();
    }

    /// 16. Cancellation propagates, no false completion.
    #[test]
    fn cancellation_is_propagated() {
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET cancellation_requested=1 WHERE job_id=?1",
                    [&job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let uid = "uid-cancel-1";
        // Cancellation is checked after submit but before the first status
        // poll, so the mock serves exactly one exchange (POST /send).
        let server = test_support::MockHttpServer::serve_with(1, move |index, _| {
            assert_eq!(index, 0);
            test_support::json_response(200, "OK", &format!(r#"{{"uid":"{uid}"}}"#))
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let error = hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
            .expect_err("cancelled job must not complete");
        assert!(error.to_string().contains("cancelled") || error.to_string().contains("Cancelled"));
        server.join();
    }

    /// 17. Smart Brain canonical route uses C1/C2, no bypass.
    #[test]
    fn smart_brain_canonical_route_uses_sealed_gate() {
        use crate::orchestrator::{self, TaskCapability};
        use crate::provider_readiness::SelectionGate;
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        // Without a server the canonical gate refuses — Smart Brain reports
        // refusal rather than a provider.
        let choice = crate::model_strategy::Choice {
            source: crate::model_strategy::Source::Local,
            provider_id: "local.hunyuan".into(),
            model: "tencent/Hunyuan3D-2mini".into(),
            label: "test hunyuan".into(),
            reason: "test choice".into(),
        };
        // The refusal half must not depend on ambient port-8081 state (a
        // live Hunyuan server would admit here): build the sealed gate
        // against a closed loopback port so "no server" is deterministic.
        // `model_selection_gate` embeds the production endpoint and stays
        // covered by the opt-in live test instead.
        let gate = SelectionGate::hunyuan(
            "local.hunyuan",
            "hunyuan.text_to_3d",
            "http://127.0.0.1:9",
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        );
        let binding = orchestrator::bind(TaskCapability::Model3d, None, Some(&choice), gate);
        assert!(
            binding.provider_id.is_none(),
            "no server → Smart Brain must not bind Hunyuan"
        );
        assert!(binding.reason.contains("provider_"));
        // With a mock server the sealed gate admits and binds the same choice.
        provider_readiness::clear_hunyuan_cache();
        let server = test_support::MockHttpServer::serve(vec![
            test_support::ok_response(b"ok"),
        ]);
        let gate = SelectionGate::hunyuan(
            "local.hunyuan",
            "hunyuan.text_to_3d",
            server.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        );
        let binding = orchestrator::bind(TaskCapability::Model3d, None, Some(&choice), gate);
        assert_eq!(
            binding.provider_id.as_deref(),
            Some("local.hunyuan"),
            "mock server → canonical gate must bind, got: {}",
            binding.reason
        );
        server.join();
    }

    /// R9-C2-LIVE — one controlled real inference against the live local
    /// server. Doubly opt-in: `#[ignore]`d AND requires
    /// `NEXORA_LIVE_EVIDENCE_DIR` (isolated output dir) to be set, otherwise
    /// it fails closed without submitting anything. Run explicitly only with
    /// separate authorization:
    /// `NEXORA_LIVE_EVIDENCE_DIR=<dir> cargo test -p nexora-game-studio
    /// --lib live_ -- --ignored`.
    ///
    /// The server job id is always dynamic: the worker submits once via the
    /// canonical path and persists the accepted uid in its own staging
    /// `pending.json`; if the worker is interrupted, re-running resumes that
    /// same test-owned uid (see the mock resume tests below). No hardcoded
    /// uid, no reuse of historical jobs, no second inference per job.
// engine: required=hunyuan3d reason=runs one real draft inference against the locally served Hunyuan3D API on 127.0.0.1:8081; the server must be up with its models loaded on a GPU
    #[test]
    #[ignore = "requires a live local Hunyuan3D API on 127.0.0.1:8081 with its models loaded; executes one real inference and writes the GLB into NEXORA_LIVE_EVIDENCE_DIR"]
    fn live_draft_geometry_single_controlled_inference() {
        let evidence_dir = std::env::var("NEXORA_LIVE_EVIDENCE_DIR").expect(
            "live test requires NEXORA_LIVE_EVIDENCE_DIR pointing at an isolated dir; refusing to run",
        );
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        // Real C1 admission against the LIVE endpoint: without a reachable
        // server this fails closed here and no job is created.
        let evidence = crate::c1_hunyuan_probes::run_hunyuan3d_capability_probe(
            "local.hunyuan",
            "hunyuan.text_to_3d",
            crate::provider_readiness::HUNYUAN_BASE_URL,
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        );
        let readiness = evidence
            .admit(
                "local.hunyuan",
                "hunyuan.text_to_3d",
                crate::provider_readiness::HUNYUAN_BASE_URL,
                HUNYUAN_PROBE_TIMEOUT_SECS,
                GATE_MODEL,
            )
            .expect("live server must admit draft creation");
        assert!(
            readiness.state.admits_execution(),
            "live admission must be admissible, got {:?}",
            readiness.state
        );
        // Canonical creation (live endpoint constants inside) into the
        // isolated evidence dir — never the production database or assets.
        let root = std::path::PathBuf::from(&evidence_dir);
        let _ = std::fs::remove_dir_all(&root);
        let project = ProjectState::create(&root, "Models").unwrap();
        let _temp_guard = tempdir().unwrap();
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        // A live run is operator-supervised on known hardware: supply the
        // probed-shape snapshot (unknown snapshots fail closed since C3-3).
        // Resource gating itself is covered by the mocked tests above.
        let mut snapshot = HardwareSnapshot::unknown();
        snapshot.gpus = vec![GpuSnapshot {
            name: "live-nvidia".into(),
            vendor: "nvidia".into(),
            vram_total_mib: Some(4096),
            vram_used_mib: Some(134),
            vram_free_mib: Some(3962),
            driver: None,
            source: "live".into(),
            confidence: Confidence::High,
        }];
        let created = jobs::create_hunyuan_generation(
            &project,
            &registry,
            &snapshot,
            input("draft"),
        )
        .expect("live creation must queue one job");
        let job_id = created.job.job_id.clone();
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET status='running', attempt_count=1, owner_token='worker' WHERE job_id=?1",
                    [&job_id],
                )
                .map(|_| ())
            })
            .unwrap();
        let payload: HunyuanJobPayload = project
            .with_db(|db| {
                db.query_row(
                    "SELECT payload_json FROM jobs WHERE job_id=?1",
                    [&job_id],
                    |row| row.get::<_, String>(0),
                )
            })
            .map(|json| serde_json::from_str::<HunyuanJobPayload>(&json).unwrap())
            .unwrap();
        // The worker submits exactly one /send and records the dynamic uid
        // it got back; nothing is planted and no historical uid is reused.
        let result =
            hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
                .expect("live draft inference must complete");
        assert_eq!(result.status, "completed");
        assert_eq!(result.asset_ids.len(), 1);
        let master = project
            .root
            .join("assets")
            .join("masters")
            .join(format!("{}.glb", result.asset_ids[0]));
        let bytes = std::fs::read(&master).expect("master must exist");
        assert!(!bytes.is_empty());
        crate::c2_hunyuan_execution::validate_glb_bytes(&bytes)
            .expect("live output must pass C2 validation");
    }

    fn mock_completed_status(uid: &str, model_b64: &str) -> Vec<u8> {
        format!(r#"{{"status":"completed","model_base64":"{model_b64}","model":{{"uid":"{uid}"}}}}"#)
            .into_bytes()
    }

    /// Resume binds to the test-owned uid and never resubmits: the mock
    /// serves exactly one exchange (GET /status), so any POST /send would
    /// overrun the mock and fail the test.
    #[test]
    fn resume_reuses_test_owned_uid_without_resubmission() {
        let _guard = lock();
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let uid = format!("uid-resume-{}", uuid::Uuid::now_v7());
        let staging = hunyuan_generation::job_staging_dir(&project.root, &job_id);
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("pending.json"), &uid).unwrap();
        let expected = crate::model3d_generation::fixture_output();
        let model_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &expected);
        // Two exchanges: the resume probe GET /status, then the poll GET
        // /status. Any POST /send would overrun the mock and fail the test.
        let server = test_support::MockHttpServer::serve_with(2, {
            let uid = uid.clone();
            move |index, request| {
                assert!(index < 2, "resume must never submit: exchange {index}");
                let line = request.request_line();
                assert!(
                    line.starts_with("GET /status/"),
                    "resume must poll, never submit: {line}"
                );
                assert!(
                    line.contains(&uid),
                    "resume must poll the test-owned uid: {line}"
                );
                test_support::ok_response(&mock_completed_status(&uid, &model_b64))
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let result =
            hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
                .expect("resume of the test-owned uid must complete");
        assert_eq!(result.status, "completed");
        assert_eq!(asset_count(&project), 1);
        assert!(
            !staging.join("pending.json").exists(),
            "consumed resume pointer must be cleaned"
        );
        server.join();
    }

    /// A dead uid is dropped and a fresh dynamic uid is submitted: the mock
    /// 404s the planted uid, then serves the fresh submission to completion.
    /// The worker must never adopt bytes from the dead job.
    #[test]
    fn dead_uid_pointer_is_dropped_and_fresh_submit_proceeds() {
        let _guard = lock();
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let dead = "uid-dead-0000";
        let fresh = format!("uid-fresh-{}", uuid::Uuid::now_v7());
        let staging = hunyuan_generation::job_staging_dir(&project.root, &job_id);
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("pending.json"), dead).unwrap();
        let expected = crate::model3d_generation::fixture_output();
        let model_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &expected);
        let server = test_support::MockHttpServer::serve_with(3, {
            let fresh = fresh.clone();
            move |index, request| {
                let line = request.request_line().to_string();
                match index {
                    0 => {
                        assert!(line.starts_with("GET /status/"), "{line}");
                        assert!(line.contains(dead), "first poll probes the dead uid: {line}");
                        test_support::json_response(404, "Not Found", r#"{"error":"unknown job"}"#)
                    }
                    1 => {
                        assert!(line.starts_with("POST /send"), "dead uid forces a fresh submit: {line}");
                        test_support::json_response(200, "OK", &format!(r#"{{"uid":"{fresh}"}}"#))
                    }
                    _ => {
                        assert!(line.starts_with("GET /status/"), "{line}");
                        assert!(line.contains(&fresh), "poll follows the fresh uid: {line}");
                        test_support::ok_response(&mock_completed_status(&fresh, &model_b64))
                    }
                }
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let result =
            hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
                .expect("fresh submit after a dead uid must complete");
        assert_eq!(result.status, "completed");
        assert_eq!(asset_count(&project), 1);
        server.join();
    }

    /// A garbage pointer is not a job: it is ignored and a fresh dynamic
    /// submit proceeds. No historical or foreign uid can be adopted.
    #[test]
    fn garbage_pointer_is_ignored_and_fresh_submit_proceeds() {
        let _guard = lock();
        let (_dir, project) = project();
        let (job_id, payload) =
            running_job(&project, text_request("draft").normalize().unwrap());
        let staging = hunyuan_generation::job_staging_dir(&project.root, &job_id);
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("pending.json"), "not a uid !!!").unwrap();
        let fresh = format!("uid-garbage-{}", uuid::Uuid::now_v7());
        let expected = crate::model3d_generation::fixture_output();
        let model_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &expected);
        let server = test_support::MockHttpServer::serve_with(3, {
            let fresh = fresh.clone();
            move |index, request| {
                let line = request.request_line().to_string();
                match index {
                    0 => test_support::json_response(404, "Not Found", r#"{"error":"unknown job"}"#),
                    1 => {
                        assert!(line.starts_with("POST /send"), "{line}");
                        test_support::json_response(200, "OK", &format!(r#"{{"uid":"{fresh}"}}"#))
                    }
                    _ => {
                        assert!(line.contains(&fresh), "{line}");
                        test_support::ok_response(&mock_completed_status(&fresh, &model_b64))
                    }
                }
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let result =
            hunyuan_generation::run_hunyuan_generation(&project, &job_id, "worker", &payload)
                .expect("fresh submit after garbage pointer must complete");
        assert_eq!(result.status, "completed");
        assert_eq!(asset_count(&project), 1);
        server.join();
    }

    /// Worker result vs database status: the worker reports completion, but
    /// only the run path owns the jobs.status transition. Direct invocation
    /// leaves the row `running` (the R9-C2-LIVE observation — expected
    /// harness behavior, not a production defect); the production
    /// claim_job + run_claimed path moves a queued row through to
    /// `completed` with asset + provenance.
    #[test]
    fn worker_result_and_database_status_are_distinct_until_tick() {
        let _guard = lock();
        let expected = crate::model3d_generation::fixture_output();
        let model_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &expected);
        let uid_direct = format!("uid-direct-{}", uuid::Uuid::now_v7());
        let uid_tick = format!("uid-tick-{}", uuid::Uuid::now_v7());
        // Routed by request line: probe GETs (claim-time C1), one POST
        // /send per run, and polls bound to each run's own uid. Five
        // exchanges: A POST+poll, B claim probe, B POST+poll.
        let server = test_support::MockHttpServer::serve_with(5, move |index, request| {
            let line = request.request_line().to_string();
            if line.starts_with("POST /send") {
                let uid = if index < 2 { &uid_direct } else { &uid_tick };
                test_support::json_response(200, "OK", &format!(r#"{{"uid":"{uid}"}}"#))
            } else if line.starts_with("GET /status/") {
                let uid = if line.contains(&uid_direct) {
                    &uid_direct
                } else {
                    assert!(line.contains(&uid_tick), "poll an unknown uid: {line}");
                    &uid_tick
                };
                test_support::ok_response(&mock_completed_status(uid, &model_b64))
            } else {
                assert!(
                    line.starts_with("GET / ") || line.starts_with("GET /health"),
                    "unexpected exchange: {line}"
                );
                test_support::ok_response(b"ok")
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        // Direct worker invocation: RunResult completed, row stays running.
        let (_dir_a, project_a) = project();
        let (job_a, payload_a) =
            running_job(&project_a, text_request("draft").normalize().unwrap());
        let result =
            hunyuan_generation::run_hunyuan_generation(&project_a, &job_a, "worker", &payload_a)
                .expect("direct run must complete");
        assert_eq!(result.status, "completed");
        let status_a: String = project_a
            .with_db(|db| {
                db.query_row(
                    "SELECT status FROM jobs WHERE job_id=?1",
                    [&job_a],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(
            status_a, "running",
            "the worker never transitions jobs.status; the tick owns it"
        );
        assert_eq!(asset_count(&project_a), 1);
        // Canonical tick lifecycle on a separate project: queued → running
        // → completed in the database, with asset + provenance.
        let (_dir_b, project_b) = project();
        let payload_b = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: text_request("draft").normalize().unwrap(),
        };
        let job_b = uuid::Uuid::now_v7().to_string();
        project_b
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','queued',?2,1,1,2,1,0,NULL)",
                    rusqlite::params![&job_b, &serde_json::to_string(&payload_b).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        // Production worker lifecycle (lib.rs worker loop): claim_job owns
        // the queued→running transition, run_claimed runs the worker and
        // owns running→completed. `tick` is a separate sweep with an extra
        // claim-time refusal and is not the production executor.
        let job_b_claimed = jobs::claim_job(&project_b, "worker")
            .expect("claim must succeed")
            .expect("the queued job must be claimable");
        let ran = jobs::run_claimed(&project_b, "worker", job_b_claimed, claim_inputs())
            .expect("production worker path must run the job");
        assert!(ran, "run_claimed must execute the claimed job");
        let (status_b, err_b): (String, Option<String>) = project_b
            .with_db(|db| {
                db.query_row(
                    "SELECT status, error_message FROM jobs WHERE job_id=?1",
                    [&job_b],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(
            (status_b.as_str(), err_b.as_deref()),
            ("completed", None),
            "claim+run must transition the row to completed"
        );
        assert_eq!(asset_count(&project_b), 1);
        let prov: i64 = project_b
            .with_db(|db| {
                db.query_row("SELECT COUNT(*) FROM asset_provenance", [], |row| row.get(0))
            })
            .unwrap();
        assert_eq!(prov, 1, "worker path must record provenance");
        server.join();
    }

    /// C3-3 single-flight at creation: a queued or running Hunyuan job
    /// blocks a second admission with a resource code naming the active job;
    /// no second row is inserted and no probe/submit is spent on it.
    #[test]
    fn second_creation_while_one_is_active_is_refused() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let (active_id, _) = running_job(&project, text_request("draft").normalize().unwrap());
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        let mut snapshot = HardwareSnapshot::unknown();
        snapshot.gpus = vec![GpuSnapshot {
            name: "test-nvidia".into(),
            vendor: "nvidia".into(),
            vram_total_mib: Some(4096),
            vram_used_mib: Some(96),
            vram_free_mib: Some(4000),
            driver: None,
            source: "test".into(),
            confidence: Confidence::High,
        }];
        let error = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &snapshot,
            input("draft"),
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            "http://127.0.0.1:9",
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        )
        .expect_err("a second concurrent Hunyuan job must be refused");
        let message = error.to_string();
        assert!(message.contains("resource_blocked"), "{message}");
        assert!(message.contains(&active_id), "{message}");
        // Only the pre-existing active row remains: refusal inserts nothing.
        assert_eq!(queued_count(&project), 1, "refused creation inserts no row");
        // The active job itself is unaffected.
        assert_eq!(asset_count(&project), 0);
    }

    /// C3-3 single-flight at claim: the worker loop fails the second job
    /// closed instead of double-consuming VRAM. Release is then proven by
    /// completing the first job and re-admitting.
    #[test]
    fn claim_while_another_is_active_fails_closed_then_releases() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let expected = crate::model3d_generation::fixture_output();
        let model_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &expected);
        let uid_first = format!("uid-first-{}", uuid::Uuid::now_v7());
        // Claim C1 probe GET + first run POST/poll. Routed by request line
        // so probe order never matters.
        let server = test_support::MockHttpServer::serve_with(3, move |_, request| {
            let line = request.request_line().to_string();
            if line.starts_with("POST /send") {
                test_support::json_response(200, "OK", &format!(r#"{{"uid":"{uid_first}"}}"#))
            } else if line.starts_with("GET /status/") {
                assert!(line.contains(&uid_first), "{line}");
                test_support::ok_response(&mock_completed_status(&uid_first, &model_b64))
            } else {
                assert!(
                    line.starts_with("GET / ") || line.starts_with("GET /health"),
                    "{line}"
                );
                test_support::ok_response(b"ok")
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        // First job runs to completion through the production worker path.
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: text_request("draft").normalize().unwrap(),
        };
        let first_id = uuid::Uuid::now_v7().to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','queued',?2,1,1,2,1,0,NULL)",
                    rusqlite::params![&first_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        let claimed = jobs::claim_job(&project, "worker")
            .expect("claim must succeed")
            .expect("first job claimable");
        assert!(
            jobs::run_claimed(&project, "worker", claimed, claim_inputs())
                .expect("run must return"),
            "first run executes"
        );
        // Release: the completed job no longer holds the GPU.
        assert_eq!(
            jobs::active_hunyuan_job(&project, None).expect("active check must run"),
            None,
            "completed jobs release the single-flight slot"
        );
        // Re-admission works after release (C1 via the same mock).
        let mut snapshot = HardwareSnapshot::unknown();
        snapshot.gpus = vec![GpuSnapshot {
            name: "test-nvidia".into(),
            vendor: "nvidia".into(),
            vram_total_mib: Some(4096),
            vram_used_mib: Some(96),
            vram_free_mib: Some(4000),
            driver: None,
            source: "test".into(),
            confidence: Confidence::High,
        }];
        let registry = ProviderRegistry::phase8(true, true).unwrap();
        provider_readiness::clear_hunyuan_cache();
        let server2 = test_support::MockHttpServer::serve(vec![test_support::ok_response(b"ok")]);
        let created = jobs::create_hunyuan_generation_with_endpoint(
            &project,
            &registry,
            &snapshot,
            input("draft"),
            "local.hunyuan",
            Capability::HunyuanTextTo3d,
            "hunyuan.text_to_3d",
            server2.base_url(),
            HUNYUAN_PROBE_TIMEOUT_SECS,
            GATE_MODEL,
        )
        .expect("creation must be admitted after release");
        assert!(created.job.job_id.len() > 8);
        server.join();
        server2.join();
    }

    /// C3-3 single-flight at claim: a queued job whose claim finds another
    /// Hunyuan job already holding the GPU fails closed with a resource
    /// code naming the active job — no second submission, no asset.
    #[test]
    fn claim_while_another_is_active_fails_closed() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: text_request("draft").normalize().unwrap(),
        };
        let payload_json = serde_json::to_string(&payload).unwrap();
        let active_id = format!("active-{}", uuid::Uuid::now_v7());
        let queued_id = format!("queued-{}", uuid::Uuid::now_v7());
        project
            .with_db(|db| {
                // Another worker owns the running job, so this worker's claim
                // takes the queued row and the claim gate must refuse it.
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','running',?2,1,1,2,1,1,'other-worker')",
                    rusqlite::params![&active_id, &payload_json],
                )?;
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','queued',?2,1,1,2,1,0,NULL)",
                    rusqlite::params![&queued_id, &payload_json],
                )?;
                Ok(())
            })
            .unwrap();
        // The claim-time C1 probe is served; admission succeeds so the
        // single-flight check is what refuses.
        let server = test_support::MockHttpServer::serve_with(1, move |_, request| {
            let line = request.request_line().to_string();
            assert!(
                line.starts_with("GET / ") || line.starts_with("GET /health"),
                "claim probe only: {line}"
            );
            test_support::ok_response(b"ok")
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let claimed = jobs::claim_job(&project, "worker")
            .expect("claim must succeed")
            .expect("queued row claimable");
        assert!(
            jobs::run_claimed(
                &project,
                "worker",
                claimed,
                crate::jobs::TickInputs::default()
            )
            .expect("run must return"),
            "refusal still counts as handling"
        );
        let (status, error): (String, Option<String>) = project
            .with_db(|db| {
                db.query_row(
                    "SELECT status, error_message FROM jobs WHERE job_id=?1",
                    [&queued_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(status, "failed");
        let error = error.expect("refusal must record a message");
        assert!(error.contains("resource_blocked"), "{error}");
        assert!(error.contains(&active_id), "{error}");
        assert_eq!(asset_count(&project), 0);
        server.join();
    }

    /// Claim-time VRAM re-check: sufficient at creation, insufficient at
    /// execution. A job admitted while VRAM was free must not run after
    /// another app filled the GPU — the post-claim snapshot refuses it
    /// before any submission, with no asset.
    #[test]
    fn stale_creation_snapshot_cannot_admit_an_unsafe_run() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: text_request("draft").normalize().unwrap(),
        };
        let job_id = uuid::Uuid::now_v7().to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','queued',?2,1,1,2,1,0,NULL)",
                    rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        // C1 admits (probe served) so the VRAM re-check is what refuses;
        // the inputs carry the filled-GPU snapshot, not the creation one.
        let server = test_support::MockHttpServer::serve_with(1, move |_, request| {
            let line = request.request_line().to_string();
            assert!(
                line.starts_with("GET / ") || line.starts_with("GET /health"),
                "claim probe only: {line}"
            );
            test_support::ok_response(b"ok")
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let claimed = jobs::claim_job(&project, "worker")
            .expect("claim must succeed")
            .expect("queued row claimable");
        let inputs = crate::jobs::TickInputs {
            hardware_snapshot: Some(low_vram_snapshot()),
            ..crate::jobs::TickInputs::default()
        };
        assert!(
            jobs::run_claimed(&project, "worker", claimed, inputs).expect("run must return"),
            "refusal still counts as handling"
        );
        let (status, error): (String, Option<String>) = project
            .with_db(|db| {
                db.query_row(
                    "SELECT status, error_message FROM jobs WHERE job_id=?1",
                    [&job_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(status, "failed");
        let error = error.expect("refusal must record a message");
        assert!(error.contains("resource_blocked"), "{error}");
        assert!(error.contains("3500 MiB free VRAM"), "{error}");
        assert_eq!(asset_count(&project), 0);
        server.join();
    }

    /// Unknown or missing claim-time resource state fails closed: without
    /// post-claim evidence the run fits, the job is refused, never executed.
    #[test]
    fn unknown_claim_snapshot_fails_closed() {
        for (label, snapshot) in [
            ("unknown", Some(HardwareSnapshot::unknown())),
            ("missing", None),
        ] {
            let _guard = lock();
            provider_readiness::clear_hunyuan_cache();
            let (_dir, project) = project();
            let payload = HunyuanJobPayload {
                provider_id: "local.hunyuan".into(),
                provider_version: "1.0.0".into(),
                model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
                request: text_request("draft").normalize().unwrap(),
            };
            let job_id = uuid::Uuid::now_v7().to_string();
            project
                .with_db(|db| {
                    db.execute(
                        "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','queued',?2,1,1,2,1,0,NULL)",
                        rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                    )
                    .map(|_| ())
                })
                .unwrap();
            let server = test_support::MockHttpServer::serve_with(1, move |_, request| {
                let line = request.request_line().to_string();
                assert!(
                    line.starts_with("GET / ") || line.starts_with("GET /health"),
                    "claim probe only: {line}"
                );
                test_support::ok_response(b"ok")
            });
            let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
            let claimed = jobs::claim_job(&project, "worker")
                .expect("claim must succeed")
                .expect("queued row claimable");
            let inputs = crate::jobs::TickInputs {
                hardware_snapshot: snapshot,
                ..crate::jobs::TickInputs::default()
            };
            assert!(
                jobs::run_claimed(&project, "worker", claimed, inputs).expect("run must return"),
                "refusal still counts as handling"
            );
            let (status, error): (String, Option<String>) = project
                .with_db(|db| {
                    db.query_row(
                        "SELECT status, error_message FROM jobs WHERE job_id=?1",
                        [&job_id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                })
                .unwrap();
            assert_eq!(status, "failed", "{label} snapshot must refuse");
            let error = error.expect("refusal must record a message");
            assert!(error.contains("resource_blocked"), "{label}: {error}");
            assert_eq!(asset_count(&project), 0, "{label}: no asset");
            server.join();
        }
    }

    /// TEST A/B/C — barrier-synchronized simultaneous creation race,
    /// repeated. Two workers attempt admission at the same instant against
    /// one warm C1 cache (zero network during the race — the decision under
    /// test is the single-flight DB read plus insert). After every round:
    /// never two live rows, and every refusal names resource_blocked.
    #[test]
    fn simultaneous_creation_race_never_double_admits() {
        use std::sync::Barrier;
        for round in 0..25 {
            let _guard = lock();
            provider_readiness::clear_hunyuan_cache();
            let (_dir, project) = project();
            // Warm the sealed cache (exactly one probe) so the racing
            // threads decide on cache hits. A surprise probe would refuse
            // with a provider code instead of resource_blocked and fail
            // loudly below — the test is self-validating on this point.
            let warm_server =
                test_support::MockHttpServer::serve(vec![test_support::ok_response(b"ok")]);
            let warm_url: String = warm_server.base_url().to_string();
            let _warmed = crate::provider_readiness::verify_hunyuan(
                "local.hunyuan",
                "hunyuan.text_to_3d",
                &warm_url,
                HUNYUAN_PROBE_TIMEOUT_SECS,
                HUNYUAN_MODEL_IDENTIFIER,
            );
            warm_server.join();
            let registry = ProviderRegistry::phase8(true, true).unwrap();
            let barrier = Barrier::new(2);
            let outcomes = std::sync::Mutex::new(Vec::new());
            std::thread::scope(|scope| {
                for _ in 0..2 {
                    scope.spawn(|| {
                        barrier.wait();
                        let result = jobs::create_hunyuan_generation_with_endpoint(
                            &project,
                            &registry,
                            &sufficient_snapshot(),
                            input("draft"),
                            "local.hunyuan",
                            Capability::HunyuanTextTo3d,
                            "hunyuan.text_to_3d",
                            &warm_url,
                            HUNYUAN_PROBE_TIMEOUT_SECS,
                            HUNYUAN_MODEL_IDENTIFIER,
                        );
                        outcomes.lock().unwrap().push(
                            result
                                .map(|created| created.job.job_id)
                                .map_err(|error| error.to_string()),
                        );
                    });
                }
            });
            let outcomes = outcomes.lock().unwrap();
            assert_eq!(outcomes.len(), 2, "round {round}: both workers answered");
            let admitted: Vec<&String> = outcomes
                .iter()
                .filter_map(|result| result.as_ref().ok())
                .collect();
            let refused: Vec<&String> = outcomes
                .iter()
                .filter_map(|result| result.as_ref().err())
                .collect();
            assert!(
                admitted.len() <= 1,
                "round {round}: never two live admissions, got {admitted:?}"
            );
            assert_eq!(
                admitted.len() + refused.len(),
                2,
                "round {round}: every attempt answered"
            );
            for message in &refused {
                assert!(
                    message.contains("resource_blocked"),
                    "round {round}: contention refuses with the resource policy, got {message}"
                );
            }
            let live: i64 = project
                .with_db(|db| {
                    db.query_row(
                        "SELECT COUNT(*) FROM jobs WHERE job_type='hunyuan.generate' AND status IN ('queued','running')",
                        [],
                        |row| row.get(0),
                    )
                })
                .unwrap();
            assert_eq!(
                live,
                admitted.len() as i64,
                "round {round}: the table agrees with the outcomes"
            );
        }
    }

    /// TEST F — release after failure: a failed execution frees the slot
    /// (checked twice — release is state-derived, so double release cannot
    /// corrupt anything) and the next admission succeeds.
    #[test]
    fn failed_execution_releases_the_slot() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: text_request("draft").normalize().unwrap(),
        };
        let job_id = uuid::Uuid::now_v7().to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','queued',?2,1,1,2,1,0,NULL)",
                    rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        // Claim probe ok, submission rejected: the run fails, the slot frees.
        let server = test_support::MockHttpServer::serve_with(2, move |index, request| {
            if index == 0 {
                assert!(request.request_line().starts_with("GET /"));
                test_support::ok_response(b"ok")
            } else {
                assert!(request.request_line().starts_with("POST /send"));
                test_support::json_response(500, "Internal Server Error", r#"{"error":"boom"}"#)
            }
        });
        let _ep = crate::hunyuan_generation::TestEndpoint::at(server.base_url());
        let claimed = jobs::claim_job(&project, "worker")
            .expect("claim must succeed")
            .expect("queued row claimable");
        assert!(
            jobs::run_claimed(&project, "worker", claimed, claim_inputs())
                .expect("run must return"),
            "failure still counts as handling"
        );
        let status: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT status FROM jobs WHERE job_id=?1",
                    [&job_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(status, "failed");
        // Double release is a safe no-op: the slot is derived from row
        // state, not a counter, so releasing twice cannot corrupt anything.
        assert_eq!(
            jobs::active_hunyuan_job(&project, None).expect("active check must run"),
            None
        );
        assert_eq!(
            jobs::active_hunyuan_job(&project, None).expect("active check must run"),
            None
        );
        server.join();
    }

    /// TEST G — release after cancellation: a cancelled queued job leaves
    /// the slot, and a mid-run cancellation fails the attempt without an
    /// asset and also frees the slot.
    #[test]
    fn cancelled_jobs_release_the_slot() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: text_request("draft").normalize().unwrap(),
        };
        let payload_json = serde_json::to_string(&payload).unwrap();
        let queued_id = uuid::Uuid::now_v7().to_string();
        let running_id = uuid::Uuid::now_v7().to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','queued',?2,1,1,2,1,0,NULL)",
                    rusqlite::params![&queued_id, &payload_json],
                )?;
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,started_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','running',?2,1,1,2,1,1,1,'worker')",
                    rusqlite::params![&running_id, &payload_json],
                )?;
                Ok(())
            })
            .unwrap();
        // Queued cancel transitions straight to terminal without executing.
        let cancelled =
            jobs::request_cancellation(&project, &queued_id).expect("cancel must succeed");
        assert_eq!(cancelled.status, "cancelled");
        // Mid-run cancel trips the worker's pre-execution check (no mock
        // needed: the flag is read before any provider request).
        project
            .with_db(|db| {
                db.execute(
                    "UPDATE jobs SET cancellation_requested=1 WHERE job_id=?1",
                    [&running_id],
                )
                .map(|_| ())
            })
            .unwrap();
        // The queued row is already terminal, so the only claimable row is
        // the running one; the cancelled status below proves which ran.
        let claimed = jobs::claim_job(&project, "worker")
            .expect("claim must succeed")
            .expect("running row re-claimable by its owner");
        assert!(
            jobs::run_claimed(&project, "worker", claimed, claim_inputs())
                .expect("run must return"),
            "cancellation still counts as handling"
        );
        let status: String = project
            .with_db(|db| {
                db.query_row(
                    "SELECT status FROM jobs WHERE job_id=?1",
                    [&running_id],
                    |row| row.get(0),
                )
            })
            .unwrap();
        assert_eq!(status, "cancelled");
        assert_eq!(asset_count(&project), 0);
        assert_eq!(
            jobs::active_hunyuan_job(&project, None).expect("active check must run"),
            None,
            "both cancellations freed the slot"
        );
    }

    /// TEST H — recovery keeps accounting consistent: an expired lease on
    /// a resumable Hunyuan attempt requeues (still holding the slot), while
    /// an attempt-budget-exhausted row fails terminally (freeing it).
    #[test]
    fn recovery_keeps_slot_accounting_consistent() {
        let _guard = lock();
        let (_dir, project) = project();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: text_request("draft").normalize().unwrap(),
        };
        let payload_json = serde_json::to_string(&payload).unwrap();
        let resumable_id = uuid::Uuid::now_v7().to_string();
        let exhausted_id = uuid::Uuid::now_v7().to_string();
        project
            .with_db(|db| {
                // Stale leases, owned by a dead worker: attempts left vs used up.
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,started_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','running',?2,1,1,0,1,1,0,'dead-worker')",
                    rusqlite::params![&resumable_id, &payload_json],
                )?;
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,started_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','running',?2,1,1,0,1,1,1,'dead-worker')",
                    rusqlite::params![&exhausted_id, &payload_json],
                )?;
                Ok(())
            })
            .unwrap();
        let recovered = jobs::recover_expired(&project).expect("recovery must run");
        assert_eq!(recovered, 2);
        let status_of = |id: &str| -> String {
            project
                .with_db(|db| {
                    db.query_row("SELECT status FROM jobs WHERE job_id=?1", [id], |row| {
                        row.get(0)
                    })
                })
                .unwrap()
        };
        assert_eq!(
            status_of(&resumable_id),
            "queued",
            "resumable work requeues"
        );
        assert_eq!(status_of(&exhausted_id), "failed", "exhausted budget fails");
        // The requeued row still names work that may resume: it holds the
        // slot, so a fresh admission is refused until it drains.
        assert_eq!(
            jobs::active_hunyuan_job(&project, None).expect("active check must run"),
            Some(resumable_id),
            "requeued work still holds the slot"
        );
    }

    /// Claim-time admission refuses when the server is gone: the worker loop
    /// fails the job closed with the canonical code, persists no asset, and
    /// can never submit (the override points at a closed port, so even the
    /// probe fails and no /send is possible).
    #[test]
    fn claim_without_server_fails_closed_with_canonical_code() {
        let _guard = lock();
        provider_readiness::clear_hunyuan_cache();
        let (_dir, project) = project();
        let payload = HunyuanJobPayload {
            provider_id: "local.hunyuan".into(),
            provider_version: "1.0.0".into(),
            model_identifier: Some(HUNYUAN_MODEL_IDENTIFIER.into()),
            request: text_request("draft").normalize().unwrap(),
        };
        let job_id = uuid::Uuid::now_v7().to_string();
        project
            .with_db(|db| {
                db.execute(
                    "INSERT INTO jobs (job_id,job_type,status,payload_json,payload_version,created_at_ms,updated_at_ms,max_attempts,attempt_count,owner_token) VALUES (?1,'hunyuan.generate','queued',?2,1,1,2,1,0,NULL)",
                    rusqlite::params![&job_id, &serde_json::to_string(&payload).unwrap()],
                )
                .map(|_| ())
            })
            .unwrap();
        let _ep = crate::hunyuan_generation::TestEndpoint::at("http://127.0.0.1:9");
        let claimed = jobs::claim_job(&project, "worker")
            .expect("claim must succeed")
            .expect("the queued job must be claimable");
        let ran = jobs::run_claimed(
            &project,
            "worker",
            claimed,
            crate::jobs::TickInputs::default(),
        )
        .expect("run_claimed must return, not error");
        assert!(ran, "the refusal still counts as handling the claim");
        let (status, error): (String, Option<String>) = project
            .with_db(|db| {
                db.query_row(
                    "SELECT status, error_message FROM jobs WHERE job_id=?1",
                    [&job_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
            })
            .unwrap();
        assert_eq!(status, "failed");
        let error = error.expect("refusal must record a message");
        assert!(
            error.contains("provider_readiness_unknown"),
            "claim refusal must use the canonical code: {error}"
        );
        assert_eq!(asset_count(&project), 0, "refused claim persists no asset");
    }
}
