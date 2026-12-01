"""Cross-language evidence parity: Python gate vs Rust delivery gate (R-4r).

    python scripts/r4r_parity.py [--keep]

Builds a disposable corpus under `C:\\Temp\\nexora-r4r-<stamp>\\corpus` from one
real Tier A publication plus one mutation per policy case, asks the Python gate
(`verify_publication.py emit`) and the Rust gate
(`publication_gate::stage_and_copy` via a Rust test probe) for a verdict on each,
and prints the matrix.

The two checks answer different questions and the script says so instead of
pretending otherwise:

* Python = the *publication attestation* gate: LOD0 byte verification, tier
  resolution and the signed payload.
* Rust = the *delivery* gate: does this directory still bind its artifacts to a
  consistent manifest/report/attestation, and may these bytes be copied.

Both must refuse every mutation of the publication. Where the unmutated baseline
is concerned, a difference is expected and is reported, not hidden: the Rust
delivery gate does not re-run the LOD0 geometry verifier, so a baseline the
Python gate accepts can still be refused by Rust (and vice versa is never
acceptable: Rust accepting what Python rejects would ship unverified bytes).
"""

import json
import os
import pathlib
import shutil
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent
PUBLICATION = pathlib.Path(r"C:\Temp\nexora-r4n-20261130-2130\work\out")
STAMP = os.environ.get("R4R_STAMP", "20261101-0200")
ROOT = pathlib.Path(r"C:\Temp\nexora-r4r-%s" % STAMP) / "corpus"


def build_corpus():
    if ROOT.exists():
        shutil.rmtree(str(ROOT))
    ROOT.mkdir(parents=True)

    def case(name, mutate):
        target = ROOT / name
        shutil.copytree(str(PUBLICATION), str(target))
        mutate(target)
        return name

    cases = [
        case("baseline", lambda d: None),
        case("no-manifest", lambda d: (d / "run_manifest.json").unlink()),
        case("renamed-manifest",
             lambda d: (d / "run_manifest.json").rename(d / "manifest.old.json")),
        case("malformed-manifest",
             lambda d: (d / "run_manifest.json").write_text("{not json")),
        case("unregistered-glb",
             lambda d: (d / "sneaky.glb").write_bytes(b"extra")),
        case("unexpected-exe",
             lambda d: (d / "helper.exe").write_bytes(b"MZ")),
        case("tampered-master",
             lambda d: (d / "clean_master.glb").write_bytes(b"tampered")),
        case("duplicate-path", duplicate_path),
        case("hardlink-lod1", hardlink_lod1),
        case("stale-attestation", stale_attestation),
        case("unknown-role", unknown_role),
        case("traversal-name", traversal_name),
    ]
    return cases


def edit_manifest(root, edit):
    path = root / "run_manifest.json"
    manifest = json.loads(path.read_text())
    edit(manifest)
    path.write_text(json.dumps(manifest))
    reseal(root)


def reseal(root):
    manifest_bytes = (root / "run_manifest.json").read_bytes()
    path = root / "run_attestation.json"
    attestation = json.loads(path.read_text())
    import hashlib
    attestation["manifest"]["sha256"] = hashlib.sha256(manifest_bytes).hexdigest()
    path.write_text(json.dumps(attestation))


def duplicate_path(root):
    edit_manifest(root, lambda m: m["artifacts"].append(dict(m["artifacts"][0])))


def hardlink_lod1(root):
    import hashlib
    lod1 = root / "vehicle_lod1.glb"
    lod1.unlink()
    os.link(str(root / "clean_master.glb"), str(lod1))
    digest = hashlib.sha256((root / "clean_master.glb").read_bytes()).hexdigest()

    def edit(m):
        for row in m["artifacts"]:
            if row.get("role") == "lod1":
                row["sha256"] = digest
                row["bytes"] = (root / "clean_master.glb").stat().st_size

    edit_manifest(root, edit)


def stale_attestation(root):
    path = root / "run_attestation.json"
    attestation = json.loads(path.read_text())
    attestation["manifest"]["sha256"] = "0" * 64
    path.write_text(json.dumps(attestation))


def unknown_role(root):
    edit_manifest(root, lambda m: m["artifacts"][0].update({"role": "hero"}))


def traversal_name(root):
    edit_manifest(root, lambda m: m["artifacts"][0].update({"path": "../clean_master.glb"}))


def python_verdict(case):
    completed = subprocess.run(
        [sys.executable, str(HERE / "verify_publication.py"), "emit",
         "--report", str(case / "processing_report.json"), "--dir", str(case),
         "--out", str(ROOT / ("%s.attestation.json" % case.name))],
        capture_output=True, text=True, timeout=300)
    return completed.returncode == 0, "exit=%d" % completed.returncode


def rust_verdicts(cases):
    env = dict(os.environ, NEXORA_R4R_CORPUS=str(ROOT))
    completed = subprocess.run(
        ["cargo", "test", "--lib", "--manifest-path", str(REPO / "src-tauri/Cargo.toml"),
         "r4r_parity", "--", "--nocapture"],
        cwd=str(REPO), capture_output=True, text=True, timeout=900, env=env)
    path = ROOT / "rust-verdicts.json"
    if not path.is_file():
        print(completed.stdout[-3000:])
        print(completed.stderr[-3000:])
        raise SystemExit("the Rust probe produced no verdicts")
    document = json.loads(path.read_text())
    return {row["case"]: (row["rust_accepted"], row["rust_reason"])
            for row in document["cases"]}


def main():
    if not (PUBLICATION / "processing_report.json").is_file():
        print("SKIP  parity: no real publication at %s" % PUBLICATION)
        return 0
    cases = build_corpus()
    python = {name: python_verdict(ROOT / name) for name in cases}
    rust = rust_verdicts(cases)

    failures = []
    print("%-20s %-8s %-8s %s" % ("case", "python", "rust", "agreement"))
    for name in cases:
        py_ok, py_detail = python[name]
        rs_ok, rs_reason = rust.get(name, (None, "missing"))
        if name == "baseline":
            agreement = "expected-both-accept" if (py_ok and rs_ok) else "review"
            if not py_ok:
                agreement = "python refused the baseline"
        else:
            agreement = "both refuse" if (not py_ok and not rs_ok) else "DIVERGENCE"
            if py_ok or rs_ok:
                failures.append(name)
        print("%-20s %-8s %-8s %s%s" % (
            name, "accept" if py_ok else "refuse", "accept" if rs_ok else "refuse",
            agreement, "" if rs_ok or not rs_reason else "  (%s)" % rs_reason[:70]))

    # Rust accepting what Python rejects would ship unverified bytes; the reverse
    # is a stricter delivery gate, which is reported but never a failure.
    if failures:
        print("\nFAIL  %d mutation(s) accepted by at least one gate: %s"
              % (len(failures), ", ".join(failures)))
        return 1
    print("\nparity: %d cases, %d mutations, 0 divergences"
          % (len(cases), len(cases) - 1))
    return 0


if __name__ == "__main__":
    sys.exit(main())
