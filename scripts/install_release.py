#!/usr/bin/env python3
"""Install a built NEXORA release without force-killing the running app.

The lifecycle this file implements, in order:

1. verify the setup, the release binary and the installed path;
2. find every running ``nexora-game-studio.exe`` and resolve its executable
   path, so only the *installed* instance is ever in scope;
3. post ``WM_CLOSE`` to that instance's own top-level windows (the app's normal
   close request, which runs its normal shutdown and state persistence);
4. wait, bounded, for the process to exit; if it stays alive although its own
   windows are already gone, post ``WM_QUIT`` to its threads (a normal quit
   message for a message loop, still not a termination) and wait again;
5. wait, bounded, for the installed executable to become writable;
6. run the NSIS installer silently;
7. prove the installed binary is the new build (size, SHA-256, expected bundle
   marker, version resource) instead of trusting the installer's exit code.

There is deliberately no force path: no ``taskkill``, no ``TerminateProcess``,
no kill loop, no shutdown by partial image name. A development instance running
from another directory is reported and left alone. If the app will not close or
the executable stays locked, the install fails with the exact process state and
lock condition; nothing is replaced while the app still holds it.

``WM_QUIT`` is only sent to an instance that has already accepted the close
request and destroyed its visible windows, i.e. a message loop that should have
ended on its own. It is never sent while any UI is still on screen.

Usage (defaults discover the newest bundle, the installed path and the version)::

    python scripts/install_release.py
    python scripts/install_release.py --json
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Protocol

PROCESS_NAME = "nexora-game-studio.exe"
WM_CLOSE = 0x0010
#: tao keeps an internal top-level target window for its event loop. It has no
#: title and must never receive WM_CLOSE: closing it destroys the loop's wake
#: channel, after which the runtime can neither deliver `Exit` nor send any
#: message ("failed to send message to the webview") and the process keeps the
#: installed executable locked.
TAO_INTERNAL_WINDOW_CLASSES = frozenset({"Tao Thread Event Target"})
WM_QUIT = 0x0012
TH32CS_SNAPTHREAD = 0x00000004
GW_OWNER = 4
STILL_ACTIVE = 259
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
#: The bundler stamps its bundle type into a 3-byte marker in the executable.
#: The installed copy therefore differs from the release copy only here.
MARKER_RELEASE = b"UNK"
MARKER_INSTALLED = b"NSS"


@dataclass(frozen=True)
class Instance:
    """One running process whose image name matched, with its resolved path."""

    pid: int
    path: str


@dataclass
class Options:
    setup: Path
    installed: Path
    release: Path
    expect_version: str | None = None
    shutdown_timeout: float = 25.0
    quit_timeout: float = 10.0
    lock_timeout: float = 15.0
    poll_interval: float = 0.25
    #: Reinstall even when the installed build already matches the release.
    #: Without it, an up-to-date install is reported and nothing is touched.
    allow_reinstall: bool = False


@dataclass
class InstallReport:
    ok: bool = False
    reason: str = ""
    detail: str = ""
    closed: list[int] = field(default_factory=list)
    quit_requested: list[int] = field(default_factory=list)
    out_of_scope: list[str] = field(default_factory=list)
    before_sha: str | None = None
    after_sha: str | None = None
    release_sha: str | None = None
    installer_exit: int | None = None
    marker_bytes: int = 0
    binary_detail: str = ""
    version: str | None = None
    notes: list[str] = field(default_factory=list)

    def as_dict(self) -> dict[str, Any]:
        return {
            "ok": self.ok,
            "reason": self.reason,
            "detail": self.detail,
            "closed": self.closed,
            "quitRequested": self.quit_requested,
            "outOfScope": self.out_of_scope,
            "beforeSha256": self.before_sha,
            "afterSha256": self.after_sha,
            "releaseSha256": self.release_sha,
            "installerExit": self.installer_exit,
            "markerBytes": self.marker_bytes,
            "binaryDetail": self.binary_detail,
            "version": self.version,
            "notes": self.notes,
        }


class System(Protocol):
    """Everything the lifecycle needs from the machine, injectable for tests."""

    def exists(self, path: Path) -> bool: ...

    def file_size(self, path: Path) -> int: ...

    def sha256(self, path: Path) -> str: ...

    def read_bytes(self, path: Path) -> bytes: ...

    def list_instances(self, process_name: str) -> list[Instance]: ...

    def request_close(self, pid: int) -> int: ...

    def request_quit(self, pid: int) -> int: ...

    def visible_windows(self, pid: int) -> int: ...

    def is_running(self, pid: int) -> bool: ...

    def is_writable(self, path: Path) -> bool: ...

    def run_installer(self, setup: Path) -> int: ...

    def read_product_version(self, path: Path) -> str | None: ...

    def sleep(self, seconds: float) -> None: ...


def is_app_window(*, visible: bool, owned: bool, class_name: str, title: str) -> bool:
    """True only for a window the user could close themselves.

    The app's own UI windows are visible, unowned and titled. Everything else
    in the process belongs to the runtime or to input/IME plumbing, and a
    close request to it would tear down infrastructure instead of the app.
    """
    if not visible or owned:
        return False
    if class_name in TAO_INTERNAL_WINDOW_CLASSES:
        return False
    return bool(title.strip())


def normalize_path(path: str | Path) -> str:
    """Case-insensitive, separator-normalised form used for identity checks."""
    return os.path.normcase(os.path.normpath(str(path)))


def same_path(left: str | Path, right: str | Path) -> bool:
    return normalize_path(left) == normalize_path(right)


def compare_binaries(release: bytes, installed: bytes) -> tuple[bool, int, str]:
    """Compare the release and installed executables.

    Identical, or differing only inside the bundler's ``UNK`` → ``NSS`` marker,
    is the expected outcome. Any other difference means the installed file is
    not the build that was asked for.
    """
    if len(release) != len(installed):
        return False, 0, f"size differs: release {len(release)} bytes, installed {len(installed)} bytes"
    differing = [index for index, (left, right) in enumerate(zip(release, installed)) if left != right]
    if not differing:
        return True, 0, "identical"
    if len(differing) > len(MARKER_RELEASE) * 2:
        return False, len(differing), f"{len(differing)} bytes differ, more than the bundle marker"
    covered = set()
    for index in differing:
        window = None
        for start in (index - 2, index - 1, index):
            if start < 0:
                continue
            if release[start : start + 3] == MARKER_RELEASE and installed[start : start + 3] == MARKER_INSTALLED:
                window = start
                break
        if window is None:
            return False, len(differing), f"unexpected difference at byte {index}"
        covered.update(range(window, window + 3))
    if not set(differing) <= covered:
        return False, len(differing), "difference outside the bundle marker"
    return True, len(differing), f"{len(differing)} byte(s) differ, bundle marker UNK->NSS only"


def _wait_for_exit(
    system: System,
    pids: list[int],
    budget: float,
    poll_interval: float,
    clock: Any,
) -> list[int]:
    """Poll until every pid exited or the budget ran out; return the survivors."""
    deadline = clock() + budget
    max_polls = max(1, math.ceil(budget / max(poll_interval, 0.01)) + 1)
    polls = 0
    while True:
        survivors = [pid for pid in pids if system.is_running(pid)]
        if not survivors or polls >= max_polls or clock() >= deadline:
            return survivors
        polls += 1
        system.sleep(poll_interval)


def _fail(report: InstallReport, code: str, detail: str) -> InstallReport:
    report.ok = False
    report.reason = code
    report.detail = detail
    return report


def install(
    options: Options,
    system: System,
    clock: Any = time.monotonic,
) -> InstallReport:
    """Run the whole lifecycle. Returns a report; never terminates a process."""
    report = InstallReport()

    if not system.exists(options.setup):
        return _fail(report, "setup_missing", f"installer not found: {options.setup}")
    if not system.exists(options.release):
        return _fail(report, "release_missing", f"release binary not found: {options.release}")

    report.release_sha = system.sha256(options.release)
    release_bytes = system.read_bytes(options.release)
    installed_exists = system.exists(options.installed)
    already_current = False
    if installed_exists:
        report.before_sha = system.sha256(options.installed)
        # Compare the bytes, not the hashes: the installed copy legitimately
        # differs from the release by the bundler's 3-byte marker.
        already_current, _, _ = compare_binaries(release_bytes, system.read_bytes(options.installed))
        if already_current and not options.allow_reinstall:
            return _fail(
                report,
                "up_to_date",
                "the installed executable already matches the release build; "
                "pass --reinstall to reinstall it",
            )

    instances = system.list_instances(PROCESS_NAME)
    unreadable = [instance for instance in instances if not instance.path]
    if unreadable:
        return _fail(
            report,
            "identity_ambiguous",
            "cannot establish the executable path of running process(es) "
            + ", ".join(str(instance.pid) for instance in unreadable)
            + "; stopping rather than guessing",
        )

    in_scope = [instance for instance in instances if same_path(instance.path, options.installed)]
    report.out_of_scope = [
        f"pid {instance.pid} {instance.path}"
        for instance in instances
        if instance not in in_scope
    ]

    # Ask the installed app to close through its own windows: the same request
    # the user's close button makes, so its normal shutdown path runs.
    for instance in in_scope:
        posted = system.request_close(instance.pid)
        if posted <= 0:
            return _fail(
                report,
                "no_window",
                f"pid {instance.pid} ({instance.path}) has no top-level window to close",
            )
        report.closed.append(instance.pid)

    if in_scope:
        pids = [instance.pid for instance in in_scope]
        still_running = _wait_for_exit(
            system, pids, options.shutdown_timeout, options.poll_interval, clock
        )
        quit_asked = ""
        if still_running:
            # The app accepted the close request and its windows are gone, but
            # the process never ended (tao/WRY can stall between ExitRequested
            # and Exit). Ask the remaining message loops to quit: WM_QUIT is a
            # normal message, not a termination, and it is only sent to an
            # instance that no longer shows any window.
            for pid in still_running:
                if system.visible_windows(pid) > 0:
                    continue
                if system.request_quit(pid) > 0:
                    report.quit_requested.append(pid)
            if report.quit_requested:
                quit_asked = f" and a {options.quit_timeout:.0f}s quit request"
                still_running = _wait_for_exit(
                    system, pids, options.quit_timeout, options.poll_interval, clock
                )
        if still_running:
            lock = "locked" if not system.is_writable(options.installed) else "unlocked"
            states = ", ".join(
                f"pid {pid} with {system.visible_windows(pid)} visible window(s)"
                for pid in still_running
            )
            return _fail(
                report,
                "shutdown_timeout",
                f"pid(s) {', '.join(str(pid) for pid in still_running)} still running after "
                f"{options.shutdown_timeout:.0f}s{quit_asked}; {states}; executable {lock}; "
                "not replacing it",
            )

    # The process is gone, but Windows can release the image lock a moment later.
    if installed_exists:
        deadline = clock() + options.lock_timeout
        max_polls = max(1, math.ceil(options.lock_timeout / max(options.poll_interval, 0.01)) + 1)
        polls = 0
        while not system.is_writable(options.installed):
            if polls >= max_polls or clock() >= deadline:
                return _fail(
                    report,
                    "lock_timeout",
                    f"the installed executable is still locked after {options.lock_timeout:.0f}s: "
                    f"{options.installed}",
                )
            polls += 1
            system.sleep(options.poll_interval)

    try:
        report.installer_exit = system.run_installer(options.setup)
    except (OSError, subprocess.SubprocessError) as error:
        return _fail(report, "installer_failed", f"could not run the installer: {error}")
    if report.installer_exit != 0:
        return _fail(report, "installer_failed", f"NSIS installer exited {report.installer_exit}")

    if not system.exists(options.installed):
        return _fail(report, "binary_missing", f"installer finished but {options.installed} is missing")

    report.after_sha = system.sha256(options.installed)
    # An unchanged binary is only acceptable when the installed build was
    # already this release before the installer ran (an explicit reinstall).
    # Otherwise the installer left the old build in place.
    if report.before_sha is not None and report.after_sha == report.before_sha and not already_current:
        return _fail(
            report,
            "binary_unchanged",
            "installer exited 0 but the installed executable still has its previous hash "
            f"({report.after_sha}); the old build was not replaced",
        )

    identical, marker_bytes, detail = compare_binaries(
        release_bytes,
        system.read_bytes(options.installed),
    )
    report.marker_bytes = marker_bytes
    report.binary_detail = detail
    if not identical:
        return _fail(
            report,
            "binary_mismatch",
            f"installed executable is not the release build: {detail}",
        )

    if options.expect_version:
        version = system.read_product_version(options.installed)
        report.version = version
        if version is None:
            report.notes.append("no version resource available; the hash comparison stands")
        elif not version.startswith(options.expect_version):
            return _fail(
                report,
                "version_mismatch",
                f"installed version {version} does not match expected {options.expect_version}",
            )

    report.ok = True
    report.reason = "reinstalled" if already_current else "installed"
    report.detail = (
        "installed executable re-verified against the release build"
        if already_current
        else "installed executable verified against the release build"
    )
    return report


# ---------------------------------------------------------------------------
# Windows implementation
# ---------------------------------------------------------------------------


class WindowsSystem:
    """Real machine access. All process calls are query/close-request only."""

    def exists(self, path: Path) -> bool:
        return Path(path).exists()

    def file_size(self, path: Path) -> int:
        return Path(path).stat().st_size

    def sha256(self, path: Path) -> str:
        digest = hashlib.sha256()
        with open(path, "rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
        return digest.hexdigest()

    def read_bytes(self, path: Path) -> bytes:
        return Path(path).read_bytes()

    def list_instances(self, process_name: str) -> list[Instance]:
        import ctypes
        from ctypes import wintypes

        class PROCESSENTRY32W(ctypes.Structure):
            _fields_ = [
                ("dwSize", wintypes.DWORD),
                ("cntUsage", wintypes.DWORD),
                ("th32ProcessID", wintypes.DWORD),
                ("th32DefaultHeapID", ctypes.POINTER(ctypes.c_ulong)),
                ("th32ModuleID", wintypes.DWORD),
                ("cntThreads", wintypes.DWORD),
                ("th32ParentProcessID", wintypes.DWORD),
                ("pcPriClassBase", ctypes.c_long),
                ("dwFlags", wintypes.DWORD),
                ("szExeFile", wintypes.WCHAR * 260),
            ]

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
        kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
        kernel32.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
        kernel32.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
        kernel32.OpenProcess.restype = wintypes.HANDLE
        kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel32.QueryFullProcessImageNameW.argtypes = [
            wintypes.HANDLE,
            wintypes.DWORD,
            wintypes.LPWSTR,
            ctypes.POINTER(wintypes.DWORD),
        ]
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]

        snapshot = kernel32.CreateToolhelp32Snapshot(0x00000002, 0)
        if snapshot == wintypes.HANDLE(-1).value:
            raise OSError(ctypes.get_last_error(), "CreateToolhelp32Snapshot failed")
        found: list[Instance] = []
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        try:
            more = kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
            while more:
                if str(entry.szExeFile).lower() == process_name.lower():
                    found.append(Instance(pid=int(entry.th32ProcessID), path=self._image_path(kernel32, int(entry.th32ProcessID))))
                entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
                more = kernel32.Process32NextW(snapshot, ctypes.byref(entry))
        finally:
            kernel32.CloseHandle(snapshot)
        return found

    @staticmethod
    def _image_path(kernel32: Any, pid: int) -> str:
        import ctypes
        from ctypes import wintypes

        handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            return ""
        try:
            size = wintypes.DWORD(32768)
            buffer = ctypes.create_unicode_buffer(size.value)
            if not kernel32.QueryFullProcessImageNameW(handle, 0, buffer, ctypes.byref(size)):
                return ""
            return buffer.value
        finally:
            kernel32.CloseHandle(handle)

    @staticmethod
    def _describe(user32: Any, hwnd: Any) -> tuple[str, str]:
        import ctypes
        from ctypes import wintypes

        user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
        user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        user32.GetClassNameW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        length = user32.GetWindowTextLengthW(hwnd)
        title = ctypes.create_unicode_buffer(length + 1)
        user32.GetWindowTextW(hwnd, title, length + 1)
        class_name = ctypes.create_unicode_buffer(256)
        user32.GetClassNameW(hwnd, class_name, 256)
        return class_name.value, title.value

    def request_close(self, pid: int) -> int:
        """Post WM_CLOSE to the app's own windows only.

        Runtime/internal windows of the same process are left alone; closing
        tao's event-loop target would break the runtime's exit channel.
        """
        import ctypes
        from ctypes import wintypes

        user32 = ctypes.WinDLL("user32", use_last_error=True)
        user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        user32.IsWindowVisible.argtypes = [wintypes.HWND]
        user32.GetWindow.argtypes = [wintypes.HWND, wintypes.UINT]
        user32.GetWindow.restype = wintypes.HWND
        user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]

        posted = 0
        callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

        def visit(hwnd: Any, _param: Any) -> bool:
            nonlocal posted
            owner = wintypes.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
            if owner.value != pid:
                return True
            class_name, title = self._describe(user32, hwnd)
            if not is_app_window(
                visible=bool(user32.IsWindowVisible(hwnd)),
                owned=bool(user32.GetWindow(hwnd, GW_OWNER)),
                class_name=class_name,
                title=title,
            ):
                return True
            if user32.PostMessageW(hwnd, WM_CLOSE, 0, 0):
                posted += 1
            return True

        user32.EnumWindows(callback_type(visit), 0)
        return posted

    def visible_windows(self, pid: int) -> int:
        """Count the app's own visible windows (same rule as request_close)."""
        import ctypes
        from ctypes import wintypes

        user32 = ctypes.WinDLL("user32", use_last_error=True)
        user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        user32.IsWindowVisible.argtypes = [wintypes.HWND]
        user32.GetWindow.argtypes = [wintypes.HWND, wintypes.UINT]
        user32.GetWindow.restype = wintypes.HWND

        found = 0
        callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

        def visit(hwnd: Any, _param: Any) -> bool:
            nonlocal found
            owner = wintypes.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
            if owner.value != pid:
                return True
            class_name, title = self._describe(user32, hwnd)
            if is_app_window(
                visible=bool(user32.IsWindowVisible(hwnd)),
                owned=bool(user32.GetWindow(hwnd, GW_OWNER)),
                class_name=class_name,
                title=title,
            ):
                found += 1
            return True

        user32.EnumWindows(callback_type(visit), 0)
        return found

    def request_quit(self, pid: int) -> int:
        """Post WM_QUIT to the pid's threads, so a message loop that is still
        running although its windows are gone ends itself. Returns how many
        threads accepted the message; nothing is terminated."""
        import ctypes
        from ctypes import wintypes

        class THREADENTRY32(ctypes.Structure):
            _fields_ = [
                ("dwSize", wintypes.DWORD),
                ("cntUsage", wintypes.DWORD),
                ("th32ThreadID", wintypes.DWORD),
                ("th32OwnerProcessID", wintypes.DWORD),
                ("tpBasePri", ctypes.c_long),
                ("tpDeltaPri", ctypes.c_long),
                ("dwFlags", wintypes.DWORD),
            ]

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        user32 = ctypes.WinDLL("user32", use_last_error=True)
        kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
        kernel32.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
        kernel32.Thread32First.argtypes = [wintypes.HANDLE, ctypes.POINTER(THREADENTRY32)]
        kernel32.Thread32Next.argtypes = [wintypes.HANDLE, ctypes.POINTER(THREADENTRY32)]
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        user32.PostThreadMessageW.argtypes = [
            wintypes.DWORD,
            wintypes.UINT,
            wintypes.WPARAM,
            wintypes.LPARAM,
        ]

        snapshot = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)
        if snapshot == wintypes.HANDLE(-1).value:
            return 0
        posted = 0
        entry = THREADENTRY32()
        entry.dwSize = ctypes.sizeof(THREADENTRY32)
        try:
            more = kernel32.Thread32First(snapshot, ctypes.byref(entry))
            while more:
                if entry.th32OwnerProcessID == pid and user32.PostThreadMessageW(
                    entry.th32ThreadID, WM_QUIT, 0, 0
                ):
                    posted += 1
                entry.dwSize = ctypes.sizeof(THREADENTRY32)
                more = kernel32.Thread32Next(snapshot, ctypes.byref(entry))
        finally:
            kernel32.CloseHandle(snapshot)
        return posted

    def is_running(self, pid: int) -> bool:
        import ctypes
        from ctypes import wintypes

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.OpenProcess.restype = wintypes.HANDLE
        kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]

        handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            return False
        try:
            code = wintypes.DWORD()
            if not kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                return False
            return code.value == STILL_ACTIVE
        finally:
            kernel32.CloseHandle(handle)

    def is_writable(self, path: Path) -> bool:
        try:
            with open(path, "r+b"):
                pass
            return True
        except OSError:
            return False

    def run_installer(self, setup: Path) -> int:
        completed = subprocess.run(
            [str(setup), "/S"],
            check=False,
            timeout=900,
        )
        return int(completed.returncode)

    def read_product_version(self, path: Path) -> str | None:
        import ctypes
        from ctypes import wintypes

        class VS_FIXEDFILEINFO(ctypes.Structure):
            _fields_ = [
                ("dwSignature", wintypes.DWORD),
                ("dwStrucVersion", wintypes.DWORD),
                ("dwFileVersionMS", wintypes.DWORD),
                ("dwFileVersionLS", wintypes.DWORD),
                ("dwProductVersionMS", wintypes.DWORD),
                ("dwProductVersionLS", wintypes.DWORD),
                ("dwFileFlagsMask", wintypes.DWORD),
                ("dwFileFlags", wintypes.DWORD),
                ("dwFileOS", wintypes.DWORD),
                ("dwFileType", wintypes.DWORD),
                ("dwFileSubtype", wintypes.DWORD),
                ("dwFileDateMS", wintypes.DWORD),
                ("dwFileDateLS", wintypes.DWORD),
            ]

        version = ctypes.WinDLL("version", use_last_error=True)
        version.GetFileVersionInfoSizeW.argtypes = [wintypes.LPCWSTR, ctypes.POINTER(wintypes.DWORD)]
        version.GetFileVersionInfoW.argtypes = [
            wintypes.LPCWSTR,
            wintypes.DWORD,
            wintypes.DWORD,
            ctypes.c_void_p,
        ]
        version.VerQueryValueW.argtypes = [
            ctypes.c_void_p,
            wintypes.LPCWSTR,
            ctypes.POINTER(ctypes.c_void_p),
            ctypes.POINTER(wintypes.UINT),
        ]

        size = version.GetFileVersionInfoSizeW(str(path), None)
        if not size:
            return None
        buffer = ctypes.create_string_buffer(size)
        if not version.GetFileVersionInfoW(str(path), 0, size, buffer):
            return None
        pointer = ctypes.c_void_p()
        length = wintypes.UINT()
        if not version.VerQueryValueW(buffer, "\\", ctypes.byref(pointer), ctypes.byref(length)):
            return None
        if not pointer.value or length.value < ctypes.sizeof(VS_FIXEDFILEINFO):
            return None
        fixed = ctypes.cast(pointer, ctypes.POINTER(VS_FIXEDFILEINFO)).contents
        if fixed.dwSignature != 0xFEEF04BD:
            return None
        high, low = fixed.dwProductVersionMS, fixed.dwProductVersionLS
        return f"{high >> 16}.{high & 0xFFFF}.{low >> 16}.{low & 0xFFFF}"

    def sleep(self, seconds: float) -> None:
        time.sleep(seconds)


