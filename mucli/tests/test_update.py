"""Update, --check and rollback tests with fakes only."""

from __future__ import annotations

import contextlib
import hashlib
import io
import tempfile
import unittest
from pathlib import Path

from mucli import metadata, release, update
from mucli.metadata import Metadata, Snapshot
from mucli.paths import make_paths
from mucli.util import EXIT_OK, EXIT_UPDATE_AVAILABLE, MuCliError

V1 = b"server-one"
V2 = b"server-two"
H1 = hashlib.sha256(V1).hexdigest()
H2 = hashlib.sha256(V2).hexdigest()


def feed(*tags):
    return "<feed>" + "".join(
        '<entry><link href="https://github.com/nesquikcode/tamuco/releases/tag/{0}"/></entry>'.format(
            tag
        )
        for tag in tags
    ) + "</feed>"


def fake_fetch(tags, sums, downloads=None):
    def fetch(url):
        if url == release.FEED_URL:
            return feed(*tags)
        if url.endswith("/SHA256SUMS.txt"):
            tag = url.split("/")[-2]
            return sums[tag]
        raise AssertionError("unexpected fetch {0}".format(url))

    return fetch


def fake_downloader(payload, calls):
    def download(url, dest, expected):
        calls.append((url, Path(dest), expected))
        Path(dest).write_bytes(payload)
        return hashlib.sha256(payload).hexdigest()

    return download


class FakeBackend:
    name = "fake"

    def __init__(self, running=False):
        self.running = running
        self.calls = []

    def is_running(self):
        return self.running

    def stop(self):
        self.calls.append("stop")
        self.running = False

    def start(self):
        self.calls.append("start")
        self.running = True

    def restart(self):
        self.calls.append("restart")
        self.running = True


def install_metadata(paths, tag, payload):
    paths.binary.parent.mkdir(parents=True, exist_ok=True)
    paths.binary.write_bytes(payload)
    metadata.save(
        paths,
        Metadata(
            tag=tag,
            asset=paths.binary_name,
            sha256=hashlib.sha256(payload).hexdigest(),
            channel="stable",
            installed_at="2026-01-01T00:00:00+00:00",
        ),
    )


class UpdateTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name) / "home"

    def _fetch(self):
        return fake_fetch(
            ["v2.0.0", "v1.0.0"],
            {
                "v1.0.0": "{0}  ./server\n".format(H1),
                "v2.0.0": "{0}  ./server\n".format(H2),
            },
        )

    def test_check_reports_available(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v1.0.0", V1)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = update.update(
                self.home, check=True, system="Linux", machine="x86_64",
                fetch=self._fetch(),
            )
        self.assertEqual(code, EXIT_UPDATE_AVAILABLE)
        self.assertIn("update available", out.getvalue())
        self.assertEqual(paths.binary.read_bytes(), V1)

    def test_check_reports_current(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v2.0.0", V2)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = update.update(
                self.home, check=True, system="Linux", machine="x86_64",
                fetch=self._fetch(),
            )
        self.assertEqual(code, EXIT_OK)
        self.assertIn("up to date", out.getvalue())

    def test_update_replaces_and_backs_up(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v1.0.0", V1)
        calls = []
        backend = FakeBackend(running=False)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = update.update(
                self.home, system="Linux", machine="x86_64",
                fetch=self._fetch(), downloader=fake_downloader(V2, calls),
                backend=backend,
            )
        self.assertEqual(code, EXIT_OK)
        self.assertEqual(paths.binary.read_bytes(), V2)
        self.assertEqual(paths.previous_binary.read_bytes(), V1)
        self.assertFalse(paths.download.exists())
        meta = metadata.load(paths)
        self.assertEqual(meta.tag, "v2.0.0")
        self.assertEqual(meta.previous.tag, "v1.0.0")
        self.assertEqual(backend.calls, [])
        self.assertEqual(len(calls), 1)

    def test_windows_stops_and_restarts_running_service(self):
        paths = make_paths(self.home, system="Windows")
        install_metadata(paths, "v1.0.0", V1)
        backend = FakeBackend(running=True)
        update.update(
            self.home, system="Windows", machine="AMD64",
            fetch=fake_fetch(["v2.0.0", "v1.0.0"], {
                "v1.0.0": "{0}  ./server.exe\n".format(H1),
                "v2.0.0": "{0}  ./server.exe\n".format(H2),
            }),
            downloader=fake_downloader(V2, []),
            backend=backend,
        )
        self.assertEqual(backend.calls, ["stop", "start"])
        self.assertEqual(paths.binary.read_bytes(), V2)

    def test_windows_no_restart_leaves_service_stopped(self):
        paths = make_paths(self.home, system="Windows")
        install_metadata(paths, "v1.0.0", V1)
        backend = FakeBackend(running=True)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            update.update(
                self.home, system="Windows", machine="AMD64", no_restart=True,
                fetch=fake_fetch(["v2.0.0", "v1.0.0"], {
                    "v1.0.0": "{0}  ./server.exe\n".format(H1),
                    "v2.0.0": "{0}  ./server.exe\n".format(H2),
                }),
                downloader=fake_downloader(V2, []),
                backend=backend,
            )
        self.assertEqual(backend.calls, ["stop"])
        self.assertIn("stopped", err.getvalue())

    def test_linux_replaces_running_binary_then_restarts_it(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v1.0.0", V1)
        backend = FakeBackend(running=True)
        update.update(
            self.home, system="Linux", machine="x86_64",
            fetch=self._fetch(), downloader=fake_downloader(V2, []),
            backend=backend,
        )
        self.assertEqual(backend.calls, ["restart"])
        self.assertEqual(paths.binary.read_bytes(), V2)

    def test_linux_no_restart_leaves_running_server_alone(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v1.0.0", V1)
        backend = FakeBackend(running=True)
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            update.update(
                self.home, system="Linux", machine="x86_64", no_restart=True,
                fetch=self._fetch(), downloader=fake_downloader(V2, []),
                backend=backend,
            )
        self.assertEqual(backend.calls, [])
        self.assertIn("old binary", err.getvalue())

    def test_linux_restart_flag_restarts_service(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v1.0.0", V1)
        backend = FakeBackend(running=True)
        update.update(
            self.home, system="Linux", machine="x86_64", restart=True,
            fetch=self._fetch(), downloader=fake_downloader(V2, []),
            backend=backend,
        )
        self.assertEqual(backend.calls, ["restart"])

    def test_quiet_suppresses_success(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v1.0.0", V1)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            update.update(
                self.home, system="Linux", machine="x86_64", quiet=True,
                fetch=self._fetch(), downloader=fake_downloader(V2, []),
                backend=FakeBackend(running=False),
            )
        self.assertEqual(out.getvalue(), "")

    def test_update_without_install_fails(self):
        with self.assertRaises(MuCliError):
            update.update(self.home, system="Linux", machine="x86_64")


class RollbackTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.home = Path(self.dir.name) / "home"

    def test_rollback_swaps_previous_binary(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v2.0.0", V2)
        metadata.save(
            paths,
            Metadata(
                tag="v2.0.0",
                asset="server",
                sha256=H2,
                channel="stable",
                previous=Snapshot(tag="v1.0.0", asset="server", sha256=H1),
            ),
        )
        paths.previous_binary.write_bytes(V1)
        backend = FakeBackend(running=False)
        update.rollback(
            self.home, system="Linux", machine="x86_64", backend=backend
        )
        self.assertEqual(paths.binary.read_bytes(), V1)
        self.assertEqual(paths.previous_binary.read_bytes(), V2)
        meta = metadata.load(paths)
        self.assertEqual(meta.tag, "v1.0.0")
        self.assertEqual(meta.previous.tag, "v2.0.0")

    def test_rollback_without_previous_fails(self):
        paths = make_paths(self.home, system="Linux")
        install_metadata(paths, "v1.0.0", V1)
        with self.assertRaises(MuCliError):
            update.rollback(self.home, system="Linux", machine="x86_64")


if __name__ == "__main__":
    unittest.main()
