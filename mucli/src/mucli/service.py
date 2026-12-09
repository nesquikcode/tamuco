"""User-service backends: systemd (Linux), Scheduled Tasks (Windows), PID file.

Nothing here ever requires root. Only *user* services are managed:

* Linux: ``~/.config/systemd/user/mucli-server.service`` via ``systemctl --user``.
* Windows: the ``mucli-server`` Scheduled Task (``ONLOGON``, current user).
* Fallback: a detached ``python -m mucli server run`` tracked by ``server.pid``
  on Linux hosts without systemd.

macOS has no published server build, so it gets a clear error instead of a
pretend service. Tests never touch a real manager: every backend accepts an
injected ``run``/``spawn``/``kill`` callable.
"""

from __future__ import annotations

import os
import re
import shutil
import signal
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, List, Optional, Sequence

from .paths import Paths, default_home
from .util import (
    EXIT_OK,
    MuCliError,
    ServiceError,
    UnsupportedPlatformError,
    run_command,
)

SERVER_UNIT = "mucli-server.service"
SERVER_TASK = "mucli-server"
USER_UNIT_DIR = Path(".config") / "systemd" / "user"


@dataclass
class ServiceStatus:
    """A backend's view of the installed service."""

    backend: str
    installed: bool
    enabled: Optional[bool] = None
    running: Optional[bool] = None
    pid: Optional[int] = None
    detail: str = ""


def _is_custom_home(paths: Paths) -> bool:
    try:
        default = default_home(system=paths.system)
    except Exception:  # pragma: no cover - defensive
        return True
    return os.path.normcase(os.path.abspath(str(paths.home))) != os.path.normcase(
        os.path.abspath(str(default))
    )


def mucli_argv(paths: Paths, args: Sequence[str]) -> List[str]:
    """``python -m mucli [--home DIR] <args>`` for unit/task definitions."""

    argv = [sys.executable, "-m", "mucli"]
    if _is_custom_home(paths):
        argv.extend(["--home", str(paths.home)])
    argv.extend(list(args))
    return argv


def _service_argv(paths: Paths) -> List[str]:
    return mucli_argv(paths, ["server", "run"])


def _sd_escape(value: str) -> str:
    """Escape ``%`` and backslashes for a systemd unit value."""

    return value.replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%")


def sd_quote(value: str) -> str:
    """Quote one systemd ``ExecStart`` argument when needed."""

    escaped = _sd_escape(value)
    if value == "" or re.search(r"\s|[\"'\\]", value):
        return '"{0}"'.format(escaped)
    return escaped


def render_systemd_unit(paths: Paths) -> str:
    """Render the systemd user unit for the foreground server runner."""

    exec_start = " ".join(sd_quote(arg) for arg in _service_argv(paths))
    working_dir = sd_quote(str(paths.home))
    return (
        "[Unit]\n"
        "Description=mucli-managed tamuco server\n"
        "Documentation=https://github.com/nesquikcode/tamuco\n"
        "After=network-online.target\n"
        "Wants=network-online.target\n"
        "\n"
        "[Service]\n"
        "Type=simple\n"
        "WorkingDirectory={0}\n"
        "ExecStart={1}\n"
        "Restart=on-failure\n"
        "RestartSec=5\n"
        "TimeoutStopSec=20\n"
        "KillSignal=SIGTERM\n"
        "SyslogIdentifier=mucli-server\n"
        "\n"
        "[Install]\n"
        "WantedBy=default.target\n"
    ).format(working_dir, exec_start)


def _pid_from_file(paths: Paths) -> Optional[int]:
    try:
        text = paths.pid.read_text(encoding="utf-8").strip()
    except OSError:
        return None
    try:
        return int(text)
    except ValueError:
        return None


