"""Read, validate and atomically edit ``remuco-server.config``.

Only mucli's home config is touched. The server itself reads the file when it
starts, so edits are plain JSON with no secrets. Unknown keys written by newer
server versions are preserved.
"""

from __future__ import annotations

from pathlib import Path
from typing import Any, Dict, Mapping

from .paths import Paths
from .util import MuCliError, UsageError, atomic_write_text, print_json, read_json

DEFAULT_HOST = "0.0.0.0"
DEFAULT_PORT = 8080
DEFAULT_PLUGINS_DIR = "plugins"
EDITABLE_KEYS = ("host", "port", "plugins_dir")


def default_config() -> Dict[str, Any]:
    """The server's first-start defaults (``ServerConfig::load_or_default``)."""

    return {
        "host": DEFAULT_HOST,
        "port": DEFAULT_PORT,
        "plugins_dir": DEFAULT_PLUGINS_DIR,
    }


def _read_object(path: Path) -> Dict[str, Any]:
    data = read_json(path)
    if not isinstance(data, dict):
        raise MuCliError("{0} must contain a JSON object".format(path))
    return dict(data)


def load(paths: Paths) -> Dict[str, Any]:
    """Load the config, raising a friendly error when it is malformed."""

    return _read_object(paths.config)


def load_or_default(paths: Paths) -> Dict[str, Any]:
    """Load the config or return defaults without writing anything."""

    if not paths.config.exists():
        return default_config()
    return load(paths)


def validate(config: Mapping[str, Any]) -> Dict[str, Any]:
    """Validate and normalize the editable keys.

    Returns a shallow copy with ``port`` as an int. Unknown keys pass through.
    """

    result = dict(config)
    host = result.get("host")
    if not isinstance(host, str) or not host.strip():
        raise UsageError("config key 'host' must be a non-empty string")

    port = result.get("port")
    if isinstance(port, bool):
        raise UsageError("config key 'port' must be an integer between 1 and 65535")
    if isinstance(port, str):
        try:
            port = int(port, 10)
        except ValueError:
            raise UsageError(
                "config key 'port' must be an integer between 1 and 65535"
            )
    if not isinstance(port, int):
        raise UsageError("config key 'port' must be an integer between 1 and 65535")
    if port < 1 or port > 65535:
        raise UsageError("config key 'port' must be between 1 and 65535")
    result["port"] = port

    plugins_dir = result.get("plugins_dir")
    if not isinstance(plugins_dir, str) or not plugins_dir.strip():
        raise UsageError("config key 'plugins_dir' must be a non-empty string")
    # Relative paths are intentional: the server resolves them against its CWD.
    result["plugins_dir"] = plugins_dir

    return result


def save(paths: Paths, config: Mapping[str, Any]) -> Dict[str, Any]:
    """Validate and atomically write the config file."""

    normalized = validate(config)
    atomic_write_text(paths.config, print_json(normalized))
    return normalized


def init(paths: Paths, force: bool = False) -> Dict[str, Any]:
    """Create the default config, refusing to overwrite unless ``force``."""

    if paths.config.exists() and not force:
        raise MuCliError(
            "{0} already exists; use --force to overwrite it".format(paths.config)
        )
    return save(paths, default_config())


def ensure(paths: Paths) -> bool:
    """Create the default config when missing. Returns True if written."""

    if paths.config.exists():
        return False
    save(paths, default_config())
    return True


def get_key(paths: Paths, key: str) -> Any:
    """Read one editable key from the config."""

    if key not in EDITABLE_KEYS:
        raise UsageError(
            "unknown config key {0!r}; expected one of: {1}".format(
                key, ", ".join(EDITABLE_KEYS)
            )
        )
    config = load_or_default(paths)
    return config.get(key, default_config()[key])


def set_key(paths: Paths, key: str, value: str) -> Dict[str, Any]:
    """Validate and set one key, preserving unknown JSON keys."""

    if key not in EDITABLE_KEYS:
        raise UsageError(
            "unknown config key {0!r}; expected one of: {1}".format(
                key, ", ".join(EDITABLE_KEYS)
            )
        )
    config = load_or_default(paths)
    if key == "port":
        try:
            parsed = int(value, 10)
        except ValueError:
            raise UsageError("port must be an integer between 1 and 65535")
        if parsed < 1 or parsed > 65535:
            raise UsageError("port must be between 1 and 65535")
        config[key] = parsed
    elif key == "host":
        if not value.strip():
            raise UsageError("host must be a non-empty string")
        config[key] = value
    else:
        if not value.strip():
            raise UsageError("plugins_dir must be a non-empty string")
        config[key] = value
    return save(paths, config)


def show(paths: Paths) -> Dict[str, Any]:
    """Return the current config (or defaults when the file is absent)."""

    return load_or_default(paths)


def format_endpoint(config: Mapping[str, Any]) -> str:
    """``host:port`` for status output."""

    host = config.get("host", DEFAULT_HOST)
    port = config.get("port", DEFAULT_PORT)
    if str(host).startswith(":") or ":" in str(host):
        return "[{0}]:{1}".format(host, port)
    return "{0}:{1}".format(host, port)


def binary_path_display(paths: Paths) -> str:
    return str(paths.binary)
