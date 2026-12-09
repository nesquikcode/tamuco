"""Scheduled auto-update definitions.

Linux uses a systemd *user* timer pair::

    mucli-update.service  (Type=oneshot: mucli update --quiet --restart)
    mucli-update.timer    (OnBootSec=5min, OnUnitActiveSec=<interval>)

Windows uses the ``mucli-update`` Scheduled Task with MINUTE/HOURLY/DAILY
arguments chosen to be valid for Task Scheduler. Hosts without a scheduler
(macOS, Linux without systemd) get a clear unsupported error.
"""

from __future__ import annotations

import math
import re
import shutil
from pathlib import Path
from typing import Callable, List, Optional, Sequence

from .paths import Paths
from .service import mucli_argv, sd_quote
from .util import (
    EXIT_OK,
    ServiceError,
    UnsupportedPlatformError,
    UsageError,
    run_command,
)

UPDATE_SERVICE = "mucli-update.service"
UPDATE_TIMER = "mucli-update.timer"
UPDATE_TASK = "mucli-update"
DEFAULT_INTERVAL = "6h"
MIN_INTERVAL_SECONDS = 60

_INTERVAL_RE = re.compile(r"^\s*(\d+)\s*([smhd]?)\s*$", re.IGNORECASE)


def parse_interval(text: str) -> int:
    """Parse ``6h``/``30m``/``1d``/``90s`` into seconds."""

    match = _INTERVAL_RE.match(text or "")
    if not match:
        raise UsageError(
            "invalid interval {0!r}; use a value such as 30m, 6h or 1d".format(text)
        )
    value = int(match.group(1))
    unit = (match.group(2) or "s").lower()
    multiplier = {"s": 1, "m": 60, "h": 3600, "d": 86400}[unit]
    seconds = value * multiplier
    if seconds < MIN_INTERVAL_SECONDS:
        raise UsageError("the auto-update interval must be at least 60 seconds")
    return seconds


