"""The ``mucli.json`` install metadata file.

The file records which release is installed in a home directory so ``update``,
``rollback`` and ``status`` do not have to inspect the binary. ``previous``
keeps the tag/hash of the binary preserved as ``server[.exe].prev``.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Dict, Optional

from .paths import Paths
from .util import MuCliError, atomic_write_text, read_json, print_json

SCHEMA = 1


@dataclass
class Snapshot:
    """A release identity recorded in metadata."""

    tag: str
    asset: str
    sha256: str

    def to_dict(self) -> Dict[str, str]:
        return {"tag": self.tag, "asset": self.asset, "sha256": self.sha256}

    @classmethod
    def from_dict(cls, data: Any) -> "Snapshot":
        if not isinstance(data, dict):
            raise MuCliError("metadata has an invalid previous-release entry")
        return cls(
            tag=str(data.get("tag", "")),
            asset=str(data.get("asset", "")),
            sha256=str(data.get("sha256", "")),
        )


@dataclass
class Metadata:
    """Contents of ``mucli-home/mucli.json``."""

    tag: str
    asset: str
    sha256: str
    channel: str = "stable"
    installed_at: str = field(
        default_factory=lambda: datetime.now(timezone.utc).isoformat()
    )
    previous: Optional[Snapshot] = None

    def to_dict(self) -> Dict[str, Any]:
        data: Dict[str, Any] = {
            "schema": SCHEMA,
            "tag": self.tag,
            "asset": self.asset,
            "sha256": self.sha256,
            "channel": self.channel,
            "installed_at": self.installed_at,
        }
        if self.previous is not None:
            data["previous"] = self.previous.to_dict()
        return data

    @classmethod
    def from_dict(cls, data: Any) -> "Metadata":
        if not isinstance(data, dict):
            raise MuCliError("mucli.json must contain a JSON object")
        tag = data.get("tag")
        asset = data.get("asset")
        sha256 = data.get("sha256")
        if not isinstance(tag, str) or not tag:
            raise MuCliError("mucli.json is missing a valid 'tag'")
        if not isinstance(asset, str) or not asset:
            raise MuCliError("mucli.json is missing a valid 'asset'")
        if not isinstance(sha256, str):
            raise MuCliError("mucli.json is missing a valid 'sha256'")
        previous = None
        if data.get("previous") is not None:
            previous = Snapshot.from_dict(data["previous"])
        return cls(
            tag=tag,
            asset=asset,
            sha256=sha256,
            channel=str(data.get("channel", "stable")),
            installed_at=str(data.get("installed_at", "")),
            previous=previous,
        )


def load(paths: Paths) -> Optional[Metadata]:
    """Load metadata, or ``None`` when the home has no install."""

    path = paths.metadata
    if not path.exists():
        return None
    return Metadata.from_dict(read_json(path))


def save(paths: Paths, metadata: Metadata) -> None:
    """Atomically write ``mucli.json``."""

    atomic_write_text(paths.metadata, print_json(metadata.to_dict()))


def is_installed(paths: Paths) -> bool:
    """True when either metadata or the binary exists."""

    return paths.metadata.exists() or paths.binary.exists()
