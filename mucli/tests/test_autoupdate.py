"""Auto-update schedule tests: interval conversion and unit/task definitions."""

from __future__ import annotations

import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from mucli import autoupdate
from mucli.paths import make_paths
from mucli.util import UnsupportedPlatformError, UsageError


class FakeRun:
    def __init__(self, code=0, stdout=""):
        self.code = code
        self.stdout = stdout
        self.calls = []

    def __call__(self, argv):
        self.calls.append(list(argv))
        return subprocess.CompletedProcess(list(argv), self.code, self.stdout, "")


class IntervalTests(unittest.TestCase):
    def test_parse_interval(self):
        self.assertEqual(autoupdate.parse_interval("30m"), 1800)
        self.assertEqual(autoupdate.parse_interval("6h"), 21600)
        self.assertEqual(autoupdate.parse_interval("1d"), 86400)
        self.assertEqual(autoupdate.parse_interval("90s"), 90)

    def test_parse_interval_rejects_bad_values(self):
        for value in ("", "abc", "0m", "6 hours", "30"):
            with self.subTest(value=value):
                with self.assertRaises(UsageError):
                    autoupdate.parse_interval(value)

    def test_format_systemd_interval(self):
        self.assertEqual(autoupdate.format_systemd_interval(21600), "6h")
        self.assertEqual(autoupdate.format_systemd_interval(1800), "30min")
        self.assertEqual(autoupdate.format_systemd_interval(90), "90s")

    def test_schtasks_schedule(self):
        self.assertEqual(
            autoupdate.schtasks_schedule(1800), ["/SC", "MINUTE", "/MO", "30"]
        )
        self.assertEqual(
            autoupdate.schtasks_schedule(21600), ["/SC", "HOURLY", "/MO", "6"]
        )
        self.assertEqual(
            autoupdate.schtasks_schedule(86400),
            ["/SC", "DAILY", "/MO", "1", "/ST", "03:00"],
        )
        self.assertEqual(
            autoupdate.schtasks_schedule(90 * 60),
            ["/SC", "MINUTE", "/MO", "90"],
        )
        self.assertEqual(
            autoupdate.schtasks_schedule(36 * 3600),
            ["/SC", "DAILY", "/MO", "2", "/ST", "03:00"],
        )


class DefinitionTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name) / "home"
        self.paths = make_paths(self.home, system="Linux")

    def test_timer_text(self):
        text = autoupdate.render_update_timer(21600)
        self.assertIn("OnBootSec=5min", text)
        self.assertIn("OnUnitActiveSec=6h", text)
        self.assertIn("WantedBy=timers.target", text)

    def test_update_service_text(self):
        text = autoupdate.render_update_service(self.paths, "dev")
        self.assertIn("Type=oneshot", text)
        self.assertIn("-m mucli", text)
        self.assertIn("update", text)
        self.assertIn("--quiet", text)
        self.assertIn("--restart", text)
        self.assertIn("--channel", text)
        self.assertIn("dev", text)

    def test_systemd_enable_writes_units_and_enables_timer(self):
        units = Path(self.dir.name) / "units"
        run = FakeRun()
        code = autoupdate._systemd(self.paths, 21600, None, run, units)
        self.assertEqual(code, 0)
        self.assertTrue((units / autoupdate.UPDATE_SERVICE).exists())
        self.assertTrue((units / autoupdate.UPDATE_TIMER).exists())
        self.assertEqual(
            run.calls,
            [
                ["systemctl", "--user", "daemon-reload"],
                ["systemctl", "--user", "enable", "--now", autoupdate.UPDATE_TIMER],
            ],
        )

    def test_windows_enable_argv(self):
        paths = make_paths(self.home, system="Windows")
        run = FakeRun()
        autoupdate.enable(
            paths, interval="30m", system="Windows", run=run
        )
        argv = run.calls[0]
        self.assertEqual(argv[:5], ["schtasks", "/Create", "/TN", autoupdate.UPDATE_TASK, "/TR"])
        command = argv[5]
        self.assertIn("-m mucli", command)
        self.assertIn("update", command)
        self.assertIn("--quiet", command)
        self.assertIn("--restart", command)
        self.assertEqual(argv[6:], ["/SC", "MINUTE", "/MO", "30", "/F"])

    def test_windows_disable_argv(self):
        paths = make_paths(self.home, system="Windows")
        run = FakeRun()
        autoupdate.disable(paths, system="Windows", run=run)
        self.assertEqual(
            run.calls,
            [["schtasks", "/Change", "/TN", autoupdate.UPDATE_TASK, "/DISABLE"]],
        )

    def test_unsupported_platform(self):
        with self.assertRaises(UnsupportedPlatformError):
            autoupdate.enable(self.paths, system="Darwin")


if __name__ == "__main__":
    unittest.main()
