#!/usr/bin/env python3
"""Lifecycle tests for scripts/install_release.py.

Everything is mocked: no real process is enumerated, closed or killed, and no
real installer runs. Run with ``python scripts/install_release_test.py``.
"""

from __future__ import annotations

import ast
import hashlib
import importlib.util
import sys
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).with_name("install_release.py")
SPEC = importlib.util.spec_from_file_location("install_release", MODULE_PATH)
module = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
sys.modules["install_release"] = module
SPEC.loader.exec_module(module)

INSTALLED = "C:/Users/Test/AppData/Local/Programs/Nexora Game Studio/nexora-game-studio.exe"
RELEASE = "C:/repo/src-tauri/target/release/nexora-game-studio.exe"
SETUP = "C:/repo/src-tauri/target/release/bundle/nsis/setup.exe"
DEV = "C:/dev/worktrees/other/src-tauri/target/release/nexora-game-studio.exe"


class FakeSystem:
    """Deterministic stand-in for the machine, including a virtual clock."""

    def __init__(self) -> None:
        self.files: dict[str, bytes] = {
            module.normalize_path(SETUP): b"setup",
            module.normalize_path(RELEASE): b"new-build",
        }
        self.versions: dict[str, str | None] = {module.normalize_path(INSTALLED): "0.2.13.0"}
        self.instances: list[module.Instance] = []
        self.windows: dict[int, int] = {}
        self.running: set[int] = set()
        self.writable = True
        self.unwritable_checks = 0
        self.installer_exit = 0
        self.installer_writes: dict[str, bytes] | None = None
        self.clock = 0.0
        self.calls: list[str] = []
        self.closed: list[int] = []
        self.quit_requests: list[int] = []
        self.close_posts: dict[int, int] = {}

    # -- files -------------------------------------------------------------
    def exists(self, path: Path) -> bool:
        self.calls.append("exists")
        return module.normalize_path(path) in self.files

    def file_size(self, path: Path) -> int:
        self.calls.append("file_size")
        return len(self.files[module.normalize_path(path)])

    def sha256(self, path: Path) -> str:
        self.calls.append("sha256")
        return hashlib.sha256(self.files[module.normalize_path(path)]).hexdigest()

    def read_bytes(self, path: Path) -> bytes:
        self.calls.append("read_bytes")
        return self.files[module.normalize_path(path)]

    # -- processes ---------------------------------------------------------
    def list_instances(self, process_name: str) -> list[module.Instance]:
        self.calls.append("list_instances")
        return list(self.instances)

    def request_close(self, pid: int) -> int:
        self.calls.append("request_close")
        self.closed.append(pid)
        return self.close_posts.get(pid, 1)

    def visible_windows(self, pid: int) -> int:
        self.calls.append("visible_windows")
        return self.windows.get(pid, 1)

    def request_quit(self, pid: int) -> int:
        self.calls.append("request_quit")
        self.quit_requests.append(pid)
        return 1

    def is_running(self, pid: int) -> bool:
        self.calls.append("is_running")
        return pid in self.running

    def is_writable(self, path: Path) -> bool:
        self.calls.append("is_writable")
        if self.unwritable_checks > 0:
            self.unwritable_checks -= 1
            return False
        return self.writable

    def run_installer(self, setup: Path) -> int:
        self.calls.append("run_installer")
        if self.installer_exit == 0 and self.installer_writes:
            for path, content in self.installer_writes.items():
                self.files[module.normalize_path(path)] = content
        return self.installer_exit

    def read_product_version(self, path: Path) -> str | None:
        self.calls.append("read_product_version")
        return self.versions.get(module.normalize_path(path))

    def sleep(self, seconds: float) -> None:
        self.calls.append("sleep")
        self.clock += seconds


def options(**overrides) -> module.Options:
    values = dict(
        setup=Path(SETUP),
        installed=Path(INSTALLED),
        release=Path(RELEASE),
        expect_version="0.2.13",
        shutdown_timeout=5.0,
        lock_timeout=5.0,
        poll_interval=0.25,
    )
    values.update(overrides)
    return module.Options(**values)


