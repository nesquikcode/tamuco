"""Tests for config parsing, validation and atomic edits."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

from mucli import config
from mucli.paths import make_paths
from mucli.util import MuCliError, UsageError


class ConfigTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name)
        self.paths = make_paths(self.home, system="Linux")

    def test_init_writes_defaults(self):
        self.assertTrue(config.init(self.paths))
        data = json.loads(self.paths.config.read_text(encoding="utf-8"))
        self.assertEqual(data["host"], "0.0.0.0")
        self.assertEqual(data["port"], 8080)
        self.assertEqual(data["plugins_dir"], "plugins")

    def test_init_refuses_overwrite(self):
        config.init(self.paths)
        with self.assertRaises(MuCliError):
            config.init(self.paths)

    def test_init_force_overwrites(self):
        config.set_key(self.paths, "port", "9000")
        config.init(self.paths, force=True)
        self.assertEqual(config.get_key(self.paths, "port"), 8080)

    def test_defaults_when_file_missing(self):
        self.assertEqual(config.show(self.paths), config.default_config())
        self.assertFalse(self.paths.config.exists())

    def test_set_preserves_unknown_keys(self):
        self.paths.config.write_text(
            json.dumps(
                {"host": "127.0.0.1", "port": 8080, "plugins_dir": "plugins", "extra": {"x": 1}}
            ),
            encoding="utf-8",
        )
        config.set_key(self.paths, "port", "9000")
        data = json.loads(self.paths.config.read_text(encoding="utf-8"))
        self.assertEqual(data["port"], 9000)
        self.assertEqual(data["extra"], {"x": 1})
        self.assertEqual(data["host"], "127.0.0.1")

    def test_set_plugins_dir_stays_relative(self):
        config.set_key(self.paths, "plugins_dir", "plugins/extra")
        self.assertEqual(config.get_key(self.paths, "plugins_dir"), "plugins/extra")

    def test_port_bounds(self):
        for value in ("0", "65536", "-1", "abc"):
            with self.subTest(value=value):
                with self.assertRaises(UsageError):
                    config.set_key(self.paths, "port", value)
        self.assertEqual(config.get_key(self.paths, "port"), 8080)

    def test_empty_host_rejected(self):
        with self.assertRaises(UsageError):
            config.set_key(self.paths, "host", "  ")

    def test_unknown_key_rejected(self):
        with self.assertRaises(UsageError):
            config.get_key(self.paths, "secret")
        with self.assertRaises(UsageError):
            config.set_key(self.paths, "secret", "x")

    def test_validate_rejects_bool_port(self):
        with self.assertRaises(UsageError):
            config.validate({"host": "x", "port": True, "plugins_dir": "plugins"})

    def test_atomic_write_leaves_no_temp_files(self):
        config.init(self.paths)
        config.set_key(self.paths, "host", "127.0.0.1")
        leftovers = [p.name for p in self.home.iterdir() if p.name.endswith(".tmp")]
        self.assertEqual(leftovers, [])

    def test_malformed_json_is_friendly(self):
        self.paths.config.write_text("{not json", encoding="utf-8")
        with self.assertRaises(MuCliError):
            config.show(self.paths)


if __name__ == "__main__":
    unittest.main()
