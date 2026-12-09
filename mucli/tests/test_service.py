"""Service backend tests: exact argv/content, fake managers only."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from mucli import service
from mucli.paths import make_paths


class FakeRun:
    def __init__(self, code=0, stdout=""):
        self.code = code
        self.stdout = stdout
        self.calls = []

    def __call__(self, argv):
        self.calls.append(list(argv))
        return subprocess.CompletedProcess(list(argv), self.code, self.stdout, "")


class SystemdTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name) / "home"
        self.unit_dir = Path(self.dir.name) / "units"
        self.paths = make_paths(self.home, system="Linux")

    def test_unit_content(self):
        text = service.render_systemd_unit(self.paths)
        self.assertIn("[Unit]", text)
        self.assertIn("WorkingDirectory=", text)
        self.assertIn("-m mucli", text)
        self.assertIn("server run", text)
        self.assertIn("Restart=on-failure", text)
        self.assertIn("WantedBy=default.target", text)

    def test_install_writes_unit_and_enables(self):
        run = FakeRun()
        backend = service.SystemdBackend(
            self.paths, run=run, unit_dir=self.unit_dir
        )
        backend.linger = False
        backend.install(now=True)
        self.assertEqual(
            self.unit_dir / service.SERVER_UNIT,
            backend.unit_path,
        )
        self.assertEqual(
            backend.unit_path.read_text(encoding="utf-8"),
            service.render_systemd_unit(self.paths),
        )
        self.assertEqual(
            run.calls,
            [
                ["systemctl", "--user", "daemon-reload"],
                ["systemctl", "--user", "enable", service.SERVER_UNIT],
                ["systemctl", "--user", "start", service.SERVER_UNIT],
            ],
        )

    def test_install_without_now_does_not_start(self):
        run = FakeRun()
        backend = service.SystemdBackend(
            self.paths, run=run, unit_dir=self.unit_dir
        )
        backend.linger = False
        backend.install(now=False)
        self.assertNotIn(
            ["systemctl", "--user", "start", service.SERVER_UNIT], run.calls
        )

    def test_uninstall_removes_unit(self):
        run = FakeRun()
        backend = service.SystemdBackend(
            self.paths, run=run, unit_dir=self.unit_dir
        )
        backend.linger = False
        backend.install(now=False)
        run.calls.clear()
        backend.uninstall()
        self.assertFalse(backend.unit_path.exists())
        self.assertEqual(
            run.calls,
            [
                ["systemctl", "--user", "stop", service.SERVER_UNIT],
                ["systemctl", "--user", "disable", service.SERVER_UNIT],
                ["systemctl", "--user", "daemon-reload"],
            ],
        )

    def test_simple_actions(self):
        run = FakeRun()
        backend = service.SystemdBackend(
            self.paths, run=run, unit_dir=self.unit_dir
        )
        backend.enable()
        backend.disable()
        backend.start()
        backend.stop()
        backend.restart()
        self.assertEqual(
            run.calls,
            [
                ["systemctl", "--user", "enable", service.SERVER_UNIT],
                ["systemctl", "--user", "disable", service.SERVER_UNIT],
                ["systemctl", "--user", "start", service.SERVER_UNIT],
                ["systemctl", "--user", "stop", service.SERVER_UNIT],
                ["systemctl", "--user", "restart", service.SERVER_UNIT],
            ],
        )

    def test_status_reads_unit_and_manager(self):
        run = FakeRun(code=0, stdout="active")
        backend = service.SystemdBackend(
            self.paths, run=run, unit_dir=self.unit_dir
        )
        self.assertFalse(backend.status().installed)
        backend.unit_dir.mkdir(parents=True, exist_ok=True)
        backend.unit_path.write_text("[Unit]\n", encoding="utf-8")
        state = backend.status()
        self.assertTrue(state.installed)
        self.assertTrue(state.enabled)
        self.assertTrue(state.running)


class SchtasksTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name) / "home"
        self.paths = make_paths(self.home, system="Windows")

    def test_task_command_default_home(self):
        with mock.patch("mucli.service.default_home", return_value=self.home):
            backend = service.SchtasksBackend(self.paths, run=FakeRun())
            expected = subprocess.list2cmdline(
                [sys.executable, "-m", "mucli", "server", "run"]
            )
            self.assertEqual(backend.task_command(["server", "run"]), expected)

    def test_install_argv(self):
        run = FakeRun()
        backend = service.SchtasksBackend(self.paths, run=run)
        with mock.patch("mucli.service.default_home", return_value=self.home):
            backend.install(now=False)
            command = subprocess.list2cmdline(
                [sys.executable, "-m", "mucli", "server", "run"]
            )
        self.assertEqual(
            run.calls,
            [
                [
                    "schtasks",
                    "/Create",
                    "/TN",
                    service.SERVER_TASK,
                    "/TR",
                    command,
                    "/SC",
                    "ONLOGON",
                    "/RL",
                    "LIMITED",
                    "/F",
                ]
            ],
        )

    def test_enable_disable_start_delete(self):
        run = FakeRun()
        backend = service.SchtasksBackend(self.paths, run=run)
        backend.enable()
        backend.disable()
        backend.start()
        backend._run("/Delete", "/TN", service.SERVER_TASK, "/F")
        self.assertEqual(
            run.calls,
            [
                ["schtasks", "/Change", "/TN", service.SERVER_TASK, "/ENABLE"],
                ["schtasks", "/Change", "/TN", service.SERVER_TASK, "/DISABLE"],
                ["schtasks", "/Run", "/TN", service.SERVER_TASK],
                ["schtasks", "/Delete", "/TN", service.SERVER_TASK, "/F"],
            ],
        )

    def test_stop_ends_task_then_kills_pid_tree(self):
        self.home.mkdir(parents=True)
        self.paths.pid.write_text(str(os.getpid()), encoding="utf-8")
        run = FakeRun()
        backend = service.SchtasksBackend(self.paths, run=run)
        backend.stop()
        self.assertEqual(
            run.calls,
            [
                ["schtasks", "/End", "/TN", service.SERVER_TASK],
                ["taskkill", "/PID", str(os.getpid()), "/T", "/F"],
            ],
        )

    def test_stop_without_pid_only_ends_task(self):
        run = FakeRun()
        backend = service.SchtasksBackend(self.paths, run=run)
        backend.stop()
        self.assertEqual(
            run.calls, [["schtasks", "/End", "/TN", service.SERVER_TASK]]
        )

    def test_status_parses_task_list(self):
        output = "Status: Running\nScheduled Task State: Enabled\n"
        run = FakeRun(code=0, stdout=output)
        backend = service.SchtasksBackend(self.paths, run=run)
        state = backend.status()
        self.assertTrue(state.installed)
        self.assertTrue(state.running)
        self.assertTrue(state.enabled)


class PidFallbackTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name) / "home"
        self.paths = make_paths(self.home, system="Linux")
        self.paths.home.mkdir(parents=True)
        self.paths.binary.write_bytes(b"server")

    def test_start_spawns_detached_runner(self):
        spawned = []

        def spawn(argv, cwd):
            spawned.append((list(argv), Path(cwd)))
            return object()

        backend = service.PidFileBackend(
            self.paths, run=FakeRun(), spawn=spawn, kill=lambda pid, run: None
        )
        with mock.patch("mucli.service.default_home", return_value=self.home):
            backend.start()
        self.assertEqual(
            spawned,
            [([sys.executable, "-m", "mucli", "server", "run"], self.home)],
        )

    def test_stop_kills_recorded_pid(self):
        self.paths.pid.write_text("424242", encoding="utf-8")
        killed = []

        def kill(pid, run):
            killed.append(pid)

        backend = service.PidFileBackend(
            self.paths, run=FakeRun(), spawn=lambda a, c: object(), kill=kill
        )
        with mock.patch("mucli.service.pid_alive", side_effect=[True, False, False]):
            backend.stop()
        self.assertEqual(killed, [424242])
        self.assertFalse(self.paths.pid.exists())

    def test_status_reports_running_pid(self):
        self.paths.pid.write_text(str(os.getpid()), encoding="utf-8")
        backend = service.PidFileBackend(
            self.paths, run=FakeRun(), spawn=lambda a, c: object(), kill=lambda p, r: None
        )
        state = backend.status()
        self.assertTrue(state.running)
        self.assertEqual(state.pid, os.getpid())


if __name__ == "__main__":
    unittest.main()
