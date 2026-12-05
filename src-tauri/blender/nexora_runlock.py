"""Cross-process run locks for NEXORA production output directories.

Scope: one lock per output directory, not one global lock. Two runs may write
to different directories at full speed; two runs may never write to the same
one. The resource identity is the resolved output directory, and the lock file
lives inside it (`.nexora-run.lock`), so the lock cannot survive moving the
directory and cannot be confused with another directory's lock.

Acquisition is `O_CREAT | O_EXCL`, which is atomic on a local NTFS volume: the
kernel creates the name or fails, and exactly one of any number of contenders
wins. Nothing here polls for absence and then creates.

Ownership is a random 128-bit token plus the owner's process identity. PID
alone is never trusted: on Windows the process creation time is read through
`GetProcessTimes`, so a recycled PID has a different creation time and is
treated as *not* the owner. A lock is broken automatically only when the owner
is provably gone:

* its PID no longer exists, or
* its PID exists but that process was created at a different time (PID reuse),

and the metadata is well formed. Malformed or unreadable metadata fails closed:
the lock stays and `RunLockAmbiguous` is raised. Resolving that needs an
explicit operator, never a retry loop.

Removal is also ownership-checked: the file is renamed to a unique name, the
renamed content is compared against the caller's token, and only a match is
deleted. A non-owner can therefore never release someone else's lock, and a
stale-lock recovery that races with a fresh acquisition restores what it would
have removed instead of destroying it.

Operator recovery is the only path that may remove a lock whose owner is alive
or unverifiable, and it is deliberately unreachable from ordinary code:
`force_unlock` requires a reason, the lock identity the inspection printed, an
acknowledgement of the observed owner state and (for a live or unreadable
owner) `override_active`. It writes an immutable intent record before touching
anything, re-validates the lock's token after quarantining it, puts the lock
back if the record cannot be written, and finalizes the record with the outcome.
`break_lock` is kept only to refuse: a token can be read from the lock file, so
it authorizes nothing.

Parent/child model: the parent owns the lock for the whole run. It exports the
token and path in the environment before spawning helpers, and a child verifies
that the token still matches the file before it writes anything (`lease_for`).
The child never releases an inherited lease - only the process that created the
file may remove it. A child started without the environment (a standalone bake)
takes its own lock on its own output directory.
"""
import atexit
import contextlib
import getpass
import hashlib
import json
import os
import socket
import sys
import time
import uuid
from pathlib import Path

LOCK_FILENAME = ".nexora-run.lock"
LOCK_SCHEMA = "nexora-run-lock/1.0"
ENV_TOKEN = "NEXORA_RUN_LOCK_TOKEN"
ENV_PATH = "NEXORA_RUN_LOCK_PATH"
ENV_TIMEOUT = "NEXORA_RUN_LOCK_TIMEOUT"
DEFAULT_TIMEOUT = 0.0
METADATA_GRACE_SECONDS = 2.0

AUDIT_SCHEMA = "nexora-run-recovery/1.0"
AUDIT_FILENAME_PREFIX = "recovery-"
ENV_AUDIT_DIR = "NEXORA_RECOVERY_AUDIT_DIR"
RECOVERY_MIN_REASON = 8
AUDIT_REQUIRED_FIELDS = (
    "schema", "event_id", "timestamp", "host", "operator", "target_output_dir",
    "lock_identity", "previous_owner", "owner_state", "recovery_reason",
    "authorization", "phase",
)


class RunLockError(RuntimeError):
    """Base class: the lock could not be honoured."""


class RunLockBusy(RunLockError):
    """Another live process owns the lock."""


class RunLockAmbiguous(RunLockError):
    """Ownership cannot be established, so nothing may be removed."""


class RunLockUnavailable(RunLockError):
    """The lock cannot be created at all (missing directory, network path...)."""


class RunLockUnauthorized(RunLockError):
    """A removal was attempted without the explicit operator authorization."""


class RunLockAuditUnavailable(RunLockError):
    """The recovery record could not be persisted, so nothing may be removed."""


class RemovalOutcome:
    """What a release attempt actually did.

    `removed` is the only outcome that says the lock this lease owned is gone.
    The others carry a reason and, when a copy had to be preserved, its path, so
    a refusal is actionable instead of a silent `False`. Truthiness is
    `removed`, which keeps `release()` a boolean for existing callers.
    """

    def __init__(self, outcome, detail=None, preserved=None):
        self.outcome = outcome
        self.detail = detail
        self.preserved = str(preserved) if preserved is not None else None

    @property
    def removed(self):
        return self.outcome == "removed"

    def __bool__(self):
        return self.removed

    def describe(self):
        report = {"outcome": self.outcome, "removed": self.removed}
        if self.detail:
            report["detail"] = self.detail
        if self.preserved:
            report["preserved"] = self.preserved
        return report

    def __repr__(self):
        return "RemovalOutcome(%r, %r, %r)" % (self.outcome, self.detail, self.preserved)


class Lease:
    """A held lock. `token` is the only thing that may release it."""

    def __init__(self, path, token, *, run_id, output_dir, purpose,
                 inherited=False, owner_pid=None, owner_created=None):
        self.path = Path(path)
        self.token = token
        self.run_id = run_id
        self.output_dir = str(output_dir)
        self.purpose = purpose
        self.inherited = inherited
        self.owner_pid = owner_pid if owner_pid is not None else os.getpid()
        self.owner_created = owner_created
        self.acquired_clock = time.time()
        self.released = False

    def describe(self):
        return {"path": str(self.path), "token": self.token, "run_id": self.run_id,
                "output_dir": self.output_dir, "purpose": self.purpose,
                "inherited": self.inherited, "owner_pid": self.owner_pid,
                "owner_created": self.owner_created}


def _iso(epoch):
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(epoch))


