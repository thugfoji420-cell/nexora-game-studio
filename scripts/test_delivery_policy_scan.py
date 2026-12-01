"""Source-level guard: no delivery path may opt out of evidence (R-4r).

    python scripts/test_delivery_policy_scan.py

The type system already makes `DeliveryEvidence::Unverified` unconstructible in a
production build (`#[cfg(test)]`). This scan is the second, independent check: it
fails when a production source file names the variant, when the IPC command stops
passing `Publication`, or when the production IPC call site stops naming a policy.

It reads text, not behaviour, so it is cheap enough for CI and it catches the
mistake a reviewer would otherwise have to notice by eye.
"""

import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SRC = ROOT / "src-tauri" / "src"
CHECKS = 0
FAILURES = []


def check(name, ok, detail=""):
    global CHECKS
    CHECKS += 1
    if ok:
        print("PASS  %s" % name)
    else:
        FAILURES.append(name)
        print("FAIL  %s  %s" % (name, detail))


def is_test_file(path):
    text = path.read_text(encoding="utf-8", errors="replace")
    if path.name.endswith("_tests.rs"):
        return True
    marker = text.find("#[cfg(test)]")
    return marker != -1


def main():
    files = sorted(SRC.glob("*.rs"))
    check("the crate has sources to scan", bool(files))

    offenders = []
    for path in files:
        text = path.read_text(encoding="utf-8", errors="replace")
        if "DeliveryEvidence::Unverified" not in text:
            continue
        if not is_test_file(path):
            offenders.append(path.name)
    check("no production source names the unverified variant",
          not offenders, "offenders: %s" % offenders)

    gate = (SRC / "publication_gate.rs").read_text(encoding="utf-8")
    marker = gate.find("#[cfg(test)]\n    Unverified")
    check("the unverified variant is test-only in the type", marker != -1)

    engine = (SRC / "engine_delivery.rs").read_text(encoding="utf-8")
    check("the delivery gate refuses unverified unconditionally",
          "unverified delivery refused" in engine)
    check("the gate matches only Publication outside test builds",
          "#[cfg(test)]\n        DeliveryEvidence::Unverified" in engine)

    lib = (SRC / "lib.rs").read_text(encoding="utf-8")
    check("the IPC command delivers with Publication",
          "DeliveryEvidence::Publication(&publication)" in lib)
    check("the IPC command names its delivery policy",
          "DeliveryPolicy::IntegrityVerified" in lib)
    check("the IPC command derives the publication from the approved job",
          "publication_dir(&project.root, &approved.approved_job_id)" in lib)
    check("no second production call site of deliver()",
          lib.count("engine_delivery::deliver(") == 1,
          "count=%d" % lib.count("engine_delivery::deliver("))

    print("\ndelivery policy scan: %d checks, %d failed" % (CHECKS, len(FAILURES)))
    return 0 if not FAILURES else 1


if __name__ == "__main__":
    sys.exit(main())
