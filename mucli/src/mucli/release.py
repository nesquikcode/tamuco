"""GitHub release feed parsing and channel-aware tag selection.

No token is required: the public ``releases.atom`` feed is parsed for the
newest-first list of release tags. Stable tags start with ``v``; every other
(dev) tag starts with ``dev-``.

Selection mirrors the desktop client's updater: ``stable`` takes the first
``v*`` entry, ``dev`` takes the first entry in feed order.
"""

from __future__ import annotations

from typing import List, Optional, Sequence

from .util import NetworkError

FEED_URL = "https://github.com/nesquikcode/tamuco/releases.atom"
RELEASES_URL = "https://github.com/nesquikcode/tamuco/releases/download"
STABLE_PREFIX = "v"
DEV_PREFIX = "dev-"
CHANNELS = ("stable", "dev")


class FeedError(NetworkError):
    """The release feed is unreachable, empty or malformed."""


def parse_atom(xml: str) -> List[str]:
    """Parse release tags from a GitHub ``releases.atom`` document.

    Only ``<entry>`` blocks carrying a ``releases/tag/<tag>`` link contribute.
    Entries without such a link are ignored; a document with no usable entries
    raises :class:`FeedError`.
    """

    tags: List[str] = []
    rest = xml
    while True:
        start = rest.find("<entry>")
        if start < 0:
            break
        body = rest[start + len("<entry>") :]
        end = body.find("</entry>")
        if end < 0:
            break
        tag = _entry_tag(body[:end])
        if tag:
            tags.append(tag)
        rest = body[end + len("</entry>") :]

    if not tags:
        raise FeedError(
            "the GitHub release feed contains no usable entries "
            "(a proxy or an offline network may have returned HTML)"
        )
    return tags


def _entry_tag(entry: str) -> Optional[str]:
    marker = "releases/tag/"
    start = entry.find(marker)
    if start < 0:
        return None
    tail = entry[start + len(marker) :]
    end = len(tail)
    for character in ('"', "<", "&", "'", " "):
        position = tail.find(character)
        if position >= 0 and position < end:
            end = position
    tag = tail[:end].strip()
    return tag or None


def select_tag(tags: Sequence[str], channel: str) -> str:
    """Pick the newest tag allowed by ``channel`` (``stable`` or ``dev``)."""

    if channel not in CHANNELS:
        raise ValueError("unknown channel {0!r}".format(channel))
    for tag in tags:
        if channel == "stable":
            if tag.startswith(STABLE_PREFIX):
                return tag
        elif tag.startswith(DEV_PREFIX) or tag.startswith(STABLE_PREFIX):
            return tag
    if channel == "stable":
        raise FeedError("the release feed has no stable (v*) release")
    raise FeedError("the release feed has no releases")


def fetch_tags(fetch=None) -> List[str]:
    """Fetch and parse the feed. ``fetch`` is injectable for tests."""

    from . import download

    fetch_text = download.fetch_text if fetch is None else fetch
    try:
        return parse_atom(fetch_text(FEED_URL))
    except FeedError:
        raise
    except NetworkError as exc:
        raise FeedError("could not fetch the release feed: {0}".format(exc))


def resolve_tag(
    channel: str,
    version: Optional[str] = None,
    fetch=None,
) -> str:
    """Return an explicit tag or the newest tag on ``channel``."""

    if version:
        return version
    return select_tag(fetch_tags(fetch=fetch), channel)


def download_url(tag: str, asset: str) -> str:
    """Direct GitHub release asset URL for ``tag``/``asset``."""

    return "{0}/{1}/{2}".format(RELEASES_URL, tag, asset)


def checksums_url(tag: str) -> str:
    return download_url(tag, "SHA256SUMS.txt")