def installed_system(content: bytes = b"old-build") -> FakeSystem:
    system = FakeSystem()
    system.files[module.normalize_path(INSTALLED)] = content
    return system


class WindowSelectionTests(unittest.TestCase):
    """Only the app's own UI windows may ever receive WM_CLOSE."""

    @staticmethod
    def closable(class_name: str = "Tauri Window", title: str = "Nexora Game Studio", visible: bool = True, owned: bool = False) -> bool:
        return module.is_app_window(
            visible=visible, owned=owned, class_name=class_name, title=title
        )

    def test_application_window_is_closable(self) -> None:
        self.assertTrue(self.closable())

    def test_tao_event_loop_target_is_never_closed(self) -> None:
        # Closing tao's target destroys the event loop's wake channel: the
        # runtime then never delivers Exit and the exe stays locked.
        self.assertIn("Tao Thread Event Target", module.TAO_INTERNAL_WINDOW_CLASSES)
        self.assertFalse(self.closable(class_name="Tao Thread Event Target", title=""))
        self.assertFalse(
            self.closable(class_name="Tao Thread Event Target", title="somehow titled")
        )

    def test_untitled_windows_are_never_closed(self) -> None:
        self.assertFalse(self.closable(title=""))
        self.assertFalse(self.closable(title="   "))

    def test_owned_windows_are_never_closed(self) -> None:
        self.assertFalse(self.closable(owned=True))

    def test_invisible_windows_are_never_closed(self) -> None:
        self.assertFalse(self.closable(visible=False))


