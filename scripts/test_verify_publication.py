"""Publication-time gate tests (R-4o).

Every case works on a disposable copy of a *real* publication — the Tier A run
produced in R-4n — so the gate is exercised against producer bytes rather than
synthetic JSON. Signing keys are ephemeral, generated inside the temp tree and
never trusted by default: the trust store is written per test.

    python scripts/test_verify_publication.py
"""

import base64
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
sys.path.insert(0, str(HERE))

import verify_publication as gate  # noqa: E402

# A *real* publication, produced by the pipeline. The gate is only meaningful
# against producer bytes, so this suite skips (loudly) when the publication is not
# present instead of substituting synthetic JSON for it.
PUBLICATION = pathlib.Path(r"C:\Temp\nexora-r4n-20261130-2130\work\out")
if not (PUBLICATION / "processing_report.json").is_file():
    print("SKIP  publication gate: no real publication at %s" % PUBLICATION)
    sys.exit(0)
CHECKS = [0]
FAILURES = []
SKIPPED = []


def check(name, ok, detail=""):
    CHECKS[0] += 1
    if not ok:
        FAILURES.append(name)
        print("FAIL  %s  %s" % (name, detail))
    else:
        print("PASS  %s" % name)


def skip(name, why):
    SKIPPED.append((name, why))
    print("SKIP  %s (%s)" % (name, why))


def run(*args, cwd=None):
    completed = subprocess.run([sys.executable, str(HERE / "verify_publication.py")]
                               + [str(a) for a in args],
                               capture_output=True, text=True, timeout=300, cwd=cwd)
    return completed.returncode, completed.stdout + completed.stderr


def crypto_available():
    return gate._ed25519() is not None


