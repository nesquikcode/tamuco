"""Tests for home resolution and managed paths."""

from __future__ import annotations

import os
import tempfile
import unittest
from pathlib import Path

from mucli import paths


class DefaultHomeTests(unittest.TestCase):
    def test_windows_localappdata(self):
        env = {"LOCALAPPDATA": "C:\\Users\\me\\AppData\\Local"}
        expected = Path("C:\\Users\\me\\AppData\\Local") / "mucli" / "server"
        self.assertEqual(paths.default_home(env, system="Windows"), expected)

    def test_windows_without_localappdata_falls_back_to_profile(self):
        env = {"USERPROFILE": "C:\\Users\\me"}
        expected = Path("C:\\Users\\me") / "AppData" / "Local" / "mucli" / "server"
        self.assertEqual(paths.default_home(env, system="Windows"), expected)

    def test_linux_xdg_data_home(self):
        env = {"XDG_DATA_HOME": "/data", "HOME": "/home/me"}
        expected = Path("/data") / "mucli" / "server"
        self.assertEqual(paths.default_home(env, system="Linux"), expected)

    def test_linux_without_xdg(self):
        env = {"HOME": "/home/me"}
        expected = Path("/home/me") / ".local" / "share" / "mucli" / "server"
        self.assertEqual(paths.default_home(env, system="Linux"), expected)

    def test_macos_application_support(self):
        env = {"HOME": "/Users/me"}
        expected = (
            Path("/Users/me") / "Library" / "Application Support" / "mucli" / "server"
        )
        self.assertEqual(paths.default_home(env, system="Darwin"), expected)


class ResolveHomeTests(unittest.TestCase):
    def test_flag_wins_over_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "flag"
            result = paths.resolve_home(str(target), environ={"MUCLI_HOME": str(Path(tmp) / "env")})
            self.assertEqual(result, Path(os.path.abspath(str(target))))
            self.assertTrue(result.is_dir())

    def test_env_wins_over_default(self):
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "env"
            result = paths.resolve_home(None, environ={"MUCLI_HOME": str(target)})
            self.assertEqual(result, Path(os.path.abspath(str(target))))

    def test_default_used_when_nothing_set(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = {"HOME": tmp, "XDG_DATA_HOME": str(Path(tmp) / "xdg")}
            result = paths.resolve_home(None, environ=env, system="Linux")
            expected = Path(tmp) / "xdg" / "mucli" / "server"
            self.assertEqual(result, Path(os.path.abspath(str(expected))))
            self.assertTrue(result.is_dir())

    def test_create_false_does_not_mutate(self):
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "missing" / "home"
            result = paths.resolve_home(str(target), create=False)
            self.assertEqual(result, Path(os.path.abspath(str(target))))
            self.assertFalse(target.exists())


class MakePathsTests(unittest.TestCase):
    def test_windows_binary_name(self):
        result = paths.make_paths(Path("C:\\home"), system="Windows")
        self.assertEqual(result.binary_name, "server.exe")
        self.assertEqual(result.binary, Path("C:\\home") / "server.exe")
        self.assertEqual(result.previous_binary.name, "server.exe.prev")

    def test_linux_binary_name(self):
        result = paths.make_paths(Path("/home"), system="Linux")
        self.assertEqual(result.binary, Path("/home") / "server")
        self.assertEqual(result.download.name, "server.download")
        self.assertEqual(result.pid.name, "server.pid")


if __name__ == "__main__":
    unittest.main()