class LifecycleTests(unittest.TestCase):
    def run_install(self, system: FakeSystem, configured: module.Options | None = None):
        return module.install(configured or options(), system, clock=lambda: system.clock)

    # -- happy paths -------------------------------------------------------
    def test_no_application_running_installs_and_verifies(self) -> None:
        system = installed_system()
        system.installer_writes = {INSTALLED: b"new-build"}
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(report.installer_exit, 0)
        self.assertNotIn("request_close", system.calls)
        self.assertEqual(report.before_sha, hashlib.sha256(b"old-build").hexdigest())
        self.assertEqual(report.after_sha, hashlib.sha256(b"new-build").hexdigest())
        self.assertEqual(report.release_sha, report.after_sha)

    def test_installed_instance_is_identified_and_closed_gracefully(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(4321, INSTALLED)]
        system.running = {4321}
        system.installer_writes = {INSTALLED: b"new-build"}

        def close(pid: int) -> int:
            system.running.discard(pid)
            system.calls.append("request_close")
            return 1

        system.request_close = close  # type: ignore[assignment]
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(report.closed, [4321])
        self.assertIn("request_close", system.calls)
        self.assertIn("is_running", system.calls)

    def test_close_request_is_posted_before_the_installer_runs(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(7, INSTALLED)]
        system.running = {7}
        system.installer_writes = {INSTALLED: b"new-build"}

        def close(pid: int) -> int:
            system.running.discard(pid)
            system.calls.append("request_close")
            return 1

        system.request_close = close  # type: ignore[assignment]
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(report.closed, [7])
        self.assertLess(system.calls.index("request_close"), system.calls.index("run_installer"))
        self.assertNotIn("terminate", system.calls)

    def test_fresh_install_without_an_existing_binary(self) -> None:
        system = FakeSystem()
        system.installer_writes = {INSTALLED: b"new-build"}
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertIsNone(report.before_sha)
        self.assertEqual(report.after_sha, report.release_sha)

    # -- identity safety ---------------------------------------------------
    def test_development_instance_is_left_alone(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(99, DEV)]
        system.installer_writes = {INSTALLED: b"new-build"}
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(report.closed, [])
        self.assertEqual(len(report.out_of_scope), 1)
        self.assertIn("pid 99", report.out_of_scope[0])
        self.assertNotIn("request_close", system.calls)

    def test_wrong_executable_path_is_never_closed(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(11, "C:/elsewhere/nexora-game-studio.exe")]
        system.running = {11}
        system.installer_writes = {INSTALLED: b"new-build"}
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(system.closed, [])
        self.assertEqual(report.out_of_scope, ["pid 11 C:/elsewhere/nexora-game-studio.exe"])

    def test_multiple_installed_instances_are_all_closed(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(21, INSTALLED), module.Instance(22, INSTALLED)]
        system.running = {21, 22}
        system.installer_writes = {INSTALLED: b"new-build"}

        def close(pid: int) -> int:
            system.running.discard(pid)
            return 1

        system.request_close = close  # type: ignore[assignment]
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(sorted(report.closed), [21, 22])
        self.assertEqual(system.running, set())

    def test_ambiguous_identity_stops_without_installing(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(31, "")]
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "identity_ambiguous")
        self.assertNotIn("run_installer", system.calls)
        self.assertNotIn("request_close", system.calls)

    def test_no_window_to_close_is_a_failure(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(41, INSTALLED)]
        system.running = {41}
        system.close_posts = {41: 0}
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "no_window")
        self.assertNotIn("run_installer", system.calls)

    # -- shutdown and locks -------------------------------------------------
    def test_shutdown_timeout_fails_and_never_replaces_the_binary(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(51, INSTALLED)]
        system.running = {51}
        system.writable = False
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "shutdown_timeout")
        self.assertIn("51", report.detail)
        self.assertIn("locked", report.detail)
        self.assertNotIn("run_installer", system.calls)
        # Bounded: five seconds at 250 ms is at most 21 polls, never a loop.
        self.assertLessEqual(system.calls.count("sleep"), 21)
        self.assertNotIn("terminate", system.calls)

    def test_windowless_stalled_app_is_asked_to_quit_and_then_installed(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(64, INSTALLED)]
        system.running = {64}
        system.windows = {64: 0}
        system.installer_writes = {INSTALLED: b"new-build"}

        def quit_request(pid: int) -> int:
            system.running.discard(pid)
            return 2

        system.request_quit = quit_request  # type: ignore[assignment]
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(report.quit_requested, [64])
        self.assertEqual(report.installer_exit, 0)
        self.assertEqual(report.after_sha, report.release_sha)

    def test_app_that_still_shows_a_window_is_never_asked_to_quit(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(65, INSTALLED)]
        system.running = {65}
        system.windows = {65: 1}
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "shutdown_timeout")
        self.assertEqual(system.quit_requests, [])
        self.assertNotIn("run_installer", system.calls)

    def test_quit_request_that_does_not_end_the_process_still_fails(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(66, INSTALLED)]
        system.running = {66}
        system.windows = {66: 0}
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "shutdown_timeout")
        self.assertEqual(system.quit_requests, [66])
        self.assertIn("not replacing it", report.detail)
        self.assertNotIn("run_installer", system.calls)

    def test_quit_request_is_only_sent_after_the_close_budget(self) -> None:
        system = installed_system()
        system.instances = [module.Instance(67, INSTALLED)]
        system.running = {67}
        system.windows = {67: 0}

        def close(pid: int) -> int:
            system.running.discard(pid)
            return 1

        system.request_close = close  # type: ignore[assignment]
        system.installer_writes = {INSTALLED: b"new-build"}
        self.run_install(system)
        self.assertEqual(system.quit_requests, [])

    def test_lock_timeout_fails_without_installing(self) -> None:
        system = installed_system()
        system.writable = False
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "lock_timeout")
        self.assertNotIn("run_installer", system.calls)
        self.assertLessEqual(system.calls.count("sleep"), 21)

    def test_lock_clears_after_bounded_retries_and_the_install_proceeds(self) -> None:
        system = installed_system()
        system.unwritable_checks = 3
        system.installer_writes = {INSTALLED: b"new-build"}
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertGreaterEqual(system.calls.count("is_writable"), 4)
        self.assertLessEqual(system.calls.count("sleep"), 4)

    # -- installer verification --------------------------------------------
    def test_installer_exit_code_failure_is_reported(self) -> None:
        system = installed_system()
        system.installer_exit = 2
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "installer_failed")
        self.assertIn("exited 2", report.detail)

    def test_installer_success_with_an_unchanged_binary_is_a_failure(self) -> None:
        system = installed_system()
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "binary_unchanged")
        self.assertEqual(report.installer_exit, 0)
        self.assertIn("previous hash", report.detail)

    def test_installer_success_with_a_missing_binary_is_a_failure(self) -> None:
        system = installed_system()
        system.installer_writes = {}
        original = system.run_installer

        def remove_installer(path: Path) -> int:
            system.files.pop(module.normalize_path(INSTALLED), None)
            return original(path)

        system.run_installer = remove_installer  # type: ignore[assignment]
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "binary_missing")

    def test_installer_success_with_a_wrong_binary_is_a_failure(self) -> None:
        system = installed_system()
        system.installer_writes = {INSTALLED: b"some-other-build"}
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "binary_mismatch")
        self.assertIn("size differs", report.detail)

    def test_bundle_marker_difference_is_accepted(self) -> None:
        system = FakeSystem()
        system.files[module.normalize_path(RELEASE)] = b"headerUNKtail"
        system.files[module.normalize_path(INSTALLED)] = b"headerXXXtail"
        system.installer_writes = {INSTALLED: b"headerNSStail"}
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(report.marker_bytes, 3)
        self.assertIn("bundle marker", report.binary_detail)

    def test_unexpected_binary_difference_is_a_failure(self) -> None:
        system = FakeSystem()
        system.files[module.normalize_path(RELEASE)] = b"AAAA"
        system.files[module.normalize_path(INSTALLED)] = b"BBBB"
        system.installer_writes = {INSTALLED: b"AAAB"}
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "binary_mismatch")
        self.assertIn("unexpected difference", report.detail)

    def test_version_mismatch_is_a_failure(self) -> None:
        system = installed_system()
        system.installer_writes = {INSTALLED: b"new-build"}
        system.versions[module.normalize_path(INSTALLED)] = "0.2.12.0"
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "version_mismatch")
        self.assertIn("0.2.12.0", report.detail)

    def test_missing_version_resource_does_not_fake_a_pass(self) -> None:
        system = installed_system()
        system.installer_writes = {INSTALLED: b"new-build"}
        system.versions[module.normalize_path(INSTALLED)] = None
        report = self.run_install(system)
        self.assertTrue(report.ok, report.detail)
        self.assertTrue(any("version resource" in note for note in report.notes))

    def test_release_matching_the_installed_build_updates_nothing(self) -> None:
        system = FakeSystem()
        system.files[module.normalize_path(INSTALLED)] = b"new-build"
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "up_to_date")
        self.assertNotIn("run_installer", system.calls)
        self.assertNotIn("request_close", system.calls)

    def test_marker_only_build_difference_is_still_up_to_date(self) -> None:
        system = FakeSystem()
        system.files[module.normalize_path(RELEASE)] = b"headerUNKtail"
        system.files[module.normalize_path(INSTALLED)] = b"headerNSStail"
        report = self.run_install(system)
        self.assertFalse(report.ok)
        self.assertEqual(report.reason, "up_to_date")
        self.assertNotIn("run_installer", system.calls)

    def test_reinstall_flag_runs_the_installer_and_verifies_the_build(self) -> None:
        system = FakeSystem()
        system.files[module.normalize_path(RELEASE)] = b"headerUNKtail"
        system.files[module.normalize_path(INSTALLED)] = b"headerNSStail"
        system.instances = [module.Instance(71, INSTALLED)]
        system.running = {71}

        def close(pid: int) -> int:
            system.running.discard(pid)
            return 1

        system.request_close = close  # type: ignore[assignment]
        report = self.run_install(system, options(allow_reinstall=True))
        self.assertTrue(report.ok, report.detail)
        self.assertEqual(report.reason, "reinstalled")
        self.assertEqual(report.installer_exit, 0)
        self.assertEqual(report.closed, [71])
        self.assertEqual(report.marker_bytes, 3)
        self.assertEqual(report.after_sha, report.before_sha)
        self.assertNotEqual(report.after_sha, report.release_sha)

    # -- safety invariants --------------------------------------------------
    def test_only_query_and_close_allowed_calls_are_used(self) -> None:
        allowed = {
            "exists",
            "file_size",
            "sha256",
            "read_bytes",
            "list_instances",
            "request_close",
            "request_quit",
            "visible_windows",
            "is_running",
            "is_writable",
            "run_installer",
            "read_product_version",
            "sleep",
        }
        system = installed_system()
        system.instances = [module.Instance(61, INSTALLED)]
        system.running = {61}

        def close(pid: int) -> int:
            system.running.discard(pid)
            return 1

        system.request_close = close  # type: ignore[assignment]
        system.installer_writes = {INSTALLED: b"new-build"}
        self.run_install(system)
        self.assertLessEqual(set(system.calls), allowed)

    def test_module_has_no_force_termination_call(self) -> None:
        source = MODULE_PATH.read_text(encoding="utf-8")
        code = source.replace(module.__doc__ or "", "")
        self.assertNotIn("taskkill", code.lower())
        self.assertNotIn("Stop-Process", code)
        for node in ast.walk(ast.parse(source)):
            if isinstance(node, ast.Call):
                name = ""
                if isinstance(node.func, ast.Name):
                    name = node.func.id
                elif isinstance(node.func, ast.Attribute):
                    name = node.func.attr
                self.assertNotIn(name.lower(), {"kill", "terminate", "killpg", "kill_process"})

    def test_installer_subprocess_is_only_the_setup_executable(self) -> None:
        source = MODULE_PATH.read_text(encoding="utf-8")
        calls = [
            node
            for node in ast.walk(ast.parse(source))
            if isinstance(node, ast.Call)
            and isinstance(node.func, ast.Attribute)
            and node.func.attr == "run"
            and isinstance(node.func.value, ast.Name)
            and node.func.value.id == "subprocess"
        ]
        self.assertEqual(len(calls), 1)
        argument = calls[0].args[0]
        self.assertIsInstance(argument, ast.List)
        first = argument.elts[0]
        self.assertIsInstance(first, ast.Call)
        self.assertEqual(getattr(first.func, "id", ""), "str")

    def test_user_data_paths_are_never_referenced(self) -> None:
        source = MODULE_PATH.read_text(encoding="utf-8").lower()
        for marker in ("chat_history", "nexora-config", "com.nexora.gamestudio.desktop"):
            self.assertNotIn(marker, source)


