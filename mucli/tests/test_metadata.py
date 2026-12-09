"""Tests for mucli.json metadata round-tripping."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

from mucli import metadata
from mucli.metadata import Metadata, Snapshot
from mucli.paths import make_paths
from mucli.util import MuCliError


class MetadataTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.paths = make_paths(Path(self.dir.name), system="Linux")

    def test_round_trip(self):
        original = Metadata(
            tag="v0.2.0",
            asset="server",
            sha256="a" * 64,
            channel="dev",
            installed_at="2026-01-01T00:00:00+00:00",
            previous=Snapshot(tag="v0.1.0", asset="server", sha256="b" * 64),
        )
        metadata.save(self.paths, original)
        loaded = metadata.load(self.paths)
        self.assertIsNotNone(loaded)
        self.assertEqual(loaded.tag, "v0.2.0")
        self.assertEqual(loaded.channel, "dev")
        self.assertEqual(loaded.previous.tag, "v0.1.0")

    def test_missing_returns_none(self):
        self.assertIsNone(metadata.load(self.paths))
        self.assertFalse(metadata.is_installed(self.paths))

    def test_corrupt_metadata_raises(self):
        self.paths.metadata.write_text("[]", encoding="utf-8")
        with self.assertRaises(MuCliError):
            metadata.load(self.paths)

    def test_invalid_tag_raises(self):
        with self.assertRaises(MuCliError):
            Metadata.from_dict({"asset": "server", "sha256": "a" * 64})

    def test_binary_only_counts_as_installed(self):
        self.paths.binary.write_bytes(b"x")
        self.assertTrue(metadata.is_installed(self.paths))


if __name__ == "__main__":
    unittest.main()
