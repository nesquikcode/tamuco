"""Read-only one-screen status summary."""

from __future__ import annotations

import socket
from typing import Callable, List, Optional, Tuple

from . import config, download, metadata, release, service
from .paths import Paths
from .util import MuCliError, format_bytes


def _health(host: str, port: int, timeout: float = 1.0) -> bool:
    target = host
    if target in ("0.0.0.0", "*", ""):
        target = "127.0.0.1"
    elif target == "::":
        target = "::1"
    try:
        connection = socket.create_connection((target, port), timeout=timeout)
    except OSError:
        return False
    try:
        connection.close()
    except OSError:
        pass
    return True


def _short(text: str, limit: int = 12) -> str:
    return text if len(text) <= limit else text[: limit - 1] + "…"


def collect(
    paths: Paths,
    *,
    fetch: Optional[Callable[[str], str]] = None,
    backend=None,
    check_health: bool = True,
    timeout: float = 1.0,
) -> List[Tuple[str, str]]:
    """Build the status rows without writing anything."""

    rows: List[Tuple[str, str]] = []
    rows.append(("home", str(paths.home)))

    meta = None
    metadata_error = None
    try:
        meta = metadata.load(paths)
    except MuCliError as exc:
        metadata_error = str(exc)
    if metadata_error:
        rows.append(("installed", "metadata error: {0}".format(metadata_error)))
    elif meta is None:
        rows.append(("installed", "not installed (run 'mucli install')"))
    else:
        rows.append(
            (
                "installed",
                "{0}  channel {1}  sha256 {2}".format(
                    meta.tag, meta.channel, _short(meta.sha256)
                ),
            )
        )

    if paths.binary.exists():
        try:
            size = format_bytes(paths.binary.stat().st_size)
        except OSError:
            size = "unknown size"
        rows.append(("binary", "{0}  ({1})".format(paths.binary, size)))
    else:
        rows.append(("binary", "{0} (missing)".format(paths.binary)))

    try:
        server_config = config.load_or_default(paths)
        endpoint = config.format_endpoint(server_config)
        rows.append(("config", "{0}  ({1})".format(paths.config, endpoint)))
    except MuCliError as exc:
        endpoint = ""
        rows.append(("config", "error: {0}".format(exc)))

    try:
        manager = backend if backend is not None else service.detect_backend(paths)
        state = manager.status()
        rows.append(("service", service.describe(state)))
        pid = state.pid
        if pid is not None:
            rows.append(("process", "PID {0}".format(pid)))
    except MuCliError as exc:
        rows.append(("service", "unavailable: {0}".format(exc)))
        pid = None

    if check_health and endpoint:
        host = str(server_config.get("host", config.DEFAULT_HOST))
        try:
            port = int(server_config.get("port", config.DEFAULT_PORT))
        except (TypeError, ValueError):
            port = config.DEFAULT_PORT
        ok = _health(host, port, timeout=timeout)
        rows.append(
            (
                "health",
                "listening on {0}".format(config.format_endpoint(server_config))
                if ok
                else "not accepting connections on {0}".format(
                    config.format_endpoint(server_config)
                ),
            )
        )

    if meta is not None:
        latest = None
        try:
            fetch_impl = (
                fetch
                if fetch is not None
                else (lambda url: download.fetch_text(url, timeout=5.0))
            )
            tags = release.fetch_tags(fetch=fetch_impl)
            latest = release.select_tag(tags, meta.channel or "stable")
        except MuCliError:
            latest = None
        if latest is None:
            rows.append(("latest", "unknown (offline or feed unavailable)"))
        elif latest == meta.tag:
            rows.append(("latest", "{0} (up to date)".format(latest)))
        else:
            rows.append(("latest", "{0} (update available)".format(latest)))

    return rows


def format_rows(rows: List[Tuple[str, str]]) -> str:
    width = max([len(label) for label, _ in rows] + [0])
    return "\n".join("{0}: {1}".format(label.ljust(width), value) for label, value in rows)


def print_status(rows: List[Tuple[str, str]]) -> None:
    print(format_rows(rows))