# ---------------------------------------------------------------------------
# Defaults and CLI
# ---------------------------------------------------------------------------


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def newest_setup(root: Path | None = None) -> Path | None:
    root = root or repo_root()
    directory = root / "src-tauri" / "target" / "release" / "bundle" / "nsis"
    if not directory.is_dir():
        return None
    setups = sorted(directory.glob("*-setup.exe"), key=lambda item: item.stat().st_mtime, reverse=True)
    return setups[0] if setups else None


def release_binary(root: Path | None = None) -> Path:
    return (root or repo_root()) / "src-tauri" / "target" / "release" / PROCESS_NAME


def installed_binary() -> Path:
    location = registry_install_location()
    if location:
        candidate = Path(location) / PROCESS_NAME
        if candidate.exists():
            return candidate
    return Path(os.environ.get("LOCALAPPDATA", "")) / "Programs" / "Nexora Game Studio" / PROCESS_NAME


def registry_install_location() -> str | None:
    try:
        import winreg
    except ImportError:
        return None
    for hive in (winreg.HKEY_CURRENT_USER, winreg.HKEY_LOCAL_MACHINE):
        for view in (winreg.KEY_WOW64_64KEY, winreg.KEY_WOW64_32KEY):
            try:
                with winreg.OpenKey(
                    hive,
                    r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
                    0,
                    winreg.KEY_READ | view,
                ) as root:
                    for index in range(winreg.QueryInfoKey(root)[0]):
                        try:
                            with winreg.OpenKey(root, winreg.EnumKey(root, index)) as entry:
                                try:
                                    display = str(winreg.QueryValueEx(entry, "DisplayName")[0])
                                except OSError:
                                    continue
                                if "nexora" not in display.lower():
                                    continue
                                try:
                                    location = str(winreg.QueryValueEx(entry, "InstallLocation")[0])
                                except OSError:
                                    continue
                                if location.strip():
                                    return location.strip().strip('"')
                        except OSError:
                            continue
            except OSError:
                continue
    return None