class BinaryComparisonTests(unittest.TestCase):
    def test_identical_binaries(self) -> None:
        ok, marker, detail = module.compare_binaries(b"same", b"same")
        self.assertTrue(ok)
        self.assertEqual(marker, 0)
        self.assertEqual(detail, "identical")

    def test_marker_only_difference(self) -> None:
        ok, marker, detail = module.compare_binaries(b"aUNKb", b"aNSSb")
        self.assertTrue(ok)
        self.assertEqual(marker, 3)
        self.assertIn("UNK->NSS", detail)

    def test_size_mismatch(self) -> None:
        ok, _, detail = module.compare_binaries(b"a", b"ab")
        self.assertFalse(ok)
        self.assertIn("size differs", detail)

    def test_difference_outside_the_marker(self) -> None:
        ok, _, detail = module.compare_binaries(b"aUNKbX", b"aNSSbY")
        self.assertFalse(ok)
        self.assertIn("unexpected difference", detail)

    def test_windows_paths_compare_case_insensitively(self) -> None:
        self.assertTrue(module.same_path("C:/App/nexora-game-studio.exe", "c:\\app\\NEXORA-GAME-STUDIO.EXE"))
        self.assertFalse(module.same_path("C:/App/nexora-game-studio.exe", "C:/Dev/nexora-game-studio.exe"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
