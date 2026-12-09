"""Shared helpers: error types, JSON helpers and atomic file writes."""

from __future__ import annotations

import json
import os
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence

from . import __version__

#: Success and "already up to date".
EXIT_OK = 0
#: Runtime error (not installed, bad state, failed command).
EXIT_ERROR = 1
#: argparse usage error.
EXIT_USAGE = 2
#: Network or GitHub feed error.
EXIT_NETWORK = 3
#: Missing/mismatched asset or checksum.
EXIT_CHECKSUM = 4
#: Unsupported operating system or architecture.
EXIT_UNSUPPORTED = 5
#: ``mucli update --check`` result: a newer release exists.
EXIT_UPDATE_AVAILABLE = 10

USER_AGENT = "mucli/{0} (+https://github.com/nesquikcode/tamuco)".format(__version__)

#: Hard cap for any downloaded file (the server binaries are a few MiB).
MAX_DOWNLOAD_BYTES = 256 * 1024 * 1024


class MuCliError(Exception):
    """An expected failure that is printed without a traceback."""

    exit_code = EXIT_ERROR


class UsageError(MuCliError):
    """Invalid command line or invalid user input."""

    exit_code = EXIT_USAGE


class NetworkError(MuCliError):
    """The update feed or a download could not be reached."""

    exit_code = EXIT_NETWORK


class AssetError(MuCliError):
    """A release asset is missing or could not be downloaded."""

    exit_code = EXIT_CHECKSUM


class ChecksumError(AssetError):
    """A checksum is missing, malformed or does not match."""


class UnsupportedPlatformError(MuCliError):
    """The host platform has no published tamuco server build."""

    exit_code = EXIT_UNSUPPORTED


class ServiceError(MuCliError):
    """A service manager command failed."""


def print_json(data: Any) -> str:
    """Serialize config/metadata as stable, human-readable JSON."""

    return json.dumps(data, indent=2, sort_keys=False) + "\n"


def read_json(path: Path) -> Any:
    """Read and decode a JSON file, raising a friendly error on failure."""

    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise MuCliError("could not read {0}: {1}".format(path, exc))
    try:
        return json.loads(text)
    except ValueError as exc:
        raise MuCliError("{0} is not valid JSON: {1}".format(path, exc))


def atomic_write_text(path: Path, text: str) -> None:
    """Write ``text`` to ``path`` through a same-directory temp file.

    The temporary file is flushed and fsynced before ``os.replace`` so readers
    never observe a partially written config, metadata file or service unit.
    """

    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(
        prefix=path.name + ".", suffix=".tmp", dir=str(path.parent)
    )
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(text)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(str(tmp_path), str(path))
    except BaseException:
        try:
            tmp_path.unlink()
        except OSError:
            pass
        raise


def atomic_write_bytes(path: Path, data: bytes) -> None:
    """Binary variant of :func:`atomic_write_text`."""

    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(
        prefix=path.name + ".", suffix=".tmp", dir=str(path.parent)
    )
    tmp_path = Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as handle:
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(str(tmp_path), str(path))
    except BaseException:
        try:
            tmp_path.unlink()
        except OSError:
            pass
        raise


def run_command(
    argv: Sequence[str],
    *,
    timeout: Optional[float] = 60.0,
    env: Optional[Dict[str, str]] = None,
    cwd: Optional[Path] = None,
) -> subprocess.CompletedProcess:
    """Run a command without a shell, capturing text output.

    Every caller passes a list; ``shell=True`` is never used anywhere in mucli.
    """

    return subprocess.run(
        list(argv),
        shell=False,
        check=False,
        text=True,
        capture_output=True,
        timeout=timeout,
        env=env,
        cwd=None if cwd is None else str(cwd),
    )


def read_tail(path: Path, lines: int) -> List[str]:
    """Return up to ``lines`` trailing lines from a text file."""

    try:
        with path.open("r", encoding="utf-8", errors="replace") as handle:
            content = handle.readlines()
    except FileNotFoundError:
        return []
    if lines <= 0:
        return []
    return [line.rstrip("\r\n") for line in content[-lines:]]


def format_bytes(size: int) -> str:
    """Compact human-readable byte count."""

    value = float(size)
    for unit in ("B", "KiB", "MiB", "GiB"):
        if value < 1024.0 or unit == "GiB":
            if unit == "B":
                return "{0:.0f} {1}".format(value, unit)
            return "{0:.1f} {1}".format(value, unit)
        value /= 1024.0
    return "{0:.1f} GiB".format(value)
