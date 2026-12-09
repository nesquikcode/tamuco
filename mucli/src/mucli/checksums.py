"""Parse SHA256SUMS.txt and verify downloaded files.

Release checksum files are produced by ``sha256sum`` and look like::

    9f2c...  ./server
    1a3b...  ./server.exe
    abcd...  ./tamuco-arm64-v8a.apk

CRLF line endings and the ``./`` prefix are tolerated. The checksum file is
required: an asset without a matching entry is rejected before installation.
"""

from __future__ import annotations

import hashlib
import re
from pathlib import Path
from typing import Dict, List, Mapping, Optional

from .util import ChecksumError

_HASH_RE = re.compile(r"^[0-9a-fA-F]{64}$")


def normalize_asset_name(name: str) -> str:
    """Normalize a checksum path or asset name for matching."""

    value = name.strip().replace("\\", "/")
    while value.startswith("./"):
        value = value[2:]
    return value


def parse_checksums(text: str) -> Dict[str, str]:
    """Parse a ``SHA256SUMS.txt`` body into ``{normalized path: lowercase hash}``.

    Malformed lines are ignored; the caller rejects an asset that has no entry.
    """

    sums: Dict[str, str] = {}
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            continue
        digest, path = parts
        if not _HASH_RE.match(digest):
            continue
        name = normalize_asset_name(path.lstrip("*"))
        if not name:
            continue
        sums[name] = digest.lower()
    return sums


def find_checksum(sums: Mapping[str, str], asset: str) -> str:
    """Return the checksum for ``asset`` or raise :class:`ChecksumError`."""

    wanted = normalize_asset_name(asset)
    if wanted in sums:
        return sums[wanted]
    if wanted.startswith("./") and wanted[2:] in sums:
        return sums[wanted[2:]]
    # Last resort: a checksum file that used absolute or nested paths.
    matches = [value for key, value in sums.items() if key.rsplit("/", 1)[-1] == wanted]
    if len(matches) == 1:
        return matches[0]
    raise ChecksumError(
        "SHA256SUMS.txt has no checksum for {0}; refusing to install".format(asset)
    )


def sha256_file(path: Path, chunk_size: int = 1024 * 1024) -> str:
    """Hash a file without loading it into memory."""

    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        while True:
            chunk = handle.read(chunk_size)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def verify_file(path: Path, expected: str) -> None:
    """Raise :class:`ChecksumError` when ``path`` does not match ``expected``."""

    if not _HASH_RE.match(expected):
        raise ChecksumError("checksum {0!r} is not a SHA-256 hash".format(expected))
    actual = sha256_file(path)
    if actual.lower() != expected.lower():
        raise ChecksumError(
            "checksum mismatch for {0}: expected {1}, got {2}".format(
                Path(path).name, expected.lower(), actual
            )
        )


def checksum_lines_for(paths: List[str]) -> str:
    """Test/support helper that renders a checksum file (not used at runtime)."""

    return "".join("{0}  {1}\n".format("0" * 64, item) for item in paths)
