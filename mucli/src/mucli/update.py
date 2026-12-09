"""Update, ``--check`` and rollback flows.

Replacement is atomic and always checksum-verified. The previous binary is kept
as ``server[.exe].prev`` and restored if the final replacement fails. When the
managed service is running on Windows it is stopped first (Windows cannot
replace a running executable) and restarted afterwards when requested.
"""

from __future__ import annotations

import os
import shutil
import sys
from datetime import datetime, timezone
from pathlib import Path
from typing import Callable, Optional

from . import checksums, download, metadata, release, service
from .install import _chmod_executable, detect_platform
from .metadata import Metadata, Snapshot
from .paths import Paths, make_paths
from .util import (
    EXIT_OK,
    EXIT_UPDATE_AVAILABLE,
    MuCliError,
    UsageError,
)


def _manager(paths: Paths, backend) -> object:
    if backend is not None:
        return backend
    return service.detect_backend(paths)


def _running(manager) -> bool:
    try:
        return bool(manager.is_running())
    except Exception:
        return False


def _restart(manager, host: str, was_running: bool, restart: bool, no_restart: bool) -> None:
    should_restart = (was_running or restart) and not no_restart
    if not should_restart:
        if was_running and host == "Windows":
            print(
                "warning: the service is stopped; start it manually to run the "
                "new server",
                file=sys.stderr,
            )
        elif was_running:
            print(
                "note: the running server keeps the old binary until its next restart",
                file=sys.stderr,
            )
        return
    try:
        if host == "Windows":
            manager.start()
        else:
            manager.restart()
    except MuCliError as exc:
        raise MuCliError(
            "the update was installed but the service could not be restarted: {0}".format(
                exc
            )
        )


def update(
    home: Path,
    check: bool = False,
    channel: Optional[str] = None,
    version: Optional[str] = None,
    restart: bool = False,
    no_restart: bool = False,
    quiet: bool = False,
    *,
    system: Optional[str] = None,
    machine: Optional[str] = None,
    fetch: Optional[Callable[[str], str]] = None,
    downloader: Optional[Callable[[str, Path, Optional[str]], str]] = None,
    backend=None,
) -> int:
    """Check for or install the newest release for the channel."""

    info = detect_platform(system=system, machine=machine)
    paths = make_paths(home, system=info.system)
    meta = metadata.load(paths)
    if meta is None:
        raise MuCliError(
            "no tamuco server is installed in {0}; run 'mucli install' first".format(
                paths.home
            )
        )

    selected_channel = channel or meta.channel or "stable"
    if selected_channel not in release.CHANNELS:
        raise UsageError(
            "unknown channel {0!r}; expected stable or dev".format(selected_channel)
        )

    target = release.resolve_tag(selected_channel, version=version, fetch=fetch)

    if target == meta.tag:
        if check:
            print("installed: {0}".format(meta.tag))
            print("latest:    {0}".format(target))
            print("up to date")
            return EXIT_OK
        if not quiet:
            print("already up to date ({0})".format(meta.tag))
        return EXIT_OK

    if check:
        print("installed: {0}".format(meta.tag))
        print("latest:    {0}".format(target))
        print("update available: {0}".format(target))
        return EXIT_UPDATE_AVAILABLE

    expected = download.fetch_checksums(target, fetch=fetch)
    digest = checksums.find_checksum(expected, info.asset)

    staging = paths.download
    try:
        download.download_asset(
            target,
            info.asset,
            staging,
            digest,
            downloader=downloader,
        )
        _chmod_executable(staging)

        if not paths.binary.exists():
            raise MuCliError(
                "the installed binary {0} is missing; run 'mucli install --force'".format(
                    paths.binary
                )
            )
        previous = Snapshot(tag=meta.tag, asset=meta.asset, sha256=meta.sha256)

        # Reading/copying the running binary is safe on every platform; stopping
        # first would leave the service down if the backup failed.
        shutil.copy2(str(paths.binary), str(paths.previous_binary))
        _chmod_executable(paths.previous_binary)

        manager = _manager(paths, backend)
        was_running = _running(manager)
        stopped = False
        if info.system == "Windows" and was_running:
            manager.stop()
            stopped = True

        try:
            os.replace(str(staging), str(paths.binary))
        except OSError as exc:
            # The old file normally still exists; restore it if a partial
            # replacement removed it.
            if not paths.binary.exists() and paths.previous_binary.exists():
                shutil.copy2(str(paths.previous_binary), str(paths.binary))
                _chmod_executable(paths.binary)
            if stopped:
                try:
                    manager.start()
                except MuCliError:
                    pass
            raise MuCliError(
                "could not replace {0}: {1} (is the server still running?)".format(
                    paths.binary, exc
                )
            )

        _chmod_executable(paths.binary)
        new_meta = Metadata(
            tag=target,
            asset=info.asset,
            sha256=digest,
            channel=selected_channel,
            installed_at=datetime.now(timezone.utc).isoformat(),
            previous=previous,
        )
        metadata.save(paths, new_meta)

        _restart(manager, info.system, was_running, restart, no_restart)

        if not quiet:
            print("updated tamuco server {0} -> {1}".format(meta.tag, target))
            print("  binary: {0}".format(paths.binary))
            print("  previous binary kept as: {0}".format(paths.previous_binary))
        return EXIT_OK
    finally:
        try:
            staging.unlink()
        except OSError:
            pass


def rollback(
    home: Path,
    *,
    system: Optional[str] = None,
    machine: Optional[str] = None,
    backend=None,
) -> int:
    """Swap ``server[.exe].prev`` back into place."""

    info = detect_platform(system=system, machine=machine)
    paths = make_paths(home, system=info.system)
    meta = metadata.load(paths)
    if not paths.previous_binary.exists():
        raise MuCliError(
            "no previous binary at {0}; nothing to roll back".format(
                paths.previous_binary
            )
        )

    manager = _manager(paths, backend)
    was_running = _running(manager)
    stopped = False
    if info.system == "Windows" and was_running:
        manager.stop()
        stopped = True

    swap = paths.home / (paths.binary_name + ".rollback")
    try:
        if paths.binary.exists():
            os.replace(str(paths.binary), str(swap))
        try:
            os.replace(str(paths.previous_binary), str(paths.binary))
        except OSError:
            if swap.exists():
                os.replace(str(swap), str(paths.binary))
            raise
        if swap.exists():
            os.replace(str(swap), str(paths.previous_binary))
    except OSError as exc:
        if stopped:
            try:
                manager.start()
            except MuCliError:
                pass
        raise MuCliError("rollback failed: {0}".format(exc))

    _chmod_executable(paths.binary)
    if paths.previous_binary.exists():
        _chmod_executable(paths.previous_binary)

    restored = meta.previous if meta is not None else None
    if restored is not None:
        new_tag = restored.tag
        new_asset = restored.asset or info.asset
        new_sha = restored.sha256
    else:
        new_tag = "unknown"
        new_asset = info.asset
        new_sha = checksums.sha256_file(paths.binary)

    new_meta = Metadata(
        tag=new_tag,
        asset=new_asset,
        sha256=new_sha,
        channel=meta.channel if meta is not None else "stable",
        installed_at=datetime.now(timezone.utc).isoformat(),
        previous=(
            Snapshot(tag=meta.tag, asset=meta.asset, sha256=meta.sha256)
            if meta is not None
            else None
        ),
    )
    metadata.save(paths, new_meta)

    _restart(manager, info.system, was_running, False, False)

    print("rolled back to {0}".format(new_tag))
    print("  binary: {0}".format(paths.binary))
    return EXIT_OK
