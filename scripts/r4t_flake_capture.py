"""Flake evidence capture (R-4t).

    python scripts/r4t_flake_capture.py [--stamp 20261101-0400]

Runs the cross-language signature tests repeatedly and records, per run, everything
needed to reconstruct a failure: the exact command, working directory, redacted
environment, interpreter and toolchain versions, repository and fixture hashes,
start/end timestamps, exit code, stdout and stderr as separate files, the isolated
temp directory, cleanup result, and a machine-readable summary.

It does not retry: a failing run is recorded and the campaign continues, so a flake
leaves a complete artifact instead of being masked. Concurrency runs the compiled
test binary directly (no shared cargo lock), each with its own TEMP/TMP, so the
only shared state is the immutable fixture source.

Exit code: 0 if every run passed, 1 if any run failed (the artifacts remain).
"""

import argparse
import datetime
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import uuid

REPO = pathlib.Path(__file__).resolve().parent.parent
HASHED_SOURCES = [
    "src-tauri/src/r4r_signature_tests.rs",
    "src-tauri/src/lod0_evidence.rs",
    "src-tauri/src/publication_gate.rs",
    "src-tauri/src/engine_delivery.rs",
    "scripts/r4r_sign_fixture.py",
    "scripts/verify_publication.py",
    "scripts/verify_lod0_evidence.py",
]
ENV_ALLOW = (
    "PATH",
    "PYTHONHASHSEED",
    "PYTHONPATH",
    "RUST_TEST_THREADS",
    "TEMP",
    "TMP",
    "SystemRoot",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
)


def sha_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def tool_version(command):
    try:
        out = subprocess.run(command, capture_output=True, text=True, timeout=30)
        return (out.stdout or out.stderr).strip().splitlines()[0]
    except (OSError, IndexError, subprocess.SubprocessError):
        return "unavailable"


def git(*args):
    try:
        out = subprocess.run(["git", *args], cwd=str(REPO), capture_output=True, text=True,
                             timeout=30)
        return out.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return ""


def redact(env):
    kept = {}
    for key in ENV_ALLOW:
        if key in env:
            value = env[key]
            if key in ("PATH", "PYTHONPATH"):
                value = "<%d entries>" % len(value.split(os.pathsep))
            kept[key] = value
    # Anything that looks like a secret is never copied, whatever its name.
    for key, value in env.items():
        if any(marker in key.upper() for marker in ("KEY", "TOKEN", "SECRET", "PASSWORD")):
            kept[key] = "<redacted>"
    return kept


def test_binary():
    completed = subprocess.run(
        ["cargo", "test", "--lib", "--no-run", "--message-format=json",
         "--manifest-path", str(REPO / "src-tauri" / "Cargo.toml")],
        cwd=str(REPO), capture_output=True, text=True, timeout=900)
    for line in completed.stdout.splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if message.get("reason") == "compiler-artifact" and message.get("executable"):
            return pathlib.Path(message["executable"])
    raise SystemExit("could not locate the test executable:\n" + completed.stderr[-2000:])