def project_version(root: Path | None = None) -> str | None:
    configuration = (root or repo_root()) / "src-tauri" / "tauri.conf.json"
    try:
        return str(json.loads(configuration.read_text(encoding="utf-8")).get("version") or "") or None
    except (OSError, ValueError):
        return None


def parse_arguments(argv: list[str] | None = None) -> Options:
    parser = argparse.ArgumentParser(description="Install a built NEXORA release, closing the app gracefully first.")
    parser.add_argument("--setup", type=Path, default=None, help="NSIS setup executable (default: newest bundle)")
    parser.add_argument("--installed", type=Path, default=None, help="installed executable path")
    parser.add_argument("--release", type=Path, default=None, help="built release executable")
    parser.add_argument("--expect-version", default=None, help="expected product version (default: tauri.conf.json)")
    parser.add_argument("--shutdown-timeout", type=float, default=25.0)
    parser.add_argument(
        "--quit-timeout",
        type=float,
        default=10.0,
        help="how long to wait after a WM_QUIT request to a windowless instance",
    )
    parser.add_argument("--lock-timeout", type=float, default=15.0)
    parser.add_argument("--poll-interval", type=float, default=0.25)
    parser.add_argument(
        "--reinstall",
        action="store_true",
        help="reinstall even when the installed build already matches the release",
    )
    parser.add_argument("--json", action="store_true", help="print the machine-readable report")
    arguments = parser.parse_args(argv)

    setup = arguments.setup or newest_setup()
    if setup is None:
        parser.error("no NSIS setup executable found; build one or pass --setup")
    return Options(
        setup=Path(setup),
        installed=Path(arguments.installed) if arguments.installed else installed_binary(),
        release=Path(arguments.release) if arguments.release else release_binary(),
        expect_version=arguments.expect_version
        if arguments.expect_version is not None
        else project_version(),
        shutdown_timeout=arguments.shutdown_timeout,
        quit_timeout=arguments.quit_timeout,
        lock_timeout=arguments.lock_timeout,
        poll_interval=arguments.poll_interval,
        allow_reinstall=arguments.reinstall,
    )