def pid_alive(pid: Optional[int]) -> bool:
    """Check whether a PID is alive without ever sending a signal on Windows."""

    if pid is None or pid <= 0:
        return False
    if os.name == "nt":
        try:
            import ctypes
            from ctypes import wintypes

            process_query_limited_information = 0x1000
            still_active = 259
            kernel32 = ctypes.windll.kernel32  # type: ignore[attr-defined]
            handle = kernel32.OpenProcess(
                process_query_limited_information, False, int(pid)
            )
            if not handle:
                return False
            code = wintypes.DWORD()
            try:
                ok = kernel32.GetExitCodeProcess(handle, ctypes.byref(code))
                return bool(ok) and code.value == still_active
            finally:
                kernel32.CloseHandle(handle)
        except Exception:
            return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False
    return True


def _current_pid(paths: Paths) -> Optional[int]:
    pid = _pid_from_file(paths)
    return pid if pid_alive(pid) else None


def _check(result, action: str) -> subprocess.CompletedProcess:
    if getattr(result, "returncode", 1) != 0:
        stderr = (getattr(result, "stderr", "") or "").strip()
        stdout = (getattr(result, "stdout", "") or "").strip()
        detail = stderr or stdout or "exit code {0}".format(result.returncode)
        raise ServiceError("{0} failed: {1}".format(action, detail))
    return result


def _ignore(result) -> None:
    return None


class ServiceBackend:
    """Common interface implemented by every backend."""

    name = "none"

    def __init__(self, paths: Paths) -> None:
        self.paths = paths

    def install(self, now: bool = False) -> None:
        raise NotImplementedError

    def uninstall(self) -> None:
        raise NotImplementedError

    def enable(self) -> None:
        raise NotImplementedError

    def disable(self) -> None:
        raise NotImplementedError

    def start(self) -> None:
        raise NotImplementedError

    def stop(self) -> None:
        raise NotImplementedError

    def restart(self) -> None:
        self.stop()
        self.start()

    def status(self) -> ServiceStatus:
        raise NotImplementedError

    def is_running(self) -> bool:
        try:
            state = self.status()
        except MuCliError:
            return False
        return bool(state.running) or pid_alive(_pid_from_file(self.paths))


class SystemdBackend(ServiceBackend):
    """systemd *user* service (no root required)."""

    name = "systemd-user"
    linger = True

    def __init__(
        self,
        paths: Paths,
        run: Optional[Callable[[Sequence[str]], object]] = None,
        unit_dir: Optional[Path] = None,
    ) -> None:
        super().__init__(paths)
        self.run = run_command if run is None else run
        if unit_dir is None:
            config_home = os.environ.get("XDG_CONFIG_HOME")
            base = Path(config_home) if config_home else Path.home() / ".config"
            unit_dir = base / "systemd" / "user"
        self.unit_dir = Path(unit_dir)

    @property
    def unit_path(self) -> Path:
        return self.unit_dir / SERVER_UNIT

    def _systemctl(self, *args: str):
        return self.run(["systemctl", "--user"] + list(args))

    def install(self, now: bool = False) -> None:
        self.unit_dir.mkdir(parents=True, exist_ok=True)
        try:
            self.unit_path.write_text(render_systemd_unit(self.paths), encoding="utf-8")
        except OSError as exc:
            raise ServiceError("could not write {0}: {1}".format(self.unit_path, exc))
        _check(self._systemctl("daemon-reload"), "systemctl --user daemon-reload")
        _check(self._systemctl("enable", SERVER_UNIT), "systemctl --user enable")
        if now:
            _check(self._systemctl("start", SERVER_UNIT), "systemctl --user start")
        if self.linger:
            user = os.environ.get("USER") or os.environ.get("LOGNAME") or ""
            if user:
                try:
                    result = self.run(["loginctl", "enable-linger", user])
                except OSError as exc:
                    result = None
                    print(
                        "warning: could not run loginctl ({0}); the user service "
                        "may not start before login".format(exc),
                        file=sys.stderr,
                    )
                if result is not None and getattr(result, "returncode", 1) != 0:
                    print(
                        "warning: could not enable lingering for {0}; the user "
                        "service may not start before login".format(user),
                        file=sys.stderr,
                    )

    def uninstall(self) -> None:
        self._systemctl("stop", SERVER_UNIT)
        self._systemctl("disable", SERVER_UNIT)
        try:
            self.unit_path.unlink()
        except FileNotFoundError:
            pass
        except OSError as exc:
            raise ServiceError("could not remove {0}: {1}".format(self.unit_path, exc))
        _check(self._systemctl("daemon-reload"), "systemctl --user daemon-reload")

    def enable(self) -> None:
        _check(self._systemctl("enable", SERVER_UNIT), "systemctl --user enable")

    def disable(self) -> None:
        _check(self._systemctl("disable", SERVER_UNIT), "systemctl --user disable")

    def start(self) -> None:
        _check(self._systemctl("start", SERVER_UNIT), "systemctl --user start")

    def stop(self) -> None:
        _check(self._systemctl("stop", SERVER_UNIT), "systemctl --user stop")

    def restart(self) -> None:
        _check(self._systemctl("restart", SERVER_UNIT), "systemctl --user restart")

    def status(self) -> ServiceStatus:
        installed = self.unit_path.exists()
        enabled: Optional[bool] = None
        running: Optional[bool] = None
        detail = "systemd user service"
        if installed:
            result = self._systemctl("is-enabled", SERVER_UNIT)
            enabled = getattr(result, "returncode", 1) == 0
            result = self._systemctl("is-active", SERVER_UNIT)
            running = getattr(result, "returncode", 1) == 0
            if not running:
                output = (getattr(result, "stdout", "") or "").strip()
                if output:
                    detail = "systemd user service ({0})".format(output)
        else:
            detail = "unit not installed"
        return ServiceStatus(
            backend=self.name,
            installed=installed,
            enabled=enabled,
            running=running,
            pid=_current_pid(self.paths),
            detail=detail,
        )


