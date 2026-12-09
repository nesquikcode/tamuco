"""HTTP helpers built on ``urllib.request``.

TLS verification stays on (the stdlib default). Redirects are followed by
urllib; every request carries a descriptive User-Agent, and reads are capped at
:data:`util.MAX_DOWNLOAD_BYTES` while the SHA-256 is computed in one pass.
"""

from __future__ import annotations

import hashlib
import os
import tempfile
import urllib.error
import urllib.request
from pathlib import Path
from typing import Optional

from . import checksums
from .util import (
    MAX_DOWNLOAD_BYTES,
    USER_AGENT,
    AssetError,
    ChecksumError,
    NetworkError,
)

TEXT_LIMIT = 4 * 1024 * 1024
CONNECT_TIMEOUT = 30.0
DOWNLOAD_TIMEOUT = 120.0
CHUNK = 64 * 1024


def _request(url: str, timeout: float) -> urllib.request.Request:
    return urllib.request.Request(
        url,
        headers={
            "User-Agent": USER_AGENT,
            "Accept": "*/*",
        },
    )


def fetch_text(url: str, timeout: float = CONNECT_TIMEOUT, limit: int = TEXT_LIMIT) -> str:
    """Fetch a small text document (feed or checksum file)."""

    try:
        with urllib.request.urlopen(_request(url, timeout), timeout=timeout) as response:
            payload = response.read(limit + 1)
    except urllib.error.HTTPError as exc:
        raise NetworkError(
            "HTTP {0} while fetching {1}".format(exc.code, url)
        )
    except urllib.error.URLError as exc:
        raise NetworkError("could not reach {0}: {1}".format(url, exc.reason))
    except (TimeoutError, OSError) as exc:
        raise NetworkError("could not fetch {0}: {1}".format(url, exc))

    if len(payload) > limit:
        raise NetworkError("{0} is larger than the {1} byte text limit".format(url, limit))
    try:
        return payload.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise NetworkError("{0} did not return UTF-8 text: {1}".format(url, exc))


def download_file(
    url: str,
    dest: Path,
    expected_sha256: Optional[str] = None,
    timeout: float = DOWNLOAD_TIMEOUT,
) -> str:
    """Download ``url`` to ``dest`` atomically and return its SHA-256.

    The body is streamed into a ``.part`` file in the destination directory, the
    hash is computed while writing, the size cap is enforced both from
    ``Content-Length`` and while streaming, and only a verified file is moved
    into place with :func:`os.replace`.
    """

    dest = Path(dest)
    dest.parent.mkdir(parents=True, exist_ok=True)
    if expected_sha256 is not None and not expected_sha256.strip():
        raise ChecksumError("empty checksum for {0}".format(dest.name))

    fd, tmp_name = tempfile.mkstemp(
        prefix=dest.name + ".", suffix=".part", dir=str(dest.parent)
    )
    tmp_path = Path(tmp_name)
    digest = hashlib.sha256()
    written = 0

    try:
        request = _request(url, timeout)
        try:
            response = urllib.request.urlopen(request, timeout=timeout)
        except urllib.error.HTTPError as exc:
            raise AssetError("HTTP {0} while downloading {1}".format(exc.code, url))
        except urllib.error.URLError as exc:
            raise NetworkError("could not reach {0}: {1}".format(url, exc.reason))
        except (TimeoutError, OSError) as exc:
            raise NetworkError("could not download {0}: {1}".format(url, exc))

        with response:
            length = response.headers.get("Content-Length")
            if length is not None:
                try:
                    advertised = int(length)
                except ValueError:
                    advertised = 0
                if advertised > MAX_DOWNLOAD_BYTES:
                    raise AssetError(
                        "{0} is {1} bytes, above the {2} byte limit".format(
                            url, advertised, MAX_DOWNLOAD_BYTES
                        )
                    )
            with os.fdopen(fd, "wb") as handle:
                fd = -1
                while True:
                    chunk = response.read(CHUNK)
                    if not chunk:
                        break
                    written += len(chunk)
                    if written > MAX_DOWNLOAD_BYTES:
                        raise AssetError(
                            "{0} exceeded the {1} byte limit".format(
                                url, MAX_DOWNLOAD_BYTES
                            )
                        )
                    digest.update(chunk)
                    handle.write(chunk)

        if written == 0:
            raise AssetError("{0} returned an empty file".format(url))

        actual = digest.hexdigest()
        if expected_sha256 is not None:
            expected = expected_sha256.lower()
            if actual != expected:
                raise ChecksumError(
                    "checksum mismatch for {0}: expected {1}, got {2}".format(
                        dest.name, expected, actual
                    )
                )

        os.replace(str(tmp_path), str(dest))
        return actual
    finally:
        if fd >= 0:
            os.close(fd)
        try:
            tmp_path.unlink()
        except OSError:
            pass


def fetch_checksums(tag: str, fetch=None) -> dict:
    """Fetch and parse ``SHA256SUMS.txt`` for ``tag``."""

    from . import release

    fetch_text_impl = fetch_text if fetch is None else fetch
    url = release.checksums_url(tag)
    try:
        text = fetch_text_impl(url)
    except NetworkError as exc:
        raise AssetError(
            "could not fetch SHA256SUMS.txt for {0}: {1}".format(tag, exc)
        )
    sums = checksums.parse_checksums(text)
    if not sums:
        raise AssetError("SHA256SUMS.txt for {0} contains no checksums".format(tag))
    return sums


def download_asset(
    tag: str,
    asset: str,
    dest: Path,
    expected_sha256: str,
    downloader=None,
) -> str:
    """Download a release asset and verify it against ``expected_sha256``."""

    from . import release

    download_impl = download_file if downloader is None else downloader
    url = release.download_url(tag, asset)
    return download_impl(url, dest, expected_sha256)