def describe(report: InstallReport, options: Options) -> str:
    lines = [
        f"setup:     {options.setup}",
        f"installed: {options.installed}",
        f"release:   {options.release}",
    ]
    if report.closed:
        lines.append(f"closed:    pid(s) {', '.join(str(pid) for pid in report.closed)}")
    if report.quit_requested:
        lines.append(f"quit:      pid(s) {', '.join(str(pid) for pid in report.quit_requested)}")
    if report.out_of_scope:
        lines.append(f"left alone: {', '.join(report.out_of_scope)}")
    if report.installer_exit is not None:
        lines.append(f"installer: exit {report.installer_exit}")
    if report.before_sha:
        lines.append(f"before:    {report.before_sha}")
    if report.after_sha:
        lines.append(f"after:     {report.after_sha}")
    if report.release_sha:
        lines.append(f"release:   {report.release_sha}")
    if report.binary_detail:
        lines.append(f"binary:    {report.binary_detail}")
    if report.version:
        lines.append(f"version:   {report.version}")
    for note in report.notes:
        lines.append(f"note:      {note}")
    status = "INSTALLED AND VERIFIED" if report.ok else f"FAILED ({report.reason})"
    lines.append(f"result:    {status} — {report.detail}")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    options = parse_arguments(argv)
    report = install(options, WindowsSystem())
    if "--json" in (argv if argv is not None else sys.argv[1:]):
        print(json.dumps(report.as_dict(), indent=2))
    else:
        print(describe(report, options))
    return 0 if report.ok else 1


if __name__ == "__main__":
    sys.exit(main())