def _process_identity(pid):
    """Return {'state': alive|dead|unknown, 'created': int|None} for a PID.

    'created' is the process creation time in 100 ns units (Windows FILETIME /
    Linux starttime), which is what distinguishes a live owner from a recycled
    PID. 'unknown' means the process exists but its identity could not be read,
    which must never be treated as dead.
    """
    result = {"state": "dead", "created": None}
    if not isinstance(pid, int) or pid <= 0:
        return {"state": "unknown", "created": None}
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes

        PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
        ERROR_INVALID_PARAMETER = 87
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            code = ctypes.get_last_error()
            if code == ERROR_INVALID_PARAMETER:
                return result
            return {"state": "unknown", "created": None}
        try:
            created = wintypes.FILETIME()
            exited = wintypes.FILETIME()
            kernel = wintypes.FILETIME()
            user = wintypes.FILETIME()
            ok = kernel32.GetProcessTimes(handle, ctypes.byref(created), ctypes.byref(exited),
                                          ctypes.byref(kernel), ctypes.byref(user))
            if not ok:
                return {"state": "unknown", "created": None}
            created_value = (created.dwHighDateTime << 32) | created.dwLowDateTime
            # A terminated process can still be opened while an open handle keeps
            # its kernel object alive (a parent's Popen, for example). Its exit
            # time is then non-zero, which is the reliable "it is dead" signal.
            if exited.dwLowDateTime or exited.dwHighDateTime:
                return {"state": "dead", "created": created_value}
            return {"state": "alive", "created": created_value}
        finally:
            kernel32.CloseHandle(handle)
    stat_path = "/proc/%d/stat" % pid
    try:
        fields = Path(stat_path).read_text(encoding="utf-8", errors="replace").rsplit(")", 1)[1].split()
        if fields and fields[0] == "Z":
            return {"state": "dead", "created": int(fields[19])}
        return {"state": "alive", "created": int(fields[19])}
    except FileNotFoundError:
        return result
    except (OSError, IndexError, ValueError):
        return {"state": "unknown", "created": None}


def _is_local_path(path):
    text = str(path)
    return not (text.startswith("\\\\") or text.startswith("//"))


def _read_metadata(path):
    """Read lock metadata, tolerating the brief window while it is written."""
    deadline = time.monotonic() + METADATA_GRACE_SECONDS
    while True:
        try:
            raw = path.read_text(encoding="utf-8")
        except FileNotFoundError:
            return None
        except OSError:
            return None
        if raw.strip():
            try:
                data = json.loads(raw)
            except ValueError:
                data = None
            if isinstance(data, dict) and isinstance(data.get("token"), str):
                return data
        if time.monotonic() >= deadline:
            return None
        time.sleep(0.02)


def _write_metadata(path, metadata):
    handle = os.open(path, os.O_WRONLY | os.O_TRUNC)
    try:
        os.write(handle, json.dumps(metadata, indent=1).encode("utf-8"))
        os.fsync(handle)
    finally:
        os.close(handle)


def _read_metadata_quick(path):
    """Read completed metadata once: used on a file that was just renamed."""
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError:
        return None
    try:
        data = json.loads(raw)
    except ValueError:
        return None
    if isinstance(data, dict) and isinstance(data.get("token"), str):
        return data
    return None


def _stat_identity(path):
    """A non-constant fingerprint for a lock whose bytes cannot be read.

    Size, modification time and filesystem identity change when the file is
    replaced or edited, so a confirmation derived from them cannot be replayed
    onto different content. It is explicitly not a content hash: unreadable
    content is unverifiable, and a recovery that would displace it is refused.
    """
    try:
        info = os.stat(str(path))
    except OSError:
        return None
    return {"size": int(info.st_size),
            "mtime_ns": int(getattr(info, "st_mtime_ns", 0)),
            "file_id": "%s:%s" % (info.st_dev, info.st_ino)}


def _lock_identity(root, path, metadata):
    """A stable, non-secret digest naming exactly this lock state.

    The operator prints this from `inspect` and passes it back, so a recovery
    cannot be aimed at a lock nobody looked at. The raw token is never part of
    the value: only a truncated hash of it is (and only as a fingerprint).
    """
    resolved = str(Path(root).resolve())
    if metadata and isinstance(metadata.get("token"), str):
        token = metadata["token"]
        material = "\n".join([resolved, "metadata", token, str(metadata.get("pid")),
                              str(metadata.get("process_created")), str(metadata.get("run_id"))])
        return {"kind": "metadata",
                "confirmation": hashlib.sha256(material.encode("utf-8")).hexdigest()[:32],
                "token_fingerprint": hashlib.sha256(token.encode("utf-8")).hexdigest()[:16]}
    try:
        raw = path.read_bytes()
    except OSError:
        raw = None
    if raw is not None:
        digest = hashlib.sha256(raw).hexdigest()
        material = "\n".join([resolved, "file", digest])
        return {"kind": "file",
                "confirmation": hashlib.sha256(material.encode("utf-8")).hexdigest()[:32],
                "file_sha256": digest,
                "token_fingerprint": None}
    # Content that cannot be read still has an identity: its stat data. A
    # constant here would authorize any unreadable lock in the same directory.
    signature = _stat_identity(path)
    material = "\n".join([resolved, "unreadable",
                          json.dumps(signature, sort_keys=True)])
    return {"kind": "unreadable",
            "confirmation": hashlib.sha256(material.encode("utf-8")).hexdigest()[:32],
            "stat_identity": signature,
            "token_fingerprint": None}


def _observe(root, path=None):
    """Classify a lock once: state, owner state and the identity digest.

    `owner_state` is about *ownership*, not about the PID: a live PID whose
    creation time differs from the recorded one is `reused` (the lock's owner
    is gone), and unreadable metadata is `unknown`, never `dead`.
    """
    root = Path(root)
    path = Path(path) if path is not None else root / LOCK_FILENAME
    if not root.is_dir():
        # A path that is not a run directory is *not* "free": reporting it as
        # free would tell an operator who mistyped the directory that nothing
        # holds a lock there.
        return {"exists": False, "state": "unavailable", "path": str(path),
                "metadata": None, "owner_state": "none", "identity": None,
                "recovery": None,
                "detail": "not a run directory (missing or not a directory): %s" % root}
    present, presence_detail = _lock_presence(path)
    if not present:
        return {"exists": False, "state": "free", "path": str(path),
                "metadata": None, "owner_state": "none", "identity": None,
                "recovery": None}
    metadata = _read_metadata(path)
    identity = _process_identity((metadata or {}).get("pid"))
    if metadata is None:
        owner_state = "unknown"
    elif identity["state"] == "dead":
        owner_state = "dead"
    elif identity["state"] == "unknown":
        owner_state = "unknown"
    elif (metadata.get("process_created") is not None
          and identity["created"] is not None
          and identity["created"] != metadata.get("process_created")):
        owner_state = "reused"
    else:
        owner_state = "alive"
    state = {"alive": "locked", "unknown": "ambiguous"}.get(owner_state, "stale")
    lock_identity = _lock_identity(root, path, metadata)
    needs_override = owner_state in ("alive", "unknown")
    recovery = {
        "action": "force_unlock",
        "confirmation": lock_identity["confirmation"],
        "acknowledge_owner_state": owner_state,
        "override_active_required": needs_override,
        "command": ("python src-tauri/blender/nexora_runlock.py recover %s --reason <why> "
                    "--confirm %s --acknowledge-state %s%s"
                    % (root, lock_identity["confirmation"], owner_state,
                       " --override-active" if needs_override else "")),
    }
    observed = {"exists": True, "state": state, "path": str(path), "metadata": metadata,
                "owner_state": owner_state, "identity": lock_identity,
                "recovery": recovery}
    if presence_detail:
        observed["detail"] = presence_detail
    return observed


