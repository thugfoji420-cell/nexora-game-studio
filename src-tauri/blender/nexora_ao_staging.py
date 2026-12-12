"""Short, per-run staging paths for the AO bake.

Windows refuses a path longer than MAX_PATH (260) unless it carries the
``\\\\?\\`` extended-length prefix. The bake writes two files into a staging
directory that must live inside the job's run directory, and that run directory
is already as deep as the user's project path plus
``.nexora/jobs/<job id>/model3d_processing``. The old layout added
``.nexora-tmp/bake-<32 hex>`` (50 characters) on top of it and failed in E2E run
``202612110846568-16044-0fd324`` with a 258-character path and WinError 206.
(The stored error message shows 275 characters because it escaped every
separator twice; the directory still exists and measures 258 on disk: 208 for
the run directory, 13 for ``.nexora-tmp\`` and 37 for ``bake-<32 hex>``.)

The layout below keeps every safety property of the old one:

* still inside ``<run>/<STAGING_DIR>/``, so the bake child's containment rule
  and the parent's run lease apply unchanged;
* one directory per bake, created with ``exist_ok=False``, so two bakes can
  never share staging;
* a random token, so a stale directory from a crashed bake can never be reused
  as if it were fresh;
* a budget check, so a path that cannot fit fails with a clear, actionable
  reason instead of a raw traceback from ``mkdir``.

Nothing here imports ``bpy``: the path rules are testable with a plain Python
interpreter, without starting Blender.
"""

import secrets
from pathlib import Path

# Four characters: the run directory already costs up to ~208, so the staging
# level is kept as short as a name a reviewer can still recognise.
STAGING_DIR = "bake"
# Prefix plus a 6-hex random token: 7 characters, 16.7 million values.
TOKEN_PREFIX = "b"
TOKEN_BYTES = 3
# The longest file the bake child writes into staging. The budget must leave
# room for it, not only for the directory.
LONGEST_FILE = "ao_bake_record.json"
PATH_LIMIT = 260
# Stay clearly below MAX_PATH: paths near the limit also break older tools and
# shorten the room a child process needs for its own temp files.
MARGIN = 8
STAGING_BUDGET = PATH_LIMIT - MARGIN


class StagingPathTooLong(ValueError):
    """The staging path cannot fit inside the Windows path limit."""


class StagingOutsideRun(ValueError):
    """A staging path would sit outside the run directory that owns the bake."""


def require_inside(output_dir, path) -> None:
    """Refuse a staging path that is not strictly below `output_dir`.

    The bake child enforces the same rule from its side; keeping it here too
    means a change to the layout cannot silently widen either side's authority.
    """
    try:
        Path(path).resolve().relative_to(Path(output_dir).resolve())
    except ValueError:
        raise StagingOutsideRun(
            "the bake staging directory %s is outside the run %s"
            % (path, output_dir)
        )


def staging_path(output_dir, token=None) -> Path:
    """The staging directory for one bake in ``output_dir``."""
    if token is None:
        token = TOKEN_PREFIX + secrets.token_hex(TOKEN_BYTES)
    return Path(output_dir) / STAGING_DIR / token


def longest_written_path(path) -> int:
    """Length of the longest path the bake writes below ``path``."""
    return len(str(Path(path) / LONGEST_FILE))


def fits(path) -> bool:
    """True when every file written below ``path`` fits the budget."""
    return longest_written_path(path) <= STAGING_BUDGET


def create(path) -> Path:
    """Create one exclusive staging directory at `path` and return it.

    Raises `StagingPathTooLong` before creating anything when the path (plus the
    longest file name) would not fit, and `FileExistsError` when the directory
    already exists, so a caller can never write into another bake's staging.
    """
    path = Path(path)
    if not fits(path):
        raise StagingPathTooLong(
            "the bake staging path %s would be %d characters once %s is written; "
            "the budget is %d. Shorten the project path or move the project."
            % (path, longest_written_path(path), LONGEST_FILE, STAGING_BUDGET)
        )
    path.parent.mkdir(parents=True, exist_ok=True)
    path.mkdir(parents=True, exist_ok=False)
    return path


def make_staging(output_dir, token=None, attempts=4) -> Path:
    """One exclusive staging directory for a bake in `output_dir`.

    A generated token is retried when a crashed bake left the same directory
    behind, so a one-in-a-million collision cannot fail a healthy run. An
    explicit token is never retried: a caller asking for a directory that
    exists must be told, never handed another bake's files.
    """
    for _ in range(max(1, attempts)):
        path = staging_path(output_dir, token)
        require_inside(output_dir, path)
        if not fits(path):
            raise StagingPathTooLong(
                "the bake staging path %s would be %d characters once %s is "
                "written; the budget is %d. Shorten the project path or move "
                "the project."
                % (path, longest_written_path(path), LONGEST_FILE, STAGING_BUDGET)
            )
        try:
            return create(path)
        except FileExistsError:
            if token is not None:
                raise
    raise FileExistsError(
        "no free bake staging directory in %s after %d attempts"
        % (Path(output_dir) / STAGING_DIR, max(1, attempts))
    )