class Capture:
    def __init__(self, root, exe):
        self.root = root
        self.exe = exe
        self.results = []
        self.lock = threading.Lock()

    def run(self, label, args, *, env_extra=None, timeout=300, direct=False):
        run_id = "%s-%s" % (label, uuid.uuid4().hex[:10])
        run_dir = self.root / run_id
        run_dir.mkdir(parents=True)
        temp_dir = run_dir / "tmp"
        temp_dir.mkdir()
        env = dict(os.environ)
        env.update({"TEMP": str(temp_dir), "TMP": str(temp_dir)})
        env.update(env_extra or {})
        meta = {
            "run_id": run_id,
            "label": label,
            "iteration_args": args,
            "command": list(args) if direct else [str(self.exe), *args],
            "cwd": str(REPO),
            "environment": redact(env),
            "python": tool_version([sys.executable, "--version"]),
            "python_executable": sys.executable,
            "rustc": tool_version(["rustc", "--version"]),
            "cargo": tool_version(["cargo", "--version"]),
            "head": git("rev-parse", "HEAD"),
            "branch": git("branch", "--show-current"),
            "sources": {path: sha_file(REPO / path) for path in HASHED_SOURCES
                        if (REPO / path).is_file()},
            "fixture_script": sha_file(REPO / "scripts" / "r4r_sign_fixture.py"),
            "temp_dir": str(temp_dir),
            "concurrency_group": env_extra.get("R4T_GROUP") if env_extra else None,
            "started": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        }
        start = time.time()
        try:
            completed = subprocess.run(
                meta["command"], cwd=meta["cwd"], capture_output=True, text=True,
                timeout=timeout, env=env)
            status = completed.returncode
            stdout, stderr = completed.stdout, completed.stderr
        except subprocess.TimeoutExpired as expired:
            status = "timeout"
            stdout = (expired.stdout or b"").decode("utf-8", "replace") if isinstance(
                expired.stdout, bytes) else (expired.stdout or "")
            stderr = ((expired.stderr or b"").decode("utf-8", "replace") if isinstance(
                expired.stderr, bytes) else (expired.stderr or "")) + "\n[timeout]"
        duration = time.time() - start
        (run_dir / "stdout.txt").write_text(stdout, encoding="utf-8")
        (run_dir / "stderr.txt").write_text(stderr, encoding="utf-8")
        meta.update({
            "finished": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "duration_seconds": round(duration, 3),
            "exit_code": status,
            "skipped": "SKIP" in stdout or "SKIP" in stderr,
            "passed": status == 0,
        })
        cleanup_ok = True
        leftovers = [p.name for p in temp_dir.iterdir()]
        for name in leftovers:
            try:
                target = temp_dir / name
                if target.is_dir():
                    shutil.rmtree(str(target), ignore_errors=True)
                else:
                    target.unlink()
            except OSError:
                cleanup_ok = False
        meta["temp_leftovers_after_run"] = leftovers
        meta["cleanup_ok"] = cleanup_ok and not any(temp_dir.iterdir())
        (run_dir / "meta.json").write_text(json.dumps(meta, indent=1), encoding="utf-8")
        with self.lock:
            self.results.append(meta)
        print("  %-28s exit=%-4s %.2fs %s" % (label, status, duration,
                                              "SKIP" if meta["skipped"] else ""))
        return meta


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--stamp", default="20261101-0400")
    parser.add_argument("--sequential", type=int, default=8)
    args = parser.parse_args()
    root = pathlib.Path(r"C:\Temp\nexora-r4t-%s" % args.stamp) / "flake"
    root.mkdir(parents=True, exist_ok=True)

    print("building the test binary once ...")
    exe = test_binary()
    capture = Capture(root, exe)
    print("sequential campaign (%d runs)" % args.sequential)
    for index in range(args.sequential):
        capture.run("sequential-%02d" % index,
                    ["r4r_signature_tests", "--nocapture", "--test-threads=%d"
                     % (3 if index % 2 else 1)])

    print("concurrent campaign (3 groups x 3 runs)")
    threads = []
    for group in range(3):
        for slot in range(3):
            thread = threading.Thread(target=capture.run, args=(
                "concurrent-%d-%d" % (group, slot),
                ["r4r_signature_tests", "--nocapture"]),
                kwargs={"env_extra": {"R4T_GROUP": str(group)}})
            threads.append(thread)
            thread.start()
        for thread in threads[-3:]:
            thread.join()

    print("cleanup/restart stress (2 runs, fresh temp each)")
    for index in range(2):
        capture.run("restart-%02d" % index, ["r4r_signature_tests", "--nocapture"])

    print("delayed child (2 runs: the fixture itself, with a 1.5 s delay)")
    wrapper = root / "slow_fixture.py"
    wrapper.write_text(
        "import sys, time, runpy\n"
        "time.sleep(1.5)\n"
        "sys.argv = [sys.argv[1]] + sys.argv[2:]\n"
        "runpy.run_path(sys.argv[0], run_name='__main__')\n", encoding="utf-8")
    good = root / "good-publication"
    if good.exists():
        shutil.rmtree(str(good), ignore_errors=True)
    shutil.copytree(str(pathlib.Path(r"C:\Temp\nexora-r4n-20261130-2130\work\out")), str(good))
    for index in range(2):
        work = root / ("slow-work-%d" % index)
        work.mkdir(exist_ok=True)
        capture.run("delayed-%02d" % index,
                    [sys.executable, str(wrapper), str(REPO / "scripts" / "r4r_sign_fixture.py"),
                     str(good), str(work)], direct=True)

    print("deliberately failing fixture (proves failure evidence survives)")
    bad = root / "bad-publication"
    if bad.exists():
        shutil.rmtree(str(bad), ignore_errors=True)
    shutil.copytree(str(good), str(bad))
    (bad / "processing_report.json").write_text("{ not json", encoding="utf-8")
    bad_work = root / "bad-work"
    bad_work.mkdir(exist_ok=True)
    capture.run("expected-failure",
                [sys.executable, str(REPO / "scripts" / "r4r_sign_fixture.py"), str(bad),
                 str(bad_work)], direct=True)

    summary = {
        "runs": len(capture.results),
        "passed": sum(1 for r in capture.results if r["passed"]),
        "failed": [r["run_id"] for r in capture.results
                   if not r["passed"] and r["label"] != "expected-failure"],
        "skipped": [r["run_id"] for r in capture.results if r["skipped"]],
        "expected_failure_observed": any(r["label"] == "expected-failure" and not r["passed"]
                                         for r in capture.results),
        "cleanup_failures": [r["run_id"] for r in capture.results if not r["cleanup_ok"]],
        "runs_detail": capture.results,
    }
    (root / "summary.json").write_text(json.dumps(summary, indent=1), encoding="utf-8")
    print("\ncapture: %d runs, %d passed, %d failed, %d skipped, expected-failure observed=%s"
          % (summary["runs"], summary["passed"], len(summary["failed"]),
             len(summary["skipped"]), summary["expected_failure_observed"]))
    return 0 if not summary["failed"] else 1


if __name__ == "__main__":
    sys.exit(main())