def inspect(output_dir):
    """Describe the lock state of a directory without modifying anything.

    The `recovery` block is what the operator path needs: the identity digest
    and the owner state this call observed, so a later recovery can prove it is
    acting on the same lock the operator was shown.
    """
    observed = _observe(output_dir)
    result = {"state": observed["state"], "path": observed["path"]}
    if observed["metadata"] is not None:
        result["metadata"] = observed["metadata"]
    if observed["state"] == "unavailable":
        result["detail"] = observed["detail"]
    if observed["exists"]:
        result["owner_state"] = observed["owner_state"]
        result["recovery"] = observed["recovery"]
        if observed["metadata"] is None:
            result["detail"] = observed.get("detail") or (
                "the lock file exists but its metadata cannot be read")
    return result


def _rename_is_noclobber():
    """True where `os.rename` refuses an existing destination.

    Python's documented contract: on Windows an existing destination always
    raises FileExistsError (`MoveFileEx` without replace); on POSIX `os.rename`
    is rename(2), which replaces the destination atomically. This is a property
    of the platform's rename, not of one filesystem, so it needs no probe.
    """
    return os.name == "nt"


def _restore_noclobber(source, target):
    """Move a set-aside lock back without ever replacing a lock that reappeared.

    `os.rename` replaces an existing target on POSIX, so restoring with it would
    destroy a lock another process created in the window between the removal and
    the restore. `os.link` creates the name only when it is free and fails when
    it is not, so it is the portable no-clobber move; the set-aside name is
    removed once the link exists.

    Where `os.link` is unavailable -- a filesystem without hard links (exFAT,
    FAT32, some SMB/NFS/FUSE mounts) or a link refused by policy -- no portable
    primitive both creates the name exclusively and moves the content. Windows
    keeps a rename fallback because its rename refuses an existing destination;
    POSIX fails closed and keeps the set-aside lock, because a rename there
    would silently replace whatever is at the name.
    """
    source = Path(source)
    target = Path(target)
    occupied = ("a new lock already occupies %s; the displaced lock is preserved "
                "at %s" % (target, source))
    try:
        os.link(source, target)
    except FileExistsError:
        return False, occupied
    except FileNotFoundError:
        return False, "the set-aside lock %s no longer exists" % source
    except OSError as link_error:
        if target.exists():
            return False, occupied
        if not _rename_is_noclobber():
            return False, (
                "the lock could not be restored safely: this filesystem does not "
                "support hard links (%s) and a rename here would replace a lock "
                "that appeared, so nothing was moved. The displaced lock is "
                "preserved at %s; restore it by hand only after confirming that "
                "no run is active" % (link_error, source))
        try:
            os.rename(source, target)
        except FileExistsError:
            return False, occupied
        except OSError as rename_error:
            return False, (
                "the lock could not be restored (%s; hard links are unavailable: "
                "%s). The displaced lock is preserved at %s"
                % (rename_error, link_error, source))
        return True, None
    try:
        os.unlink(source)
    except OSError as error:
        return True, "restored, but the set-aside copy could not be removed: %s" % error
    return True, None


