"""Install-flow tests with a fake feed and a fake downloader (no network)."""

from __future__ import annotations

import contextlib
import hashlib
import io
import os
import tempfile
import unittest
from pathlib import Path

from mucli import install, metadata, release
from mucli.metadata import Metadata
from mucli.paths import make_paths
from mucli.util import (
    ChecksumError,
    MuCliError,
    UnsupportedPlatformError,
)

V1 = b"tamuco-server-v1"
V2 = b"tamuco-server-v2"
H1 = hashlib.sha256(V1).hexdigest()
H2 = hashlib.sha256(V2).hexdigest()


def feed(*tags):
    entries = "".join(
        '<entry><link href="https://github.com/nesquikcode/tamuco/releases/tag/{0}"/></entry>'.format(
            tag
        )
        for tag in tags
    )
    return "<feed>" + entries + "</feed>"


def fake_fetch(tags, sums):
    def fetch(url):
        if url == release.FEED_URL:
            return feed(*tags)
        if url.endswith("/SHA256SUMS.txt"):
            tag = url.split("/")[-2]
            if tag in sums:
                return sums[tag]
            raise AssertionError("unexpected checksum URL {0}".format(url))
        raise AssertionError("unexpected fetch {0}".format(url))

    return fetch


def fake_downloader(payload, calls):
    def download(url, dest, expected):
        calls.append((url, Path(dest), expected))
        Path(dest).parent.mkdir(parents=True, exist_ok=True)
        Path(dest).write_bytes(payload)
        return hashlib.sha256(payload).hexdigest()

    return download


class InstallTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name) / "home"

    def test_install_downloads_verifies_and_creates_layout(self):
        calls = []
        fetch = fake_fetch(
            ["dev-20260101-000000-abc-v0.1.0", "v1.0.0"],
            {"v1.0.0": "{0}  ./server\n".format(H1)},
        )
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = install.install(
                self.home,
                system="Linux",
                machine="x86_64",
                fetch=fetch,
                downloader=fake_downloader(V1, calls),
            )
        self.assertEqual(code, 0)
        self.assertEqual(len(calls), 1)
        self.assertEqual(
            calls[0][0],
            "https://github.com/nesquikcode/tamuco/releases/download/v1.0.0/server",
        )
        paths = make_paths(self.home, system="Linux")
        self.assertEqual(paths.binary.read_bytes(), V1)
        self.assertTrue(paths.config.exists())
        self.assertTrue(paths.plugins.is_dir())
        self.assertTrue(paths.files.is_dir())
        meta = metadata.load(paths)
        self.assertEqual(meta.tag, "v1.0.0")
        self.assertEqual(meta.sha256, H1)
        self.assertEqual(meta.channel, "stable")
        self.assertFalse(paths.download.exists())
        if os.name != "nt":
            self.assertTrue(os.access(str(paths.binary), os.X_OK))

    def test_existing_install_same_tag_is_noop(self):
        calls = []
        fetch = fake_fetch(["v1.0.0"], {"v1.0.0": "{0}  ./server\n".format(H1)})
        install.install(
            self.home, system="Linux", machine="x86_64", fetch=fetch,
            downloader=fake_downloader(V1, calls),
        )
        calls.clear()
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = install.install(
                self.home, version="v1.0.0", system="Linux", machine="x86_64",
                fetch=fetch, downloader=fake_downloader(V1, calls),
            )
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])
        self.assertIn("already installed", out.getvalue())

    def test_existing_install_different_tag_refused(self):
        calls = []
        fetch = fake_fetch(["v1.0.0"], {"v1.0.0": "{0}  ./server\n".format(H1)})
        install.install(
            self.home, system="Linux", machine="x86_64", fetch=fetch,
            downloader=fake_downloader(V1, calls),
        )
        with self.assertRaises(MuCliError):
            install.install(
                self.home, version="v2.0.0", system="Linux", machine="x86_64",
                fetch=fetch, downloader=fake_downloader(V2, calls),
            )

    def test_force_keeps_previous_binary(self):
        fetch = fake_fetch(
            ["v1.0.0", "v2.0.0"],
            {
                "v1.0.0": "{0}  ./server\n".format(H1),
                "v2.0.0": "{0}  ./server\n".format(H2),
            },
        )
        install.install(
            self.home, version="v1.0.0", system="Linux", machine="x86_64",
            fetch=fetch, downloader=fake_downloader(V1, []),
        )
        install.install(
            self.home, version="v2.0.0", force=True, system="Linux", machine="x86_64",
            fetch=fetch, downloader=fake_downloader(V2, []),
        )
        paths = make_paths(self.home, system="Linux")
        self.assertEqual(paths.binary.read_bytes(), V2)
        self.assertEqual(paths.previous_binary.read_bytes(), V1)
        meta = metadata.load(paths)
        self.assertEqual(meta.tag, "v2.0.0")
        self.assertEqual(meta.previous.tag, "v1.0.0")

    def test_checksum_mismatch_installs_nothing(self):
        fetch = fake_fetch(["v1.0.0"], {"v1.0.0": "{0}  ./server\n".format(H1)})

        def bad_download(url, dest, expected):
            Path(dest).write_bytes(V1)
            raise ChecksumError("checksum mismatch")

        with self.assertRaises(ChecksumError):
            install.install(
                self.home, system="Linux", machine="x86_64", fetch=fetch,
                downloader=bad_download,
            )
        paths = make_paths(self.home, system="Linux")
        self.assertFalse(paths.binary.exists())
        self.assertFalse(paths.metadata.exists())
        self.assertFalse(paths.download.exists())

    def test_missing_checksum_entry_installs_nothing(self):
        fetch = fake_fetch(["v1.0.0"], {"v1.0.0": "{0}  ./other\n".format(H1)})
        calls = []
        with self.assertRaises(ChecksumError):
            install.install(
                self.home, system="Linux", machine="x86_64", fetch=fetch,
                downloader=fake_downloader(V1, calls),
            )
        self.assertEqual(calls, [])
        self.assertFalse(make_paths(self.home, system="Linux").binary.exists())

    def test_no_config_skips_config(self):
        fetch = fake_fetch(["v1.0.0"], {"v1.0.0": "{0}  ./server\n".format(H1)})
        install.install(
            self.home, system="Linux", machine="x86_64", fetch=fetch,
            downloader=fake_downloader(V1, []), no_config=True,
        )
        paths = make_paths(self.home, system="Linux")
        self.assertTrue(paths.plugins.is_dir())
        self.assertFalse(paths.config.exists())

    def test_unsupported_platform(self):
        with self.assertRaises(UnsupportedPlatformError):
            install.install(self.home, system="Darwin", machine="arm64")
        with self.assertRaises(UnsupportedPlatformError):
            install.install(self.home, system="Linux", machine="aarch64")

    def test_windows_asset_name(self):
        fetch = fake_fetch(["v1.0.0"], {"v1.0.0": "{0}  ./server.exe\n".format(H1)})
        install.install(
            self.home, system="Windows", machine="AMD64", fetch=fetch,
            downloader=fake_downloader(V1, []),
        )
        paths = make_paths(self.home, system="Windows")
        self.assertEqual(paths.binary.name, "server.exe")
        self.assertEqual(metadata.load(paths).asset, "server.exe")


if __name__ == "__main__":
    unittest.main()