def format_systemd_interval(seconds: int) -> str:
    """Format an interval for ``OnUnitActiveSec=``."""

    if seconds % 3600 == 0:
        return "{0}h".format(seconds // 3600)
    if seconds % 60 == 0:
        return "{0}min".format(seconds // 60)
    return "{0}s".format(seconds)


def schtasks_schedule(seconds: int) -> List[str]:
    """Return valid ``schtasks /SC`` arguments for an interval.

    Task Scheduler has no generic "every N seconds" schedule, so:

    * whole hours below a day -> ``HOURLY /MO n``
    * anything else below a day -> ``MINUTE /MO n``
    * a day or more -> ``DAILY /MO <days> /ST 03:00``
    """

    if seconds < MIN_INTERVAL_SECONDS:
        raise UsageError("the auto-update interval must be at least 60 seconds")
    if seconds % 60 != 0:
        raise UsageError(
            "Task Scheduler needs a whole number of minutes; use an interval "
            "such as 30m, 6h or 1d"
        )
    minutes = seconds // 60
    hours = minutes // 60
    if minutes % 60 == 0 and hours < 24:
        return ["/SC", "HOURLY", "/MO", str(hours)]
    if minutes < 24 * 60:
        return ["/SC", "MINUTE", "/MO", str(minutes)]
    days = int(math.ceil(seconds / 86400.0))
    return ["/SC", "DAILY", "/MO", str(days), "/ST", "03:00"]


def _update_args(channel: Optional[str]) -> List[str]:
    args = ["update", "--quiet", "--restart"]
    if channel:
        args.extend(["--channel", channel])
    return args


def render_update_service(paths: Paths, channel: Optional[str] = None) -> str:
    """Render the systemd oneshot unit that runs the updater."""

    exec_start = " ".join(sd_quote(arg) for arg in mucli_argv(paths, _update_args(channel)))
    return (
        "[Unit]\n"
        "Description=mucli auto-update for the tamuco server\n"
        "Documentation=https://github.com/nesquikcode/tamuco\n"
        "After=network-online.target\n"
        "Wants=network-online.target\n"
        "\n"
        "[Service]\n"
        "Type=oneshot\n"
        "ExecStart={0}\n"
        "Nice=10\n"
    ).format(exec_start)


def render_update_timer(seconds: int) -> str:
    """Render the systemd timer that drives the updater unit."""

    return (
        "[Unit]\n"
        "Description=mucli auto-update timer for the tamuco server\n"
        "\n"
        "[Timer]\n"
        "OnBootSec=5min\n"
        "OnUnitActiveSec={0}\n"
        "\n"
        "[Install]\n"
        "WantedBy=timers.target\n"
    ).format(format_systemd_interval(seconds))


def _user_unit_dir(environ=None) -> Path:
    import os

    env = os.environ if environ is None else environ
    config_home = env.get("XDG_CONFIG_HOME")
    base = Path(config_home) if config_home else Path.home() / ".config"
    return base / "systemd" / "user"


def _check(result, action: str) -> None:
    if getattr(result, "returncode", 1) != 0:
        details = (getattr(result, "stderr", "") or "").strip()
        if not details:
            details = (getattr(result, "stdout", "") or "").strip()
        if not details:
            details = "exit code {0}".format(result.returncode)
        raise ServiceError("{0} failed: {1}".format(action, details))


def _systemd(
    paths: Paths,
    seconds: int,
    channel: Optional[str],
    run: Callable[[Sequence[str]], object],
    unit_dir: Optional[Path],
) -> int:
    directory = _user_unit_dir() if unit_dir is None else Path(unit_dir)
    directory.mkdir(parents=True, exist_ok=True)
    (directory / UPDATE_SERVICE).write_text(
        render_update_service(paths, channel), encoding="utf-8"
    )
    (directory / UPDATE_TIMER).write_text(render_update_timer(seconds), encoding="utf-8")
    _check(run(["systemctl", "--user", "daemon-reload"]), "systemctl --user daemon-reload")
    _check(
        run(["systemctl", "--user", "enable", "--now", UPDATE_TIMER]),
        "systemctl --user enable --now {0}".format(UPDATE_TIMER),
    )
    print("auto-update enabled every {0} (systemd timer)".format(
        format_systemd_interval(seconds)
    ))
    return EXIT_OK


def _schtasks_command(paths: Paths, channel: Optional[str]) -> str:
    import subprocess

    return subprocess.list2cmdline(mucli_argv(paths, _update_args(channel)))


def _windows(
    paths: Paths,
    seconds: int,
    channel: Optional[str],
    run: Callable[[Sequence[str]], object],
) -> int:
    argv = [
        "schtasks",
        "/Create",
        "/TN",
        UPDATE_TASK,
        "/TR",
        _schtasks_command(paths, channel),
    ] + schtasks_schedule(seconds) + ["/F"]
    _check(run(argv), "schtasks /Create {0}".format(UPDATE_TASK))
    print("auto-update enabled every {0} (Scheduled Task {1})".format(
        format_systemd_interval(seconds), UPDATE_TASK
    ))
    return EXIT_OK


def enable(
    paths: Paths,
    interval: str = DEFAULT_INTERVAL,
    channel: Optional[str] = None,
    *,
    system: Optional[str] = None,
    run: Optional[Callable[[Sequence[str]], object]] = None,
    unit_dir: Optional[Path] = None,
) -> int:
    """Create/refresh the scheduler entry. Idempotent."""

    seconds = parse_interval(interval)
    host = paths.system if system is None else system
    run_impl = run_command if run is None else run
    if host == "Windows":
        return _windows(paths, seconds, channel, run_impl)
    if host == "Linux":
        if shutil.which("systemctl") is None:
            raise UnsupportedPlatformError(
                "auto-update needs a scheduler; systemd was not found. "
                "Use 'mucli update' manually or install systemd."
            )
        return _systemd(paths, seconds, channel, run_impl, unit_dir)
    raise UnsupportedPlatformError(
        "auto-update is not available on {0}; supported platforms are Windows "
        "x86_64 and Linux x86_64".format(host)
    )


def disable(
    paths: Paths,
    *,
    system: Optional[str] = None,
    run: Optional[Callable[[Sequence[str]], object]] = None,
    unit_dir: Optional[Path] = None,
) -> int:
    """Remove/disable the scheduler entry."""

    host = paths.system if system is None else system
    run_impl = run_command if run is None else run
    if host == "Windows":
        _check(
            run_impl(["schtasks", "/Change", "/TN", UPDATE_TASK, "/DISABLE"]),
            "schtasks /Change /DISABLE {0}".format(UPDATE_TASK),
        )
        print("auto-update disabled (Scheduled Task {0})".format(UPDATE_TASK))
        return EXIT_OK
    if host == "Linux":
        if shutil.which("systemctl") is None:
            raise UnsupportedPlatformError(
                "auto-update needs a scheduler; systemd was not found"
            )
        result = run_impl(["systemctl", "--user", "disable", "--now", UPDATE_TIMER])
        if getattr(result, "returncode", 0) != 0:
            # The timer may already be gone; removing stale unit files is fine.
            pass
        directory = _user_unit_dir() if unit_dir is None else Path(unit_dir)
        for name in (UPDATE_TIMER, UPDATE_SERVICE):
            try:
                (directory / name).unlink()
            except FileNotFoundError:
                pass
        run_impl(["systemctl", "--user", "daemon-reload"])
        print("auto-update disabled")
        return EXIT_OK
    raise UnsupportedPlatformError(
        "auto-update is not available on {0}".format(host)
    )


def status(
    paths: Paths,
    *,
    system: Optional[str] = None,
    run: Optional[Callable[[Sequence[str]], object]] = None,
    unit_dir: Optional[Path] = None,
) -> int:
    """Print whether the scheduler entry exists and is enabled."""

    host = paths.system if system is None else system
    run_impl = run_command if run is None else run
    if host == "Windows":
        result = run_impl(["schtasks", "/Query", "/TN", UPDATE_TASK, "/FO", "LIST"])
        installed = getattr(result, "returncode", 1) == 0
        print("auto-update: {0} (Scheduled Task {1})".format(
            "installed" if installed else "not installed", UPDATE_TASK
        ))
        return EXIT_OK
    if host == "Linux":
        directory = _user_unit_dir() if unit_dir is None else Path(unit_dir)
        service_path = directory / UPDATE_SERVICE
        timer_path = directory / UPDATE_TIMER
        installed = service_path.exists() and timer_path.exists()
        enabled = None
        if shutil.which("systemctl") is not None:
            result = run_impl(["systemctl", "--user", "is-enabled", UPDATE_TIMER])
            enabled = getattr(result, "returncode", 1) == 0
        print("auto-update: {0}".format("installed" if installed else "not installed"))
        if enabled is not None:
            print("enabled: {0}".format("yes" if enabled else "no"))
        return EXIT_OK
    raise UnsupportedPlatformError(
        "auto-update is not available on {0}".format(host)
    )
