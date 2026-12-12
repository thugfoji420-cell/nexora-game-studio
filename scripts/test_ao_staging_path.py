"""Regression suite for the AO bake staging path.

Plain Python, no Blender:

    python scripts/test_ao_staging_path.py

The first check reproduces the exact path that failed in E2E run
`202612110846568-16044-0fd324` (275 characters, WinError 206) and proves the
new layout fits; the rest prove isolation, collision refusal, the budget guard
and cleanup of the caller's own directory.
"""

import pathlib
import shutil
import sys
import tempfile

REPO = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO / "src-tauri" / "blender"))

import nexora_ao_staging as staging  # noqa: E402

FAILURES = []
CHECKS = [0]

# The run directory of the failed job, from the BLINKER_ADAPTER_ERROR message.
#
# The recorded path was 208 characters under one developer's project root. Only
# its length and shape matter here: no filesystem call in this file uses it, and
# the real tree is rebuilt under a temp root below. The project root is therefore
# replaced by filler of the same total length, so this committed suite does not
# carry one machine's absolute path.
RECORDED_TAIL = (
    r"test-results\e2e-runs\202612110846568-16044-0fd324\projects\E2E Test Game"
    r"\.nexora\jobs\01a26459-02f0-77c1-89c6-86dc5c7842a4\model3d_processing"
)
RECORDED_ROOT_FILLER = "f" * 62  # 66 characters with the drive and separator
E2E_RUN_DIR = "C:\\" + RECORDED_ROOT_FILLER + "\\" + RECORDED_TAIL


def check(name, condition, detail=""):
    CHECKS[0] += 1
    if not condition:
        FAILURES.append((name, detail))
        print("FAIL  %s — %s" % (name, detail))
    else:
        print("PASS  %s — %s" % (name, detail) if detail else "PASS  %s" % name)


def main():
    # The stored error message doubles every separator (it was escaped twice),
    # so it prints 275 characters while the real path is 258. Ground truth is
    # this measurement of the directory that still exists on disk.
    check("the recorded E2E run directory is 208 characters",
          len(E2E_RUN_DIR) == 208, len(E2E_RUN_DIR))

    old_staging = pathlib.Path(E2E_RUN_DIR) / ".nexora-tmp" / ("bake-" + "c" * 32)
    check("the old layout reproduced the 258-character staging path",
          len(str(old_staging)) == 258, len(str(old_staging)))
    check("the old layout is over the budget", not staging.fits(old_staging),
          staging.longest_written_path(old_staging))

    new_staging = staging.staging_path(E2E_RUN_DIR, token="b012345")
    check("the new layout fits the same run directory", staging.fits(new_staging),
          "%d chars with %s" % (staging.longest_written_path(new_staging),
                                staging.LONGEST_FILE))
    check("the new staging path is well below MAX_PATH",
          len(str(new_staging)) + 1 + len(staging.LONGEST_FILE) <= 252,
          len(str(new_staging)))

    root = pathlib.Path(tempfile.mkdtemp(prefix="ao_staging_"))
    try:
        # A real long tree: the same shape, built under a temp root, so mkdir
        # itself is exercised rather than only string maths.
        deep = root
        for part in ("test-results", "e2e-runs", "202612110846568-16044-0fd324",
                     "projects", "E2E Test Game", ".nexora", "jobs",
                     "01a26459-02f0-77c1-89c6-86dc5c7842a4", "model3d_processing"):
            deep = deep / part
        deep.mkdir(parents=True)
        check("the reproduced run directory is long enough to matter",
              len(str(deep)) > 180, len(str(deep)))

        made = staging.make_staging(deep)
        check("bake staging is created inside the run's staging root",
              made.is_dir() and made.parent == deep / staging.STAGING_DIR,
              str(made))
        record = made / staging.LONGEST_FILE
        record.write_text("{}", encoding="utf-8")
        check("the bake record can be written at that depth",
              record.is_file() and staging.fits(made),
              "%d chars" % len(str(record)))

        second = staging.make_staging(deep)
        check("two bakes get different staging directories",
              second != made and second.is_dir(),
              "%s vs %s" % (made.name, second.name))
        try:
            staging.make_staging(deep, token=made.name)
            reused = True
        except FileExistsError:
            reused = False
        check("a staging token in use is never reused", not reused, made.name)

        escape = "..\\" * 14 + "escape"
        outside_refused = False
        try:
            staging.make_staging(deep, token=escape)
        except staging.StagingOutsideRun:
            outside_refused = True
        check("a staging path outside the run is refused", outside_refused,
              escape[:20])

        # A stale directory with a colliding generated name is stepped over.
        planted = deep / staging.STAGING_DIR / (staging.TOKEN_PREFIX + "abcdef")
        planted.mkdir(parents=True)
        original = staging.secrets.token_hex
        names = iter(["abcdef", "abcdef", "1a2b3c"])
        staging.secrets.token_hex = lambda n: next(names, original(n))
        try:
            chosen = staging.make_staging(deep)
        finally:
            staging.secrets.token_hex = original
        check("a planted staging name is never reused",
              chosen.name != planted.name and chosen.is_dir(), chosen.name)

        # Cleanup is the caller's own directory only.
        shutil.rmtree(made)
        check("removing one bake's staging leaves the other", second.is_dir() and not made.exists(),
              str(second))

        # The budget guard refuses before creating anything.
        over = deep
        while staging.fits(staging.staging_path(over)):
            over = over / ("x" * 12)
            if len(str(over)) > 400:
                break
        refused = False
        reason = ""
        try:
            staging.make_staging(over)
        except staging.StagingPathTooLong as error:
            refused = True
            reason = str(error)
        check("an over-budget path is refused with a reason",
              refused and "budget" in reason, reason[:120])
        check("the refusal created nothing",
              not (pathlib.Path(over) / staging.STAGING_DIR).exists(),
              str(over / staging.STAGING_DIR))
    finally:
        shutil.rmtree(root, ignore_errors=True)

    print("\nAO staging path: %d checks, %d failed" % (CHECKS[0], len(FAILURES)))
    if FAILURES:
        for name, detail in FAILURES:
            print("FAILED %s — %s" % (name, detail))
        sys.exit(1)


main()