ROOT = pathlib.Path(tempfile.mkdtemp(prefix="r4o-gate-"))
try:
    def fresh(label):
        target = ROOT / label
        if target.exists():
            shutil.rmtree(str(target))
        shutil.copytree(str(PUBLICATION), str(target))
        return target

    def attestation_of(path):
        return json.loads(pathlib.Path(path).read_text(encoding="utf-8"))

    def write_attestation(path, document):
        pathlib.Path(path).write_text(json.dumps(document, indent=1, sort_keys=True),
                                      encoding="utf-8")

    if not crypto_available():
        skip("all signature cases", "the cryptography package is not installed")
        raise SystemExit(0)

    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

    def make_key(label, key_id=None):
        key = Ed25519PrivateKey.generate()
        pem = ROOT / ("%s.pem" % label)
        pem.write_bytes(key.private_bytes(serialization.Encoding.PEM,
                                          serialization.PrivateFormat.PKCS8,
                                          serialization.NoEncryption()))
        ident = key_id or label
        pem.with_suffix(".pem.id").write_text(ident, encoding="utf-8")
        public = key.public_key().public_bytes(serialization.Encoding.Raw,
                                               serialization.PublicFormat.Raw)
        return pem, ident, base64.b64encode(public).decode("ascii")

    def trust_store(path, ident, public_b64, revoked=False):
        pathlib.Path(path).write_text(json.dumps({
            "schema": "nexora-trust-store/1.0",
            "signers": {ident: {"algorithm": "ed25519", "public_key_b64": public_b64,
                                "revoked": revoked}}}), encoding="utf-8")
        return path

    signing_key, signer_id, public_b64 = make_key("release")
    other_key, other_id, other_public = make_key("intruder")
    store = trust_store(ROOT / "trust.json", signer_id, public_b64)

    print("1. the honest path")
    work = fresh("honest")
    out = ROOT / "honest.attestation.json"
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", out, "--sign-key", signing_key)
    check("emit signs a real publication", code == 0, text[-300:])
    document = attestation_of(out)
    master_row = next(row for row in document["payload"]["publication"]["artifacts"]
                      if row["role"] == "master")
    check("attestation names the shipped master",
          master_row["sha256"]
          == hashlib.sha256((work / "clean_master.glb").read_bytes()).hexdigest(),
          master_row)
    check("attestation lists every shipped artifact",
          sorted(row["name"] for row in document["payload"]["publication"]["artifacts"])
          == sorted(p.name for p in work.glob("*.glb")),
          [row["name"] for row in document["payload"]["publication"]["artifacts"]])
    check("attestation records Tier A",
          document["payload"]["publication"]["evidence_tier"] == "ARTIFACT_BOUND")
    check("attestation records the source revision field",
          "source_revision" in document["payload"]["producer"])
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("check passes on an untouched publication", code == 0, text[-400:])
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store,
                     "--require-tier", "ARTIFACT_BOUND")
    check("required tier ARTIFACT_BOUND is satisfied", code == 0, text[-200:])

    print("\n2. artifact tampering")
    work = fresh("flip")
    out = ROOT / "flip.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    blob = bytearray((work / "clean_master.glb").read_bytes())
    blob[-1] ^= 0xFF
    (work / "clean_master.glb").write_bytes(bytes(blob))
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("altered artifact byte fails", code == 4, "exit=%d" % code)

    work = fresh("substituted")
    out = ROOT / "sub.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    shutil.copy2(str(REPO / r"test-results/e2e/projects/E2E Test Game/.nexora/jobs/"
                          r"01a1e573-17aa-7251-b70c-643844aac5f1/model3d_processing/"
                          r"clean_master.glb"), str(work / "clean_master.glb"))
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("cross-publication master substitution fails", code == 4, "exit=%d" % code)

    work = fresh("manifest")
    out = ROOT / "manifest.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    manifest = json.loads((work / "run_manifest.json").read_text())
    manifest["artifacts"][0]["sha256"] = "b" * 64
    (work / "run_manifest.json").write_text(json.dumps(manifest))
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("manifest digest disagreeing with bytes fails", code == 4, "exit=%d" % code)

    print("\n3. report and attestation tampering")
    work = fresh("report-edited")
    out = ROOT / "report.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    document = attestation_of(out)
    document["payload"]["publication"]["report"]["sha256"] = "c" * 64
    write_attestation(out, document)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("report digest changed after signing fails", code == 4, "exit=%d" % code)

    work = fresh("report-file")
    out = ROOT / "reportfile.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    report = json.loads((work / "processing_report.json").read_text())
    report["warnings"] = list(report.get("warnings") or []) + ["edited after signing"]
    (work / "processing_report.json").write_text(json.dumps(report))
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("report rewritten after signing fails", code == 4, "exit=%d" % code)

    work = fresh("artifact-path")
    out = ROOT / "path.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    document = attestation_of(out)
    document["payload"]["publication"]["artifacts"][0]["name"] = "vehicle_lod1.glb"
    write_attestation(out, document)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("artifact path changed in the attestation fails", code == 4, "exit=%d" % code)

    work = fresh("tier")
    out = ROOT / "tier.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    document = attestation_of(out)
    document["payload"]["publication"]["evidence_tier"] = "DELIVERED_MASTER"
    write_attestation(out, document)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store,
                     "--require-tier", "ARTIFACT_BOUND")
    check("weakened tier in the attestation fails", code == 4, "exit=%d" % code)

    print("\n4. signature trust")
    work = fresh("nosig")
    out = ROOT / "nosig.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("unsigned attestation is not authenticated", code == 5, "exit=%d" % code)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out)
    check("no trust store means no verification", code == 5, "exit=%d" % code)

    work = fresh("unknown-key")
    out = ROOT / "unknown.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    intruder_store = trust_store(ROOT / "intruder.json", signer_id, other_public)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", intruder_store)
    check("signature from an untrusted key is rejected", code == 4, "exit=%d" % code)

    work = fresh("unknown-id")
    out = ROOT / "unknownid.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", other_key)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("signer absent from the trust store is rejected", code == 5, "exit=%d" % code)

    work = fresh("revoked")
    out = ROOT / "revoked.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    revoked = trust_store(ROOT / "revoked.json", signer_id, public_b64, revoked=True)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", revoked)
    check("revoked signer is rejected", code == 5, "exit=%d" % code)

    work = fresh("bad-sig")
    out = ROOT / "badsig.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    document = attestation_of(out)
    raw = bytearray(base64.b64decode(document["signature"]["signature"]))
    raw[0] ^= 0xFF
    document["signature"]["signature"] = base64.b64encode(bytes(raw)).decode("ascii")
    write_attestation(out, document)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("malformed/corrupted signature fails", code in (3, 4), "exit=%d" % code)

    work = fresh("garbage-sig")
    out = ROOT / "garbage.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    document = attestation_of(out)
    document["signature"]["signature"] = "not base64!!"
    write_attestation(out, document)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("unparseable signature is rejected", code == 3, "exit=%d" % code)

    print("\n5. replay and canonicalization")
    work_one = fresh("replay-a")
    work_two = fresh("replay-b")
    # A byte-identical copy *is* the same publication, so replay is only an attack
    # when the second publication differs. Make it differ the way a second run would.
    other = json.loads((work_two / "processing_report.json").read_text())
    other["run"]["run_id"] = "f" * 32
    (work_two / "processing_report.json").write_text(json.dumps(other))
    out = ROOT / "replay.attestation.json"
    run("emit", "--report", work_one / "processing_report.json", "--dir", work_one,
        "--out", out, "--sign-key", signing_key)
    code, text = run("check", "--report", work_two / "processing_report.json",
                     "--dir", work_two, "--attestation", out, "--trust-store", store)
    check("valid attestation replayed onto a different publication fails", code == 4,
          "exit=%d" % code)

    identical = fresh("replay-identical")
    code, text = run("check", "--report", identical / "processing_report.json",
                     "--dir", identical, "--attestation", out, "--trust-store", store)
    check("identical bytes are the same publication (replay is not an attack clone)",
          code == 0, "exit=%d" % code)

    work = fresh("canon")
    out = ROOT / "canon.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    document = attestation_of(out)
    reordered = {"schema": document["schema"], "signature": document["signature"],
                 "payload": json.loads(json.dumps(document["payload"]))}
    write_attestation(out, reordered)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("reordered JSON keys do not change the canonical payload", code == 0,
          "exit=%d" % code)

    document = attestation_of(out)
    document["payload"]["publication"]["artifacts"][0]["sha256"] = \
        document["payload"]["publication"]["artifacts"][0]["sha256"].upper()
    write_attestation(out, document)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("case change to a digest invalidates the signature", code == 4, "exit=%d" % code)

    print("\n6. missing evidence and stale combinations")
    work = fresh("stale-report")
    out = ROOT / "stale.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    newer = json.loads((work / "processing_report.json").read_text())
    newer["run"]["run_id"] = "0" * 32
    (work / "processing_report.json").write_text(json.dumps(newer))
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("stale report with a newer artifact fails", code == 4, "exit=%d" % code)

    work = fresh("missing-manifest")
    out = ROOT / "missing.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    (work / "vehicle_lod1.glb").unlink()
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("a required artifact removed after signing fails", code == 2, "exit=%d" % code)

    work = fresh("missing-master")
    (work / "clean_master.glb").unlink()
    out = ROOT / "nomaster.attestation.json"
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", out, "--sign-key", signing_key)
    check("emit refuses a publication with no master", code != 0, "exit=%d" % code)

    work = fresh("unsupported")
    out = ROOT / "unsupported.attestation.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    (work / "processing_report.json").write_text("{not json")
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("unreadable report fails closed", code == 3, "exit=%d" % code)

    work = fresh("no-attestation")
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", ROOT / "absent.json", "--trust-store", store)
    check("absent attestation fails closed", code == 2, "exit=%d" % code)

    print("\n7. publication policy (R-4p)")

    def reseal(work):
        """Rewrite the (unsigned) producer attestation after editing the manifest.

        An attacker with write access to the directory can do this, so the gate
        must not depend on the producer attestation alone to notice a bad
        manifest.
        """
        manifest = work / "run_manifest.json"
        document = json.loads((work / "run_attestation.json").read_text())
        document["manifest"]["sha256"] = hashlib.sha256(
            manifest.read_bytes()).hexdigest()
        (work / "run_attestation.json").write_text(json.dumps(document))

    work = fresh("policy-no-manifest")
    (work / "run_manifest.json").unlink()
    (work / "run_attestation.json").unlink()
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "policy-no-manifest.json", "--sign-key", signing_key)
    check("a publication with no manifest is not attestable", code == 2, "exit=%d" % code)

    work = fresh("policy-unlisted-glb")
    (work / "vehicle_lod3.glb").write_bytes((work / "vehicle_lod2.glb").read_bytes())
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "policy-unlisted.json", "--sign-key", signing_key)
    check("an unregistered GLB fails the publication policy", code == 3, "exit=%d" % code)

    work = fresh("policy-exe")
    (work / "payload.exe").write_bytes(b"MZ")
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "policy-exe.json", "--sign-key", signing_key)
    check("an executable beside the publication is refused", code == 3, "exit=%d" % code)

    work = fresh("policy-manifest-symlink")
    (work / "run_manifest.json").rename(work / "run_manifest.real.json")
    os.symlink(str(work / "run_manifest.real.json"), str(work / "run_manifest.json"))
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "policy-manifest-symlink.json", "--sign-key", signing_key)
    check("a symlinked manifest is refused", code == 3, "exit=%d" % code)

    work = fresh("policy-report-symlink")
    (work / "processing_report.json").rename(work / "report.real.json")
    os.symlink(str(work / "report.real.json"), str(work / "processing_report.json"))
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "policy-report-symlink.json", "--sign-key", signing_key)
    check("a symlinked report is refused", code == 3, "exit=%d" % code)

    work = fresh("policy-stale-attestation")
    document = json.loads((work / "run_attestation.json").read_text())
    document["manifest"]["sha256"] = "0" * 64
    (work / "run_attestation.json").write_text(json.dumps(document))
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "policy-stale.json", "--sign-key", signing_key)
    check("a stale producer attestation is refused", code == 4, "exit=%d" % code)

    work = fresh("policy-report-outside")
    outside = ROOT / "outside_report.json"
    shutil.copy2(str(work / "processing_report.json"), str(outside))
    code, text = run("emit", "--report", outside, "--dir", work,
                     "--out", ROOT / "policy-outside.json", "--sign-key", signing_key)
    check("a report outside the publication directory is refused", code == 4,
          "exit=%d" % code)

    work = fresh("policy-duplicate-role")
    manifest = json.loads((work / "run_manifest.json").read_text())
    master = dict(manifest["artifacts"][0])
    master["path"] = "vehicle_lod1.glb"
    master["sha256"] = hashlib.sha256(
        (work / "vehicle_lod1.glb").read_bytes()).hexdigest()
    master["bytes"] = (work / "vehicle_lod1.glb").stat().st_size
    manifest["artifacts"].append(master)
    (work / "run_manifest.json").write_text(json.dumps(manifest))
    reseal(work)
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "policy-duplicate-role.json", "--sign-key", signing_key)
    check("two artifacts claiming the master role are refused", code == 3,
          "exit=%d" % code)

    # Two manifest rows for one physical file: the manifest would claim four
    # artifacts while shipping three (R-4q, physical identity).
    work = fresh("policy-hardlink")
    master = work / "clean_master.glb"
    lod1 = work / "vehicle_lod1.glb"
    lod1.unlink()
    try:
        os.link(str(master), str(lod1))
        manifest = json.loads((work / "run_manifest.json").read_text())
        for row in manifest["artifacts"]:
            if row.get("role") == "lod1":
                row["sha256"] = hashlib.sha256(master.read_bytes()).hexdigest()
                row["bytes"] = master.stat().st_size
        (work / "run_manifest.json").write_text(json.dumps(manifest))
        reseal(work)
        code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                         "--out", ROOT / "policy-hardlink.json")
        check("two names for one physical file are refused", code == 3,
              "exit=%d" % code)
    except OSError as exc:
        skip("hard-linked artifact", "hard links unavailable here: %s" % exc)

    work = fresh("policy-unknown-role")
    manifest = json.loads((work / "run_manifest.json").read_text())
    manifest["artifacts"][0]["role"] = "texture"
    (work / "run_manifest.json").write_text(json.dumps(manifest))
    reseal(work)
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "policy-unknown-role.json", "--sign-key", signing_key)
    check("an unknown artifact role is refused", code == 3, "exit=%d" % code)

    work = fresh("policy-manifest-edited")
    out = ROOT / "policy-manifest-edited.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    manifest = json.loads((work / "run_manifest.json").read_text())
    manifest["run"]["finished_at"] = "1900-01-01T00:00:00Z"
    (work / "run_manifest.json").write_text(json.dumps(manifest))
    reseal(work)
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("editing the manifest document breaks its signature binding", code == 4,
          "exit=%d" % code)

    work = fresh("policy-short-signature")
    out = ROOT / "policy-short-signature.json"
    run("emit", "--report", work / "processing_report.json", "--dir", work, "--out", out,
        "--sign-key", signing_key)
    document = json.loads(out.read_text(encoding="utf-8"))
    document["signature"]["signature"] = base64.b64encode(b"\x00" * 32).decode()
    out.write_text(json.dumps(document), encoding="utf-8")
    code, text = run("check", "--report", work / "processing_report.json", "--dir", work,
                     "--attestation", out, "--trust-store", store)
    check("a truncated signature is malformed, not merely wrong", code == 3,
          "exit=%d" % code)

    print("\n8. signing key hygiene")
    bad_key = ROOT / "bad.pem"
    bad_key.write_text("not a key")
    work = fresh("badkey")
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", ROOT / "bad.attestation.json", "--sign-key", bad_key)
    check("unusable signing key is refused", code == 3, "exit=%d" % code)
    check("the gate never writes a key",
          not any(p.suffix == ".pem" for p in (PUBLICATION).glob("*")))

    print("\n9. output paths (R-4q)")
    work = fresh("output-guard")
    before = sorted(p.name for p in work.iterdir())
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", work, "--sign-key", signing_key)
    check("--out equal to the publication directory is refused", code == 3,
          "exit=%d" % code)
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", work / "attestation.json", "--sign-key", signing_key)
    check("--out nested inside the publication directory is refused", code == 3,
          "exit=%d" % code)
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", work / "nested" / "attestation.json", "--sign-key", signing_key)
    check("--out in a nested subdirectory is refused", code == 3, "exit=%d" % code)
    relative = os.path.join("output-guard", "attestation.json")
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", relative, "--sign-key", signing_key, cwd=ROOT)
    check("a relative --out that resolves inside is refused", code == 3,
          "exit=%d" % code)
    alias = ROOT / "output-alias"
    try:
        os.symlink(str(work), str(alias), target_is_directory=True)
        code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                         "--out", alias / "attestation.json", "--sign-key", signing_key)
        check("a symlinked parent that resolves inside is refused", code == 3,
              "exit=%d" % code)
    except (OSError, NotImplementedError):
        skip("symlinked --out parent", "symlinks need privileges on this host")
    check("a refused --out creates no file in the publication directory",
          sorted(p.name for p in work.iterdir()) == before,
          "%r" % (sorted(p.name for p in work.iterdir()),))
    outside = ROOT / "output-ok.json"
    code, text = run("emit", "--report", work / "processing_report.json", "--dir", work,
                     "--out", outside, "--sign-key", signing_key)
    check("an --out outside the publication is written", code == 0 and outside.is_file(),
          "exit=%d" % code)
    document = json.loads(outside.read_text(encoding="utf-8"))
    check("the payload names the policy version",
          document["payload"]["publication"].get("policy_version") == gate.POLICY_VERSION,
          "%r" % (document["payload"]["publication"].get("policy_version"),))
finally:
    shutil.rmtree(str(ROOT), ignore_errors=True)

print("\npublication gate: %d checks, %d failed, %d skipped"
      % (CHECKS[0], len(FAILURES), len(SKIPPED)))
for failure in FAILURES:
    print("FAILED", failure)
sys.exit(0 if not FAILURES else 1)
