"""Install-home resolution and the paths mucli manages inside it.

The tamuco server is entirely working-directory relative: it reads
``./remuco-server.config``, ``./remuco-server.data``, ``./remuco-server.key``
and writes ``./files``, ``./plugins``. mucli therefore installs the binary in a
single home directory and always starts it with that directory as the CWD.

Defaults:

* Windows: ``%LOCALAPPDATA%\\mucli\\server``
* Linux:   ``$XDG_DATA_HOME/mucli/server`` or ``~/.local/share/mucli/server``
* macOS:   ``~/Library/Application Support/mucli/server`` (home resolution only;
  no server build is published for macOS)

``--home`` wins over ``MUCLI_HOME``, which wins over the platform default.
"""

from __future__ import annotations

import os
import platform
from dataclasses import dataclass
from pathlib import Path
from typing import Mapping, Optional

from .util import MuCliError

METADATA_NAME = "mucli.json"
CONFIG_NAME = "remuco-server.config"
DATA_NAME = "remuco-server.data"
LOG_NAME = "mucli.log"
PID_NAME = "server.pid"
PLUGINS_DIR_NAME = "plugins"
FILES_DIR_NAME = "files"
PREV_SUFFIX = ".prev"
DOWNLOAD_SUFFIX = ".download"


def _user_home(environ: Mapping[str, str]) -> Path:
    """Best-effort user home that also works with a fake environment in tests."""

    value = environ.get("USERPROFILE") or environ.get("HOME")
    if value:
        return Path(value)
    return Path.home()


def default_home(
    environ: Optional[Mapping[str, str]] = None,
    system: Optional[str] = None,
) -> Path:
    """Return the default install home for the host (without creating it)."""

    env = os.environ if environ is None else environ
    host = platform.system() if system is None else system
    home = _user_home(env)

    if host == "Windows":
        local = env.get("LOCALAPPDATA")
        base = Path(local) if local else home / "AppData" / "Local"
        return base / "mucli" / "server"
    if host == "Darwin":
        return home / "Library" / "Application Support" / "mucli" / "server"

    xdg = env.get("XDG_DATA_HOME")
    base = Path(xdg) if xdg else home / ".local" / "share"
    return base / "mucli" / "server"


def resolve_home(
    flag: Optional[str] = None,
    environ: Optional[Mapping[str, str]] = None,
    system: Optional[str] = None,
    create: bool = True,
) -> Path:
    """Resolve the install home using flag > ``MUCLI_HOME`` > default.

    Parent directories are created unless ``create=False`` (used by read-only
    commands such as ``status`` so it never mutates the filesystem).
    """

    env = os.environ if environ is None else environ
    if flag:
        raw = flag
    elif env.get("MUCLI_HOME"):
        raw = env["MUCLI_HOME"]
    else:
        raw = str(default_home(environ=env, system=system))

    path = Path(os.path.expanduser(raw))
    path = Path(os.path.abspath(str(path)))
    if create:
        try:
            path.mkdir(parents=True, exist_ok=True)
        except OSError as exc:
            raise MuCliError(
                "could not create mucli home {0}: {1}".format(path, exc)
            )
    return path


@dataclass(frozen=True)
class Paths:
    """All files mucli reads or writes for one install home."""

    home: Path
    system: str
    binary_name: str

    @property
    def binary(self) -> Path:
        return self.home / self.binary_name

    @property
    def download(self) -> Path:
        return self.home / (self.binary_name + DOWNLOAD_SUFFIX)

    @property
    def previous_binary(self) -> Path:
        return self.home / (self.binary_name + PREV_SUFFIX)

    @property
    def metadata(self) -> Path:
        return self.home / METADATA_NAME

    @property
    def config(self) -> Path:
        return self.home / CONFIG_NAME

    @property
    def data(self) -> Path:
        return self.home / DATA_NAME

    @property
    def log(self) -> Path:
        return self.home / LOG_NAME

    @property
    def pid(self) -> Path:
        return self.home / PID_NAME

    @property
    def plugins(self) -> Path:
        return self.home / PLUGINS_DIR_NAME

    @property
    def files(self) -> Path:
        return self.home / FILES_DIR_NAME

    @property
    def key_file(self) -> Path:
        return self.home / "remuco-server.key"

    @property
    def master_file(self) -> Path:
        return self.home / "remuco-server.master"


def make_paths(home: Path, system: Optional[str] = None) -> Paths:
    """Build the managed path set for ``home``.

    The binary name follows the *host* OS, so a Linux test process pointed at a
    Windows home still resolves ``server.exe`` when asked to.
    """

    host = platform.system() if system is None else system
    binary_name = "server.exe" if host == "Windows" else "server"
    return Paths(home=Path(home), system=host, binary_name=binary_name)
