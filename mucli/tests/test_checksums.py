"""Tests for SHA256SUMS.txt parsing and verification."""

from __future__ import annotations

import hashlib
import tempfile
import unittest
from pathlib import Path

from mucli import checksums
from mucli.util import ChecksumError

HASH = "a" * 64


class ParseChecksumsTests(unittest.TestCase):
    def test_parses_crlf_and_dot_slash(self):
        text = "{0}  ./server\r\n{1}  ./server.exe\r\n".format(HASH, "b" * 64)
        sums = checksums.parse_checksums(text)
        self.assertEqual(sums["server"], HASH)
        self.assertEqual(sums["server.exe"], "b" * 64)

    def test_binary_marker_and_spaces(self):
        text = "{0} *./tamuco arm64.apk\n".format(HASH)
        sums = checksums.parse_checksums(text)
        self.assertEqual(sums["tamuco arm64.apk"], HASH)

    def test_ignores_malformed_lines(self):
        text = "not a checksum\n{0}\n{1}  ./server\n".format("xyz", HASH)
        self.assertEqual(checksums.parse_checksums(text), {"server": HASH})

    def test_find_checksum_missing_raises(self):
        with self.assertRaises(ChecksumError):
            checksums.find_checksum({"server.exe": HASH}, "server")

    def test_find_checksum_basename_fallback(self):
        self.assertEqual(
            checksums.find_checksum({"nested/dir/server": HASH}, "server"), HASH
        )


class VerifyTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.path = Path(self.dir.name) / "asset"
        self.path.write_bytes(b"tamuco server bytes")
        self.digest = hashlib.sha256(b"tamuco server bytes").hexdigest()

    def test_matching_checksum_passes(self):
        checksums.verify_file(self.path, self.digest.upper())

    def test_mismatch_raises(self):
        with self.assertRaises(ChecksumError):
            checksums.verify_file(self.path, "0" * 64)

    def test_invalid_checksum_raises(self):
        with self.assertRaises(ChecksumError):
            checksums.verify_file(self.path, "not-a-hash")


if __name__ == "__main__":
    unittest.main()
