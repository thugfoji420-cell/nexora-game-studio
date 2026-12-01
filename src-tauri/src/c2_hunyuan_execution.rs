//! C2 — Hunyuan3D execution helpers (production-wired).
//!
//! This module does not own a parallel generation pipeline. The canonical
//! worker is [`crate::hunyuan_generation::run_hunyuan_generation`], which
//! implements submit → poll → retrieve → validate → commit with resume,
//! one-attempt, cancellation and provenance guarantees. This module provides
//! the shared output validation the canonical worker calls on every fresh
//! commit (`commit_generated_model`), so C2 is exercised on the production
//! commit path rather than sitting beside it.
//!
//! Live GPU inference remains gated by canonical C1 admission plus the
//! resource preflight in [`crate::jobs::create_hunyuan_generation`]. Nothing
//! here submits, polls, or fabricates provider output.

/// Maximum accepted GLB payload: 100 MiB. Larger outputs are rejected before
/// persistence so an unbounded server response cannot fill the project disk.
pub const MAX_GLB_BYTES: u64 = 100 * 1024 * 1024;

/// Validate raw model bytes before they are staged or committed.
///
/// Canonical C2 validation: non-empty, 100 MiB cap, then the shared deep GLB
/// parse (`model3d_validation::validate`) — header, version, declared
/// length, chunk boundaries, JSON chunk, glTF document structure, buffer
/// references. Magic bytes alone are never sufficient. Returns `Ok(())`
/// only when all checks pass; otherwise an honest detail string naming the
/// failed check. Never fabricates success.
pub fn validate_glb_bytes(model_bytes: &[u8]) -> Result<(), String> {
    if model_bytes.is_empty() {
        return Err("generated output is empty".to_string());
    }
    if model_bytes.len() as u64 > MAX_GLB_BYTES {
        return Err(format!(
            "generated output too large: {} bytes (max {})",
            model_bytes.len(),
            MAX_GLB_BYTES
        ));
    }
    crate::model3d_validation::validate(
        model_bytes,
        crate::model3d_validation::ModelFormat::Glb,
    )
    .map(|_| ())
    .map_err(|error| {
        format!("generated output failed structural GLB validation: {error}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only staged-file helper: mirrors the production byte checks with
    /// a caller-supplied cap so the oversized path is exercised without
    /// allocating 100 MiB.
    fn validate_glb_file(path: &std::path::Path, max_size_bytes: u64) -> Result<(), String> {
        if !path.exists() {
            return Err(format!("generated output file not found: {:?}", path));
        }
        let metadata =
            std::fs::metadata(path).map_err(|e| format!("cannot read metadata: {e}"))?;
        if metadata.len() == 0 {
            return Err("generated output file is empty".to_string());
        }
        if metadata.len() > max_size_bytes {
            return Err(format!(
                "generated output file too large: {} bytes (max {})",
                metadata.len(),
                max_size_bytes
            ));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read file: {e}"))?;
        validate_glb_bytes(&bytes)
    }

    #[test]
    fn c2_worker_quality_presets_are_canonical() {
        // The worker owns the presets; this pins the ADD-grade contract the
        // server is asked with so a drift is caught here, not in production.
        assert_eq!(
            crate::hunyuan_generation::quality_params("draft"),
            (128, 5, 5.0, 30_000)
        );
        assert_eq!(
            crate::hunyuan_generation::quality_params("standard"),
            (192, 10, 5.0, 40_000)
        );
        assert_eq!(
            crate::hunyuan_generation::quality_params("high"),
            (256, 20, 5.5, 50_000)
        );
    }

    #[test]
    fn c2_rejects_empty_output() {
        assert!(validate_glb_bytes(&[]).is_err());
    }

    #[test]
    fn c2_rejects_oversized_output() {
        assert_eq!(MAX_GLB_BYTES, 100 * 1024 * 1024);
        let dir = std::env::temp_dir().join(format!("nexora-c2-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("big.glb");
        std::fs::write(&path, vec![0u8; 16]).unwrap();
        assert!(validate_glb_file(&path, 8).is_err());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn c2_rejects_bad_magic() {
        let bad = vec![0x00u8; 16];
        let err = validate_glb_bytes(&bad).expect_err("bad magic must be rejected");
        assert!(err.contains("magic"));
    }

    /// Magic bytes alone are never sufficient: a bare 12-byte header has no
    /// JSON chunk and no glTF document, so canonical validation rejects it.
    #[test]
    fn c2_rejects_header_only_glb() {
        // 12-byte GLB header: magic "glTF", version 2, length 12.
        let mut bytes = vec![0u8; 12];
        bytes[0] = 0x67;
        bytes[1] = 0x6C;
        bytes[2] = 0x54;
        bytes[3] = 0x46;
        bytes[4] = 0x02;
        let err =
            validate_glb_bytes(&bytes).expect_err("header-only GLB must be rejected");
        assert!(err.contains("structural"), "unexpected: {err}");
    }

    fn fixture() -> Vec<u8> {
        let bytes = crate::model3d_generation::fixture_output();
        assert!(
            validate_glb_bytes(&bytes).is_ok(),
            "test fixture must pass canonical validation"
        );
        bytes
    }

    fn with_le_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn c2_rejects_wrong_version() {
        let mut bytes = fixture();
        with_le_u32(&mut bytes, 4, 1);
        let err = validate_glb_bytes(&bytes).expect_err("version 1 must be rejected");
        assert!(err.contains("version"), "unexpected: {err}");
    }

    #[test]
    fn c2_rejects_declared_length_mismatch() {
        let mut bytes = fixture();
        let declared = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        with_le_u32(&mut bytes, 8, declared + 4);
        let err =
            validate_glb_bytes(&bytes).expect_err("length mismatch must be rejected");
        assert!(err.contains("length"), "unexpected: {err}");
    }

    #[test]
    fn c2_rejects_truncated_file() {
        let bytes = fixture();
        let err =
            validate_glb_bytes(&bytes[..20]).expect_err("truncation must be rejected");
        assert!(err.contains("structural"), "unexpected: {err}");
    }

    #[test]
    fn c2_rejects_corrupt_json_chunk() {
        let mut bytes = fixture();
        // JSON chunk payload starts at offset 20; corrupt several bytes so
        // the chunk is neither UTF-8 nor valid JSON.
        for index in 20..28 {
            bytes[index] = 0xFF;
        }
        let err =
            validate_glb_bytes(&bytes).expect_err("corrupt JSON must be rejected");
        assert!(err.contains("JSON"), "unexpected: {err}");
    }

    #[test]
    fn c2_rejects_missing_asset_version() {
        // Well-formed GLB container carrying a glTF document without
        // asset.version 2.0: structurally invalid, must be rejected.
        let json = br#"{"scenes":[]}"#;
        let padded_len = (json.len() + 3) & !3;
        let total = (12 + 8 + padded_len) as u32;
        let mut bytes = Vec::with_capacity(total as usize);
        bytes.extend_from_slice(b"glTF");
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&total.to_le_bytes());
        bytes.extend_from_slice(&(padded_len as u32).to_le_bytes());
        bytes.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        bytes.extend_from_slice(json);
        bytes.resize(12 + 8 + padded_len, b' ');
        let err =
            validate_glb_bytes(&bytes).expect_err("missing asset.version must be rejected");
        assert!(err.contains("asset.version"), "unexpected: {err}");
    }

    #[test]
    fn c2_accepts_valid_fixture() {
        assert!(validate_glb_bytes(&fixture()).is_ok());
    }

    /// Fresh-commit and adoption paths share one authority: the adoption
    /// validator and the canonical C2 validator must agree on the same
    /// bytes, valid or malformed.
    #[test]
    fn c2_agrees_with_adoption_validator() {
        let good = fixture();
        assert!(validate_glb_bytes(&good).is_ok());
        assert!(crate::model3d_validation::validate(
            &good,
            crate::model3d_validation::ModelFormat::Glb
        )
        .is_ok());
        let mut bad = good.clone();
        bad[0] ^= 0xFF;
        assert!(validate_glb_bytes(&bad).is_err());
        assert!(crate::model3d_validation::validate(
            &bad,
            crate::model3d_validation::ModelFormat::Glb
        )
        .is_err());
    }
}
