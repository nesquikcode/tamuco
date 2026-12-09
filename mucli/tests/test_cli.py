"""CLI smoke tests: every subcommand's --help parses and exits 0."""

from __future__ import annotations

import os
import subprocess
import sys
import unittest
from pathlib import Path

SRC = Path(__file__).resolve().parents[1] / "src"

COMMANDS = [
    ["--help"],
    ["version", "--help"],
    ["install", "--help"],
    ["update", "--help"],
    ["rollback", "--help"],
    ["config", "--help"],
    ["config", "init", "--help"],
    ["config", "show", "--help"],
    ["config", "get", "--help"],
    ["config", "set", "--help"],
    ["config", "path", "--help"],
    ["service", "--help"],
    ["service", "install", "--help"],
    ["service", "uninstall", "--help"],
    ["service", "enable", "--help"],
    ["service", "disable", "--help"],
    ["service", "start", "--help"],
    ["service", "stop", "--help"],
    ["service", "restart", "--help"],
    ["service", "status", "--help"],
    ["service", "logs", "--help"],
    ["autoupdate", "--help"],
    ["autoupdate", "enable", "--help"],
    ["autoupdate", "disable", "--help"],
    ["autoupdate", "status", "--help"],
    ["server", "--help"],
    ["server", "run", "--help"],
    ["status", "--help"],
]


def _env():
    env = dict(os.environ)
    existing = env.get("PYTHONPATH")
    env["PYTHONPATH"] = (
        str(SRC) if not existing else str(SRC) + os.pathsep + existing
    )
    return env


class CliSmokeTests(unittest.TestCase):
    def test_help_screens(self):
        for command in COMMANDS:
            with self.subTest(command=command):
                result = subprocess.run(
                    [sys.executable, "-m", "mucli"] + command,
                    env=_env(),
                    text=True,
                    capture_output=True,
                    timeout=60,
                )
                self.assertEqual(
                    result.returncode,
                    0,
                    "command {0} failed: {1}{2}".format(
                        command, result.stdout, result.stderr
                    ),
                )
                self.assertIn("usage:", result.stdout.lower())

    def test_version_command(self):
        result = subprocess.run(
            [sys.executable, "-m", "mucli", "version"],
            env=_env(),
            text=True,
            capture_output=True,
            timeout=60,
        )
        self.assertEqual(result.returncode, 0)
        self.assertRegex(result.stdout.strip(), r"^mucli \d+\.\d+\.\d+$")

    def test_unknown_command_is_usage_error(self):
        result = subprocess.run(
            [sys.executable, "-m", "mucli", "no-such-command"],
            env=_env(),
            text=True,
            capture_output=True,
            timeout=60,
        )
        self.assertEqual(result.returncode, 2)


if __name__ == "__main__":
    unittest.main()