class SchtasksBackend(ServiceBackend):
    """Windows Scheduled Task scoped to the current user (``ONLOGON``)."""

    name = "schtasks"
    linger = False

    def __init__(
        self,
        paths: Paths,
        run: Optional[Callable[[Sequence[str]], object]] = None,
    ) -> None:
        super().__init__(paths)
        self.run = run_command if run is None else run

    def task_command(self, args: Sequence[str]) -> str:
        return subprocess.list2cmdline(mucli_argv(self.paths, args))

    def _run(self, *args: str):
        return self.run(["schtasks"] + list(args))

    def install(self, now: bool = False) -> None:
        _check(
            self._run(
                "/Create",
                "/TN",
                SERVER_TASK,
                "/TR",
                self.task_command(["server", "run"]),
                "/SC",
                "ONLOGON",
                "/RL",
                "LIMITED",
                "/F",
            ),
            "schtasks /Create",
        )
        if now:
            self.start()

    def uninstall(self) -> None:
        self.stop()
        self._run("/Delete", "/TN", SERVER_TASK, "/F")

    def enable(self) -> None:
        _check(
            self._run("/Change", "/TN", SERVER_TASK, "/ENABLE"),
            "schtasks /Change /ENABLE",
        )

    def disable(self) -> None:
        _check(
            self._run("/Change", "/TN", SERVER_TASK, "/DISABLE"),
            "schtasks /Change /DISABLE",
        )

    def start(self) -> None:
        _check(self._run("/Run", "/TN", SERVER_TASK), "schtasks /Run")

    def stop(self) -> None:
        # End the task, then kill the tree using the PID the runner recorded:
        # /End alone can leave the server process orphaned.
        self._run("/End", "/TN", SERVER_TASK)
        pid = _current_pid(self.paths)
        if pid is not None:
            self.run(["taskkill", "/PID", str(pid), "/T", "/F"])

    def restart(self) -> None:
        self.stop()
        self.start()

    def status(self) -> ServiceStatus:
        result = self._run("/Query", "/TN", SERVER_TASK, "/FO", "LIST", "/V")
        installed = getattr(result, "returncode", 1) == 0
        running: Optional[bool] = None
        enabled: Optional[bool] = None
        detail = "scheduled task"
        if installed:
            output = getattr(result, "stdout", "") or ""
            for line in output.splitlines():
                key, _, value = line.partition(":")
                key = key.strip().lower()
                value = value.strip()
                if key == "status":
                    running = value.lower() == "running"
                elif key == "scheduled task state":
                    enabled = value.lower() == "enabled"
            detail = "scheduled task installed"
        else:
            detail = "scheduled task not installed"
        return ServiceStatus(
            backend=self.name,
            installed=installed,
            enabled=enabled,
            running=running,
            pid=_current_pid(self.paths),
            detail=detail,
        )


