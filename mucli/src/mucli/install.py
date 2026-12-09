"""Platform detection and release installation.

Only two server builds exist:

* Windows x86_64 - ``server.exe``
* Linux x86_64   - ``server``

macOS and ARM hosts get a clear unsupported-platform error. Installation always
verifies ``SHA256SUMS.txt`` *before* touching the installed binary.
"""

from __future__ import annotations

import os
import platform
import shutil
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable, Optional

from . import checksums, config, download, metadata, release
from .metadata import Metadata, Snapshot
from .paths import Paths, make_paths
from .util import (
    EXIT_OK,
    MuCliError,
    UnsupportedPlatformError,
    atomic_write_text,
    print_json,
)


@dataclass(frozen=True)
class PlatformInfo:
    """The host platform and its matching release asset."""

    system: str
    machine: str
    asset: str
    binary_name: str


def normalize_arch(machine: str) -> str:
    """Map ``platform.machine()`` spellings onto the release architecture."""

    value = (machine or "").lower()
    if value in ("x86_64", "amd64", "x64"):
        return "x86_64"
    if value in ("aarch64", "arm64"):
        return "arm64"
    if value in ("armv7l", "armv7", "arm"):
        return "arm"
    if value in ("i386", "i686", "x86"):
        return "x86"
    return value or "unknown"


def detect_platform(
    system: Optional[str] = None,
    machine: Optional[str] = None,
) -> PlatformInfo:
    """Resolve the server asset for the host or raise a clear error."""

    host = platform.system() if system is None else system
    arch = normalize_arch(platform.machine() if machine is None else machine)

    if host == "Windows" and arch == "x86_64":
        return PlatformInfo(host, arch, "server.exe", "server.exe")
    if host == "Linux" and arch == "x86_64":
        return PlatformInfo(host, arch, "server", "server")

    raise UnsupportedPlatformError(
        "no tamuco server build is published for {0}/{1}; supported platforms "
        "are Windows x86_64 and Linux x86_64".format(host or "unknown", arch)
    )


def _chmod_executable(path: Path) -> None:
    if os.name != "nt":
        try:
            os.chmod(str(path), 0o755)
        except OSError as exc:
            raise MuCliError("could not mark {0} executable: {1}".format(path, exc))


def _copy_previous(paths: Paths, meta: Optional[Metadata]) -> Optional[Snapshot]:
    """Keep the current binary as ``server[.exe].prev`` before replacement."""

    if not paths.binary.exists():
        return None
    old_sha256 = meta.sha256 if meta is not None else checksums.sha256_file(paths.binary)
    old_tag = meta.tag if meta is not None else "unknown"
    old_asset = meta.asset if meta is not None else paths.binary_name
    paths.home.mkdir(parents=True, exist_ok=True)
    shutil.copy2(str(paths.binary), str(paths.previous_binary))
    _chmod_executable(paths.previous_binary)
    return Snapshot(tag=old_tag, asset=old_asset, sha256=old_sha256)


def ensure_layout(paths: Paths, create_config: bool = True) -> None:
    """Create the directories the server expects in its CWD."""

    try:
        paths.home.mkdir(parents=True, exist_ok=True)
        paths.plugins.mkdir(parents=True, exist_ok=True)
        paths.files.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise MuCliError("could not create install directories: {0}".format(exc))
    if create_config:
        config.ensure(paths)


def install(
    home: Path,
    version: Optional[str] = None,
    channel: str = "stable",
    force: bool = False,
    no_config: bool = False,
    *,
    system: Optional[str] = None,
    machine: Optional[str] = None,
    fetch: Optional[Callable[[str], str]] = None,
    downloader: Optional[Callable[[str, Path, Optional[str]], str]] = None,
) -> int:
    """Install or reinstall the server binary into ``home``.

    Returns ``EXIT_OK``; expected failures raise :class:`MuCliError` subclasses.
    """

    info = detect_platform(system=system, machine=machine)
    paths = make_paths(home, system=info.system)
    meta = metadata.load(paths)
    existing = metadata.is_installed(paths)

    if existing and not force:
        installed_tag = meta.tag if meta is not None else "an unknown release"
        if version and meta is not None and meta.tag != version:
            raise MuCliError(
                "already installed {0}; use --force to replace it with {1}".format(
                    installed_tag, version
                )
            )
        print(
            "already installed {0} in {1}; nothing to do "
            "(use --force to reinstall)".format(installed_tag, paths.home)
        )
        return EXIT_OK

    tag = release.resolve_tag(channel, version=version, fetch=fetch)
    sums = download.fetch_checksums(tag, fetch=fetch)
    expected = checksums.find_checksum(sums, info.asset)

    paths.home.mkdir(parents=True, exist_ok=True)
    staging = paths.download
    previous: Optional[Snapshot] = None
    try:
        download.download_asset(
            tag,
            info.asset,
            staging,
            expected,
            downloader=downloader,
        )
        _chmod_executable(staging)
        if force:
            previous = _copy_previous(paths, meta)
        try:
            os.replace(str(staging), str(paths.binary))
        except OSError as exc:
            raise MuCliError(
                "could not replace {0}: {1} (is the server still running?)".format(
                    paths.binary, exc
                )
            )
    finally:
        try:
            staging.unlink()
        except OSError:
            pass

    _chmod_executable(paths.binary)
    new_meta = Metadata(
        tag=tag,
        asset=info.asset,
        sha256=expected,
        channel=channel,
        installed_at=datetime.now(timezone.utc).isoformat(),
        previous=previous,
    )
    metadata.save(paths, new_meta)
    ensure_layout(paths, create_config=not no_config)

    print("installed tamuco server {0}".format(tag))
    print("  binary: {0}".format(paths.binary))
    print("  config: {0}".format(paths.config))
    print("  data:   {0}".format(paths.data))
    print("next steps:")
    if not no_config:
        print("  mucli config set host 0.0.0.0")
        print("  mucli config set port 8080")
    print("  mucli service install --now")
    print("  mucli status")
    return EXIT_OK


def asset_sha256_for(
    tag: str,
    asset: str,
    fetch: Optional[Callable[[str], str]] = None,
) -> str:
    """Resolve the expected checksum for ``asset`` at ``tag``."""

    sums = download.fetch_checksums(tag, fetch=fetch)
    return checksums.find_checksum(sums, asset)


def write_metadata(paths: Paths, meta: Metadata) -> None:
    """Small indirection used by tests and update flows."""

    atomic_write_text(paths.metadata, print_json(meta.to_dict()))