def _remove_owned(path, token):
    """Delete a lock file only if it still carries `token`.

    Returns a `RemovalOutcome`, not a bool: "the lock is gone", "it is somebody
    else's and went back", "it is somebody else's and is preserved here" and
    "it could not be touched" need different reactions, and only the first may
    be reported as a completed release.
    """
    temporary = path.with_name("%s.release-%s" % (path.name, uuid.uuid4().hex))
    try:
        os.rename(path, temporary)
    except FileNotFoundError:
        return RemovalOutcome("gone", "the lock was no longer there")
    except OSError as error:
        return RemovalOutcome("failed", "the lock could not be set aside: %s" % error)
    try:
        metadata = json.loads(temporary.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        metadata = None
    if not isinstance(metadata, dict) or metadata.get("token") != token:
        # Someone else's lock: put it back rather than destroy it, and never
        # replace a lock that appeared while the token was being checked.
        restored, restore_error = _restore_noclobber(temporary, path)
        if restored:
            return RemovalOutcome(
                "not-owner-restored",
                "the lock now belongs to another run; it was put back")
        return RemovalOutcome(
            "not-owner-preserved",
            "the lock now belongs to another run and could not be put back (%s); "
            "its content is preserved at %s" % (restore_error, temporary),
            preserved=temporary)
    try:
        temporary.unlink()
    except OSError as error:
        return RemovalOutcome(
            "removed",
            "the lock was removed, but its set-aside copy could not be deleted: %s"
            % error, preserved=temporary)
    return RemovalOutcome("removed")


def _break_stale(path, observed_token):
    """Atomically take a lock judged stale, restoring it if we were wrong.

    Returns `(outcome, detail)`. The detail names any preserved copy, so the
    refusal that follows can tell an operator what to recover and where.
    """
    quarantine = path.with_name("%s.stale-%s" % (path.name, uuid.uuid4().hex))
    try:
        os.rename(path, quarantine)
    except FileNotFoundError:
        return "gone", None
    except OSError as error:
        return "failed", "the lock could not be renamed for removal: %s" % error
    try:
        metadata = json.loads(quarantine.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        metadata = None
    if not isinstance(metadata, dict) or metadata.get("token") != observed_token:
        # A fresh lock appeared between the inspection and the rename. Restore
        # without ever replacing a name somebody else now owns.
        restored, detail = _restore_noclobber(quarantine, path)
        if restored:
            return "raced", None
        return "ambiguous", "the displaced lock is preserved at %s (%s)" % (
            quarantine, detail)
    try:
        quarantine.unlink()
    except OSError:
        pass
    return "broken", None


def acquire(output_dir, *, run_id=None, timeout=None, purpose="pipeline", poll=0.05):
    """Take the lock for `output_dir`, or raise.

    `timeout` is a bounded wait in seconds (default: $NEXORA_RUN_LOCK_TIMEOUT or
    0, i.e. fail fast). Waiting never bypasses the ownership rules: a busy lock
    held by a live process is only ever waited on, never removed.
    """
    if timeout is None:
        try:
            timeout = float(os.environ.get(ENV_TIMEOUT, DEFAULT_TIMEOUT))
        except ValueError:
            timeout = DEFAULT_TIMEOUT
    root = Path(output_dir)
    if not _is_local_path(root):
        raise RunLockUnavailable(
            "refusing to lock a network path (%s): O_EXCL is not atomic on every "
            "network filesystem, so exclusion cannot be guaranteed" % root)
    if not root.is_dir():
        raise RunLockUnavailable("the output directory does not exist: %s" % root)
    path = root / LOCK_FILENAME
    deadline = time.monotonic() + max(timeout, 0.0)
    while True:
        try:
            handle = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
        except FileExistsError:
            metadata = _read_metadata(path)
            if metadata is None:
                raise RunLockAmbiguous(
                    "the lock %s exists but cannot be read; ownership is unknown, so it "
                    "was not removed. Inspect it and use the audited operator recovery "
                    "(python src-tauri/blender/nexora_runlock.py recover %s ...) after "
                    "confirming no run is active." % (path, root))
            identity = _process_identity(metadata.get("pid"))
            if identity["state"] == "unknown":
                error = RunLockBusy(
                    "the lock %s is held by pid %s whose identity cannot be verified; "
                    "refusing to treat it as dead" % (path, metadata.get("pid")))
                error.holder = metadata
                raise error
            owner_live = identity["state"] == "alive" and (
                metadata.get("process_created") is None
                or identity["created"] is None
                or identity["created"] == metadata.get("process_created"))
            if owner_live:
                if time.monotonic() < deadline:
                    time.sleep(poll)
                    continue
                error = RunLockBusy(
                    "the output directory %s is locked by run %s (pid %s, since %s): %s"
                    % (root, metadata.get("run_id"), metadata.get("pid"),
                       metadata.get("acquired_at"), path))
                error.holder = metadata
                raise error
            outcome, stale_detail = _break_stale(path, metadata["token"])
            if outcome in ("gone", "raced", "broken"):
                continue
            raise RunLockAmbiguous(
                "a stale lock at %s could not be recovered safely (%s%s); refusing to "
                "proceed unlocked"
                % (path, outcome,
                   "" if not stale_detail else ": " + stale_detail))
        except OSError as error:
            raise RunLockUnavailable("the lock %s could not be created: %s" % (path, error))
        identity = _process_identity(os.getpid())
        metadata = {
            "schema": LOCK_SCHEMA,
            "token": uuid.uuid4().hex,
            "pid": os.getpid(),
            "process_created": identity["created"],
            "host": socket.gethostname(),
            "run_id": run_id,
            "purpose": purpose,
            "output_dir": str(root.resolve()),
            "acquired_at": _iso(time.time()),
            "acquired_epoch": round(time.time(), 3),
            "python": ".".join(str(part) for part in sys.version_info[:3]),
            "argv": list(sys.argv)[:8],
        }
        try:
            _write_metadata(path, metadata)
        except OSError as error:
            # Close our own descriptor *before* removing the file: on Windows an
            # open handle refuses the delete, and a leftover zero-byte lock is
            # read as ambiguous by every later run, so one transient write
            # failure would otherwise wedge the directory until an operator
            # force-unlocked it.
            os.close(handle)
            try:
                path.unlink()
            except OSError:
                pass
            raise RunLockUnavailable("the lock metadata could not be written: %s" % error)
        os.close(handle)
        return Lease(path, metadata["token"], run_id=run_id, output_dir=root,
                     purpose=purpose, owner_pid=os.getpid(),
                     owner_created=identity["created"])


def release_with_outcome(lease):
    """Release a lease and report exactly what happened.

    The lease is only marked released once the attempt reached a definite
    state; a transient failure (the lock could not be set aside) leaves it
    retryable instead of silently abandoning a lock this process still owns.
    """
    if lease is None:
        return RemovalOutcome("failed", "no lease was supplied")
    if getattr(lease, "released", False):
        return RemovalOutcome("already-released", "this lease was already released")
    if lease.inherited:
        return RemovalOutcome("inherited", "an inherited lease is never released")
    outcome = _remove_owned(Path(lease.path), lease.token)
    if outcome.outcome != "failed":
        lease.released = True
    lease.last_release = outcome
    return outcome


def release(lease):
    """Release a lease this process created. Never removes another's lock."""
    return release_with_outcome(lease).removed


def assert_held(lease):
    """Raise unless `lease` still owns its lock file."""
    if lease is None:
        raise RunLockError("no lease was supplied, so ownership cannot be proven")
    if lease.inherited:
        metadata = _read_metadata(Path(lease.path))
        if not metadata or metadata.get("token") != lease.token:
            raise RunLockError(
                "the inherited lease on %s is no longer valid (the owning run has "
                "released it); refusing to write final artifacts" % lease.path)
        return
    metadata = _read_metadata(Path(lease.path))
    if not metadata:
        raise RunLockError(
            "the lock %s disappeared while this run still needed it; another process "
            "may have broken a stale lock - refusing to publish" % lease.path)
    if metadata.get("token") != lease.token:
        raise RunLockError(
            "the lock %s is now owned by run %s; refusing to write final artifacts"
            % (lease.path, metadata.get("run_id")))


def export_to_environment(lease):
    """Pass an owned lease to child processes (they verify, never release)."""
    os.environ[ENV_TOKEN] = lease.token
    os.environ[ENV_PATH] = str(lease.path)


def inherited_lease(output_dir):
    """Return a Lease for the environment's lease if it covers `output_dir`."""
    token = os.environ.get(ENV_TOKEN)
    declared = os.environ.get(ENV_PATH)
    if not token:
        return None
    if not declared:
        raise RunLockError("%s is set without %s: refusing to guess the lock identity"
                           % (ENV_TOKEN, ENV_PATH))
    path = Path(declared)
    root = Path(output_dir)
    # A helper may write into the locked directory itself or into a staging
    # subdirectory of it (the AO bake writes into `<run>/.nexora-tmp/...`), and
    # nowhere else.
    candidates = [root / LOCK_FILENAME, root.parent / LOCK_FILENAME]
    same = False
    for candidate in candidates:
        try:
            if path.resolve() == candidate.resolve():
                same = True
                break
        except OSError:
            continue
    if not same:
        raise RunLockError(
            "the inherited lease (%s) does not belong to %s; refusing to write there"
            % (path, output_dir))
    metadata = _read_metadata(path)
    if not metadata:
        raise RunLockError(
            "the inherited lease %s no longer exists: the owning run ended before this "
            "process wrote anything" % path)
    if metadata.get("token") != token:
        raise RunLockError(
            "the inherited lease token no longer matches %s; the run that owns this "
            "directory is not the one that started this process" % path)
    return Lease(path, token, run_id=metadata.get("run_id"), output_dir=output_dir,
                 purpose="inherited", inherited=True, owner_pid=metadata.get("pid"),
                 owner_created=metadata.get("process_created"))


def _lock_presence(path):
    """(present, detail) for a lock path, without mistaking denial for absence.

    `Path.exists()` returns False when the stat itself is denied, so a lock that
    exists but cannot be accessed would be presented as a free directory. A
    failed stat is therefore reported as present-and-unknown, the same
    fail-closed reading as unreadable content.
    """
    try:
        os.stat(str(path))
        return True, None
    except FileNotFoundError:
        return False, None
    except OSError as error:
        return True, "the lock path exists but cannot be accessed: %s" % error


@contextlib.contextmanager
def lease_for(output_dir, *, run_id=None, purpose="helper", timeout=None):
    """Hold the lock for a block: inherit the parent's or take our own."""
    inherited = inherited_lease(output_dir)
    if inherited is not None:
        yield inherited
        return
    own = acquire(output_dir, run_id=run_id, purpose=purpose, timeout=timeout)
    try:
        yield own
    finally:
        release(own)


def break_lock(output_dir, *, token=None, force=False):
    """Refused by design: use the audited operator recovery instead.

    Two earlier forms of this function were unsafe. `force=True` removed live
    owners with no record of who did it, and any supplied token was accepted as
    authority even though the token is readable from the lock file itself, so it
    proved nothing. A third path deleted the lock outright when the token check
    could not run. None of those may exist: removal of someone else's lock is an
    operator decision and belongs in `force_unlock` (or the CLI below), which
    requires a reason, the inspected identity and an audit record.
    """
    raise RunLockUnauthorized(
        "break_lock() cannot remove a lock (%s): an owner token is readable from the lock "
        "file, so it authorizes nothing, and no caller may remove a lock silently. "
        "Inspect the directory, then use the audited operator recovery: "
        "python src-tauri/blender/nexora_runlock.py recover %s --reason ... --confirm ..."
        % (Path(output_dir) / LOCK_FILENAME, Path(output_dir)))


def _default_audit_dir():
    """Where recovery records live when the caller names no directory.

    Deliberately outside any run directory: the record must outlive the
    directory being recovered and must never sit where a run deletes files.
    """
    override = os.environ.get(ENV_AUDIT_DIR)
    if override:
        return Path(override)
    if os.name == "nt":
        base = os.environ.get("LOCALAPPDATA") or os.environ.get("APPDATA")
        if base:
            return Path(base) / "Nexora" / "run-lock-recovery"
    base = os.environ.get("XDG_STATE_HOME")
    if base:
        return Path(base) / "nexora" / "run-lock-recovery"
    return Path.home() / ".local" / "state" / "nexora" / "run-lock-recovery"


def _audit_store(audit_dir=None):
    """Return a writable audit directory or raise: auditing is mandatory."""
    store = Path(audit_dir) if audit_dir else _default_audit_dir()
    try:
        store.mkdir(parents=True, exist_ok=True)
    except OSError as error:
        raise RunLockAuditUnavailable(
            "the recovery audit directory %s cannot be used: %s" % (store, error))
    if not store.is_dir():
        raise RunLockAuditUnavailable(
            "the recovery audit location %s is not a directory" % store)
    probe = store / (".probe-%s" % uuid.uuid4().hex)
    try:
        handle = os.open(probe, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
    except OSError as error:
        raise RunLockAuditUnavailable(
            "the recovery audit directory %s is not writable: %s" % (store, error))
    try:
        os.write(handle, b"ok")
        os.fsync(handle)
    except OSError as error:
        raise RunLockAuditUnavailable(
            "the recovery audit directory %s failed a write test: %s" % (store, error))
    finally:
        os.close(handle)
        try:
            probe.unlink()
        except OSError:
            pass
    return store


def _predecessor(store):
    """The newest finalized record, so the log is a checkable chain."""
    finished = sorted(Path(store).glob(AUDIT_FILENAME_PREFIX + "*.result.json"))
    if not finished:
        return None
    latest = finished[-1]
    try:
        digest = hashlib.sha256(latest.read_bytes()).hexdigest()
    except OSError:
        return None
    return {"file": latest.name, "sha256": digest}


def _write_audit(store, event, phase, payload=None):
    """Create one immutable record. `O_EXCL` means a record is never reused."""
    record = dict(event)
    record["phase"] = phase
    record["result"] = payload
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    target = Path(store) / ("%s%s-%s.%s.json"
                            % (AUDIT_FILENAME_PREFIX, stamp, event["event_id"], phase))
    data = json.dumps(record, indent=1, sort_keys=True).encode("utf-8")
    try:
        handle = os.open(target, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
    except OSError as error:
        raise RunLockAuditUnavailable(
            "the recovery audit record %s could not be created: %s" % (target, error))
    try:
        os.write(handle, data)
        os.fsync(handle)
    except OSError as error:
        os.close(handle)
        try:
            target.unlink()
        except OSError:
            pass
        raise RunLockAuditUnavailable(
            "the recovery audit record %s could not be written: %s" % (target, error))
    os.close(handle)
    _fsync_directory(target.parent)
    return target


def _fsync_directory(directory):
    """Make a just-created record name durable, not only its contents.

    POSIX fsyncs a file's data and metadata but not the directory entry that
    names it, so a crash could lose the record's name while its bytes are on
    disk. Windows exposes no directory handle to flush and NTFS journals
    metadata, so this is a no-op there. Best effort: a filesystem that refuses
    the directory handle must not fail a recovery whose record is written.
    """
    if os.name == "nt":
        return
    try:
        handle = os.open(str(directory), os.O_RDONLY)
    except OSError:
        return
    try:
        os.fsync(handle)
    except OSError:
        pass
    finally:
        os.close(handle)


def _finalize_audit(store, event, payload):
    """Best-effort result record; the intent record already exists."""
    try:
        return _write_audit(store, event, "result", payload)
    except RunLockAuditUnavailable:
        return None


def _operator_identity(operator=None):
    """Who ran the recovery, as far as a local process can honestly say."""
    if operator:
        return {"name": str(operator), "source": "explicit-argument",
                "identity_verified": False}
    try:
        user = getpass.getuser()
    except Exception:
        user = "unknown"
    return {"name": "local:%s@%s" % (user, socket.gethostname()),
            "source": "local-session", "identity_verified": False,
            "note": "local session only: this record does not prove who ran it"}


def _owner_snapshot(observed):
    """The previous owner as the record will keep it (never the raw token)."""
    metadata = observed["metadata"] or {}
    identity = observed["identity"] or {}
    snapshot = {
        "pid": metadata.get("pid"),
        "process_created": metadata.get("process_created"),
        "host": metadata.get("host"),
        "run_id": metadata.get("run_id"),
        "purpose": metadata.get("purpose"),
        "acquired_at": metadata.get("acquired_at"),
        "schema": metadata.get("schema"),
        "argv": metadata.get("argv"),
        "token_fingerprint": identity.get("token_fingerprint"),
        "metadata_readable": observed["metadata"] is not None,
    }
    if observed["metadata"] is None and identity.get("file_sha256"):
        snapshot["lock_file_sha256"] = identity["file_sha256"]
    return snapshot


def _restore_quarantine(quarantine, path):
    """Put a quarantined lock back. Never overwrites a lock that reappeared."""
    if quarantine is None:
        return False, "no quarantined file"
    return _restore_noclobber(quarantine, path)


def _quarantine_lock(path, observed, event_id):
    """Atomic rename, then prove it is still the lock the operator saw."""
    quarantine = path.with_name("%s.recovery-%s" % (path.name, event_id))
    try:
        os.rename(path, quarantine)
    except FileNotFoundError:
        return None, "gone", "the lock disappeared before it could be removed"
    except OSError as error:
        return None, "failed", "the lock could not be renamed for removal: %s" % error
    current = _read_metadata_quick(quarantine)
    if observed["metadata"] is None:
        try:
            same = (hashlib.sha256(quarantine.read_bytes()).hexdigest()
                    == observed["identity"].get("file_sha256"))
        except OSError:
            same = False
    elif current is None:
        same = False
    else:
        same = (current.get("token") == observed["metadata"].get("token")
                and current.get("pid") == observed["metadata"].get("pid")
                and current.get("process_created") == observed["metadata"].get("process_created"))
    if not same:
        restored, restore_error = _restore_quarantine(quarantine, path)
        if restored:
            return None, "raced", "the lock changed between inspection and removal; it was restored"
        return quarantine, "replaced", (
            "the lock changed between inspection and removal and could not be restored (%s); "
            "its content is at %s" % (restore_error, quarantine))
    return quarantine, "quarantine", None


def force_unlock(output_dir, *, reason, confirm, acknowledge_owner_state,
                 override_active=False, operator=None, audit_dir=None, note=None):
    """Audited operator recovery for a lock, including a live or unverifiable one.

    This is not a flag on `acquire` on purpose. `confirm` is the identity digest
    the inspection printed for *this* lock and `acknowledge_owner_state` is what
    that inspection reported about the owner, so a recovery cannot be aimed at a
    lock nobody looked at. A live or unreadable owner additionally needs
    `override_active`. The audit record is written before the lock is touched and
    finalized with the outcome; if it cannot be written the lock is put back.
    Nothing here proves who the operator is, and the record says so.
    """
    root = Path(output_dir)
    if not _is_local_path(root):
        raise RunLockUnavailable("refusing to recover a lock on a network path (%s)" % root)
    if not root.is_dir():
        raise RunLockUnavailable("the output directory does not exist: %s" % root)
    reason = (reason or "").strip()
    if len(reason) < RECOVERY_MIN_REASON:
        raise RunLockUnauthorized(
            "an operator recovery needs a reason of at least %d characters, so the audit "
            "record can say why the lock was removed" % RECOVERY_MIN_REASON)
    observed = _observe(root)
    path = Path(observed["path"])
    if not observed["exists"]:
        return {"removed": False, "outcome": "no_lock", "path": str(path),
                "owner_state": "none", "audit": None, "failure": None}
    identity = observed["identity"]
    if identity.get("kind") == "unreadable":
        # Content that cannot be read cannot be re-checked after quarantine, so
        # displacing it could delete something nobody verified. Fail closed and
        # name the cause; the operator can fix the permissions instead.
        raise RunLockUnavailable(
            "the lock at %s exists but its content cannot be read (%s), so what "
            "would be removed cannot be verified. Nothing was changed; inspect "
            "the file's permissions before deciding how to clear it."
            % (path, observed.get("detail") or "unreadable"))
    if str(confirm or "") != identity["confirmation"]:
        raise RunLockUnauthorized(
            "the confirmation does not describe the lock in %s; inspect it again and pass "
            "the confirmation that is printed now (this lock: %s)"
            % (root.resolve(), identity["confirmation"]))
    if str(acknowledge_owner_state or "") != observed["owner_state"]:
        raise RunLockUnauthorized(
            "the acknowledged owner state (%r) is not what the lock reports (%s); inspect "
            "the lock and acknowledge the state it actually shows"
            % (acknowledge_owner_state, observed["owner_state"]))
    if observed["owner_state"] in ("alive", "unknown") and not override_active:
        metadata = observed["metadata"] or {}
        raise RunLockUnauthorized(
            "refusing to remove %s: its owner is %s (pid %s, run %s). Pass override_active "
            "only after confirming that run is not writing."
            % (path,
               "still running" if observed["owner_state"] == "alive" else "unverifiable",
               metadata.get("pid"), metadata.get("run_id")))
    store = _audit_store(audit_dir)
    event_id = uuid.uuid4().hex
    event = {
        "schema": AUDIT_SCHEMA,
        "event_id": event_id,
        "timestamp": _iso(time.time()),
        "host": socket.gethostname(),
        "platform": sys.platform,
        "operator": _operator_identity(operator),
        "recovery_process": {"pid": os.getpid(), "argv": list(sys.argv)[:16]},
        "target_output_dir": str(root.resolve()),
        "lock_path": str(path),
        "lock_identity": identity,
        "previous_owner": _owner_snapshot(observed),
        "owner_state": observed["owner_state"],
        "recovery_reason": reason,
        "note": note,
        "override_active": bool(override_active),
        "authorization": {
            "method": "explicit-operator-recovery",
            "confirmation": "matched the inspected lock identity",
            "acknowledged_owner_state": acknowledge_owner_state,
            "identity_verified": False,
            "note": "a local operator decision; nothing here proves who ran it",
        },
        "predecessor": _predecessor(store),
    }
    intent = _write_audit(store, event, "intent")
    quarantine, outcome, failure = _quarantine_lock(path, observed, event_id)
    if outcome != "quarantine":
        payload = {"outcome": outcome, "removed": False,
                   "quarantine": None if quarantine is None else str(quarantine),
                   "failure": failure}
        finalized = _finalize_audit(store, event, payload)
        return {"removed": False, "outcome": outcome, "path": str(path),
                "owner_state": observed["owner_state"],
                "audit": {"store": str(store), "event_id": event_id,
                          "intent": str(intent),
                          "result": None if finalized is None else str(finalized),
                          "finalized": finalized is not None},
                "failure": failure}
    try:
        final = _write_audit(store, event, "result",
                             {"outcome": "removed", "removed": True,
                              "quarantine": str(quarantine), "failure": None})
    except RunLockAuditUnavailable as error:
        # Auditing is mandatory: without a record the lock goes back.
        restored, restore_error = _restore_quarantine(quarantine, path)
        _finalize_audit(store, event, {
            "outcome": "restored_after_audit_failure" if restored else "quarantine_left",
            "removed": False,
            "quarantine": str(quarantine),
            "failure": str(error) + ("" if restored else "; restoring failed: %s" % restore_error),
        })
        raise RunLockAuditUnavailable(
            "the recovery of %s was not completed: its audit record could not be written "
            "(%s). The lock was %s."
            % (path, error,
               "restored" if restored
               else "left in quarantine at %s" % quarantine))
    try:
        quarantine.unlink()
        leftover = None
    except OSError as error:
        leftover = "the quarantined copy could not be deleted: %s" % error
    return {"removed": True, "outcome": "removed", "path": str(path),
            "owner_state": observed["owner_state"],
            "audit": {"store": str(store), "event_id": event_id, "intent": str(intent),
                      "result": str(final), "finalized": True},
            "failure": leftover}


def _event_id_from_name(name):
    """The event id in `recovery-<stamp>-<event_id>.<phase>.json`, else None.

    The verifier must not take a file name on trust: a record whose name and
    content disagree was renamed or copied, and a predecessor that is not a
    record name may point outside the store.
    """
    if not name.startswith(AUDIT_FILENAME_PREFIX) or not name.endswith(".json"):
        return None
    body = name[len(AUDIT_FILENAME_PREFIX):-len(".json")]
    if body.count(".") != 1:
        return None
    stem, phase = body.split(".")
    if phase not in ("intent", "result") or "-" not in stem:
        return None
    stamp, event_id = stem.split("-", 1)
    if len(stamp) != 16 or not stamp[:8].isdigit():
        return None
    if len(event_id) != 32 or any(char not in "0123456789abcdef" for char in event_id):
        return None
    return event_id


def verify_audit(audit_dir=None):
    """Structural check of the recovery records: completeness, not tamper-proofing.

    Each intent names the newest finalized record it followed and that record's
    digest, so a changed or missing predecessor is visible. Records are not
    signed: this proves the log hangs together, not who wrote it.
    """
    store = Path(audit_dir) if audit_dir else _default_audit_dir()
    report = {"store": str(store), "intents": 0, "results": 0, "events": [],
              "incomplete": [], "broken": [], "duplicates": [], "branches": [],
              "problems": []}
    if not store.is_dir():
        report["problems"].append("the audit store does not exist: %s" % store)
        report["ok"] = False
        report["complete"] = False
        return report
    intents = sorted(store.glob(AUDIT_FILENAME_PREFIX + "*.intent.json"))
    results = {path.name: path
               for path in store.glob(AUDIT_FILENAME_PREFIX + "*.result.json")}
    seen = {}
    anchored = {}
    for path in intents:
        try:
            record = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            report["broken"].append({"file": path.name, "detail": "unreadable: %s" % error})
            continue
        if not isinstance(record, dict):
            report["broken"].append({"file": path.name, "detail": "not a JSON object"})
            continue
        missing = [field for field in AUDIT_REQUIRED_FIELDS if field not in record]
        if missing:
            report["broken"].append({"file": path.name,
                                     "detail": "missing fields: %s" % ", ".join(missing)})
            continue
        if record.get("phase") != "intent":
            report["broken"].append({"file": path.name,
                                     "detail": "phase is %r, not 'intent'" % record.get("phase")})
            continue
        named_event = _event_id_from_name(path.name)
        if named_event is None or record.get("event_id") != named_event:
            report["broken"].append({
                "file": path.name,
                "detail": "the record's event id does not match its file name"})
            continue
        report["intents"] += 1
        event_id = record.get("event_id")
        if event_id in seen:
            report["duplicates"].append({"event_id": event_id,
                                         "files": [seen[event_id], path.name]})
        else:
            seen[event_id] = path.name
        report["events"].append({"event_id": event_id, "file": path.name,
                                 "owner_state": record.get("owner_state")})
        predecessor = record.get("predecessor")
        if isinstance(predecessor, dict) and predecessor.get("file"):
            anchor_name = predecessor["file"]
            if (Path(anchor_name).name != anchor_name
                    or not anchor_name.endswith(".result.json")
                    or _event_id_from_name(anchor_name) is None):
                report["broken"].append({
                    "file": path.name,
                    "detail": "the predecessor is not an audit result record: %r" % anchor_name})
            else:
                anchor = store / anchor_name
                try:
                    digest = hashlib.sha256(anchor.read_bytes()).hexdigest()
                except OSError:
                    digest = None
                if digest != predecessor.get("sha256"):
                    report["broken"].append({
                        "file": path.name,
                        "detail": "predecessor %s does not match its recorded digest"
                                  % anchor_name})
                anchored.setdefault(anchor_name, []).append(path.name)
        if path.name.replace(".intent.json", ".result.json") in results:
            report["results"] += 1
        else:
            report["incomplete"].append(path.name)
    # Result records are checked too: a damaged outcome must be visible, not
    # silently ignored because only the intents were read.
    result_events = {}
    for name in sorted(results):
        path = results[name]
        try:
            record = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            report["broken"].append({"file": name, "detail": "unreadable: %s" % error})
            continue
        if not isinstance(record, dict):
            report["broken"].append({"file": name, "detail": "not a JSON object"})
            continue
        missing = [field for field in AUDIT_REQUIRED_FIELDS if field not in record]
        if missing:
            report["broken"].append({"file": name,
                                     "detail": "missing fields: %s" % ", ".join(missing)})
            continue
        if record.get("phase") != "result":
            report["broken"].append({"file": name,
                                     "detail": "phase is %r, not 'result'" % record.get("phase")})
            continue
        named_event = _event_id_from_name(name)
        if named_event is None or record.get("event_id") != named_event:
            report["broken"].append({
                "file": name,
                "detail": "the record's event id does not match its file name"})
            continue
        event_id = record.get("event_id")
        if event_id not in seen:
            report["broken"].append({"file": name,
                                     "detail": "no intent record for this event"})
            continue
        if event_id in result_events:
            report["duplicates"].append({"event_id": event_id,
                                         "files": [result_events[event_id], name]})
        result_events[event_id] = name
        payload = record.get("result")
        if (not isinstance(payload, dict) or not isinstance(payload.get("removed"), bool)
                or not isinstance(payload.get("outcome"), str) or not payload.get("outcome")):
            report["broken"].append({"file": name, "detail": "the result payload is incomplete"})
        elif payload["removed"] and payload["outcome"] != "removed":
            report["broken"].append({
                "file": name,
                "detail": "the result claims a removal with outcome %r" % payload["outcome"]})
    for anchor, users in anchored.items():
        if len(users) > 1:
            report["branches"].append({"predecessor": anchor, "records": users})
    report["ok"] = not (report["broken"] or report["duplicates"])
    report["complete"] = not report["incomplete"]
    return report


def current_lease(output_dir):
    """Describe the lock for reporting; never raises for a missing directory.

    Redacted like the CLI: a reporting helper must not hand the owner's raw
    token to a caller that only needs the state and who holds it.
    """
    try:
        return _redacted(inspect(output_dir))
    except OSError as error:
        return {"state": "unavailable", "detail": str(error)}


def _redacted(report):
    """An inspection without the owner's token: the operator only needs a fingerprint."""
    redacted = dict(report)
    metadata = redacted.get("metadata")
    if isinstance(metadata, dict) and isinstance(metadata.get("token"), str):
        metadata = dict(metadata)
        metadata["token_fingerprint"] = hashlib.sha256(
            metadata.pop("token").encode("utf-8")).hexdigest()[:16]
        redacted["metadata"] = metadata
    return redacted


def _cli(argv=None):
    """Operator entry point: inspect, recover, verify-audit.

    Exit codes: 0 done, 2 refused (policy or identity), 3 the audit record could
    not be persisted, 4 the lock could not be removed for another reason.
    """
    import argparse

    parser = argparse.ArgumentParser(
        prog="nexora_runlock",
        description="Inspect and recover NEXORA run-directory locks.")
    sub = parser.add_subparsers(dest="command", required=True)

    inspect_parser = sub.add_parser("inspect", help="show the lock and its recovery values")
    inspect_parser.add_argument("output_dir")

    recover_parser = sub.add_parser("recover", help="audited removal of a lock")
    recover_parser.add_argument("output_dir")
    recover_parser.add_argument("--reason", required=True)
    recover_parser.add_argument("--confirm", required=True)
    recover_parser.add_argument("--acknowledge-state", required=True,
                                choices=["alive", "dead", "reused", "unknown"])
    recover_parser.add_argument("--override-active", action="store_true")
    recover_parser.add_argument("--operator")
    recover_parser.add_argument("--audit-dir")
    recover_parser.add_argument("--note")

    verify_parser = sub.add_parser("verify-audit", help="check the recovery records")
    verify_parser.add_argument("--audit-dir")

    args = parser.parse_args(argv)
    if args.command == "inspect":
        inspection = inspect(args.output_dir)
        print(json.dumps(_redacted(inspection), indent=1, sort_keys=True))
        # A path that is not a run directory cannot be reported as lock-free.
        return 4 if inspection.get("state") == "unavailable" else 0
    if args.command == "verify-audit":
        report = verify_audit(args.audit_dir)
        print(json.dumps(report, indent=1, sort_keys=True))
        return 0 if report["ok"] else 1
    try:
        result = force_unlock(
            args.output_dir, reason=args.reason, confirm=args.confirm,
            acknowledge_owner_state=args.acknowledge_state,
            override_active=args.override_active, operator=args.operator,
            audit_dir=args.audit_dir, note=args.note)
    except RunLockUnauthorized as error:
        print(json.dumps({"removed": False, "outcome": "refused", "detail": str(error)},
                         indent=1, sort_keys=True))
        return 2
    except RunLockAuditUnavailable as error:
        print(json.dumps({"removed": False, "outcome": "audit_unavailable",
                          "detail": str(error)}, indent=1, sort_keys=True))
        return 3
    except RunLockError as error:
        print(json.dumps({"removed": False, "outcome": "failed", "detail": str(error)},
                         indent=1, sort_keys=True))
        return 4
    print(json.dumps(result, indent=1, sort_keys=True))
    if result["removed"] or result["outcome"] == "no_lock":
        return 0
    return 4


if __name__ == "__main__":
    sys.exit(_cli())