def _spawn_detached(argv: Sequence[str], cwd: Path) -> object:
    kwargs = {
        "cwd": str(cwd),
        "stdin": subprocess.DEVNULL,
        "stdout": subprocess.DEVNULL,
        "stderr": subprocess.DEVNULL,
    }
    if os.name == "nt":
        kwargs["creationflags"] = (
            getattr(subprocess, "DETACHED_PROCESS", 0x00000008)
            | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0x00000200)
        )
    else:
        kwargs["start_new_session"] = True
    return subprocess.Popen(list(argv), **kwargs)


def _terminate_pid(pid: int, run: Callable[[Sequence[str]], object]) -> None:
    if os.name == "nt":
        run(["taskkill", "/PID", str(pid), "/T", "/F"])
        return
    try:
        os.kill(pid, signal.SIGTERM)
    except ProcessLookupError:
        pass


class PidFileBackend(ServiceBackend):
    """Detached-process fallback for Linux hosts without systemd."""

    name = "pid-file"

    def __init__(
        self,
        paths: Paths,
        run: Optional[Callable[[Sequence[str]], object]] = None,
        spawn: Optional[Callable[[Sequence[str], Path], object]] = None,
        kill: Optional[Callable[[int, Callable], None]] = None,
    ) -> None:
        super().__init__(paths)
        self.run = run_command if run is None else run
        self.spawn = _spawn_detached if spawn is None else spawn
        self.kill = _terminate_pid if kill is None else kill

    def install(self, now: bool = False) -> None:
        if not self.paths.binary.exists():
            raise ServiceError(
                "the server binary is not installed; run 'mucli install' first"
            )
        print(
            "no systemd user manager found; using the PID-file fallback "
            "(no auto-start at login)"
        )
        if now:
            self.start()

    def uninstall(self) -> None:
        self.stop()
        try:
            self.paths.pid.unlink()
        except OSError:
            pass

    def _unsupported(self, what: str) -> None:
        raise ServiceError(
            "{0} is not available without systemd; install systemd or use "
            "'mucli service install --now'".format(what)
        )

    def enable(self) -> None:
        self._unsupported("enabling auto-start")

    def disable(self) -> None:
        self._unsupported("disabling auto-start")

    def start(self) -> None:
        pid = _current_pid(self.paths)
        if pid is not None:
            print("server already running (PID {0})".format(pid))
            return
        if not self.paths.binary.exists():
            raise ServiceError(
                "the server binary is not installed; run 'mucli install' first"
            )
        self.paths.home.mkdir(parents=True, exist_ok=True)
        self.spawn(_service_argv(self.paths), self.paths.home)
        print("started server in the background; see {0}".format(self.paths.log))

    def stop(self) -> None:
        pid = _current_pid(self.paths)
        if pid is None:
            try:
                self.paths.pid.unlink()
            except OSError:
                pass
            return
        self.kill(pid, self.run)
        deadline = time.time() + 5.0
        while time.time() < deadline and pid_alive(pid):
            time.sleep(0.1)
        try:
            self.paths.pid.unlink()
        except OSError:
            pass

    def restart(self) -> None:
        self.stop()
        self.start()

    def status(self) -> ServiceStatus:
        pid = _current_pid(self.paths)
        return ServiceStatus(
            backend=self.name,
            installed=self.paths.binary.exists(),
            enabled=False,
            running=pid is not None,
            pid=pid,
            detail="PID-file fallback (no systemd user manager)",
        )


def detect_backend(
    paths: Paths,
    system: Optional[str] = None,
    which: Callable[[str], Optional[str]] = shutil.which,
) -> ServiceBackend:
    """Pick the service backend available on this host."""

    host = paths.system if system is None else system
    if host == "Windows":
        return SchtasksBackend(paths)
    if host == "Linux":
        if which("systemctl"):
            return SystemdBackend(paths)
        return PidFileBackend(paths)
    raise UnsupportedPlatformError(
        "no tamuco server service backend for {0}; supported platforms are "
        "Windows x86_64 and Linux x86_64".format(host)
    )


def describe(state: ServiceStatus) -> str:
    """One-line backend state for ``status`` output."""

    if not state.installed:
        return "{0}: not installed".format(state.backend)
    parts = [state.backend, "installed"]
    if state.enabled is not None:
        parts.append("enabled" if state.enabled else "disabled")
    if state.running is not None:
        parts.append("running" if state.running else "stopped")
    return ", ".join(parts)


def install(paths: Paths, now: bool = False, backend: Optional[ServiceBackend] = None) -> int:
    manager = detect_backend(paths) if backend is None else backend
    manager.install(now=now)
    print("service installed with backend {0}".format(manager.name))
    if not now:
        print("start it with: mucli service start")
    return EXIT_OK


def uninstall(paths: Paths, backend: Optional[ServiceBackend] = None) -> int:
    manager = detect_backend(paths) if backend is None else backend
    manager.uninstall()
    print("service removed ({0})".format(manager.name))
    return EXIT_OK


def manage(
    action: str,
    paths: Paths,
    backend: Optional[ServiceBackend] = None,
    *,
    lines: int = 50,
    follow: bool = False,
    sleep: Callable[[float], None] = time.sleep,
) -> int:
    """Dispatch ``enable/disable/start/stop/restart/status/logs``."""

    manager = detect_backend(paths) if backend is None else backend
    if action == "enable":
        manager.enable()
        print("auto-start enabled ({0})".format(manager.name))
    elif action == "disable":
        manager.disable()
        print("auto-start disabled ({0})".format(manager.name))
    elif action == "start":
        manager.start()
        print("service started ({0})".format(manager.name))
    elif action == "stop":
        manager.stop()
        print("service stopped ({0})".format(manager.name))
    elif action == "restart":
        manager.restart()
        print("service restarted ({0})".format(manager.name))
    elif action == "status":
        state = manager.status()
        print("backend: {0}".format(state.backend))
        print("installed: {0}".format("yes" if state.installed else "no"))
        if state.enabled is not None:
            print("enabled: {0}".format("yes" if state.enabled else "no"))
        if state.running is not None:
            print("running: {0}".format("yes" if state.running else "no"))
        if state.pid:
            print("pid: {0}".format(state.pid))
        if state.detail:
            print("detail: {0}".format(state.detail))
    elif action == "logs":
        return _logs(paths, lines=lines, follow=follow, sleep=sleep)
    else:  # pragma: no cover - argparse prevents this
        raise ServiceError("unknown service action {0!r}".format(action))
    return EXIT_OK


def _logs(
    paths: Paths,
    lines: int,
    follow: bool,
    sleep: Callable[[float], None],
) -> int:
    """Tail ``mucli.log`` (the runner appends server stdout/stderr there)."""

    if not paths.log.exists():
        raise ServiceError(
            "{0} does not exist yet; start the service first".format(paths.log)
        )
    with paths.log.open("r", encoding="utf-8", errors="replace") as handle:
        content = handle.readlines()
        for line in content[-lines:] if lines > 0 else content:
            print(line.rstrip("\r\n"))
        if not follow:
            return EXIT_OK
        try:
            while True:
                line = handle.readline()
                if line:
                    print(line.rstrip("\r\n"), flush=True)
                else:
                    sleep(1.0)
        except KeyboardInterrupt:
            return EXIT_OK
