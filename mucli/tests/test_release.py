"""Tests for the GitHub release feed parser and channel selection."""

from __future__ import annotations

import unittest

from mucli import release


def _feed(*tags):
    entries = []
    for tag in tags:
        entries.append(
            '<entry><title>{0}</title>'
            '<link rel="alternate" type="text/html" '
            'href="https://github.com/nesquikcode/tamuco/releases/tag/{0}"/>'
            "</entry>".format(tag)
        )
    return "<feed xmlns=\"http://www.w3.org/2005/Atom\">" + "".join(entries) + "</feed>"


class ParseAtomTests(unittest.TestCase):
    def test_preserves_feed_order(self):
        tags = release.parse_atom(
            _feed(
                "dev-20260102-120000-abc123-v0.2.0",
                "v0.2.0",
                "dev-20260101-120000-def456-v0.2.0",
            )
        )
        self.assertEqual(
            tags,
            [
                "dev-20260102-120000-abc123-v0.2.0",
                "v0.2.0",
                "dev-20260101-120000-def456-v0.2.0",
            ],
        )

    def test_ignores_entries_without_tag_link(self):
        xml = (
            "<feed><entry><title>notes</title></entry>"
            '<entry><link href="https://github.com/nesquikcode/tamuco/releases/tag/v1.0.0"/></entry>'
            "</feed>"
        )
        self.assertEqual(release.parse_atom(xml), ["v1.0.0"])

    def test_malformed_feed_raises(self):
        with self.assertRaises(release.FeedError):
            release.parse_atom("<html>not a feed</html>")

    def test_unclosed_entry_is_ignored(self):
        with self.assertRaises(release.FeedError):
            release.parse_atom("<feed><entry>no end")


class SelectTagTests(unittest.TestCase):
    def setUp(self):
        self.tags = [
            "dev-20260103-120000-ccc-v0.3.0",
            "dev-20260102-120000-bbb-v0.2.0",
            "v0.2.0",
            "v0.1.0b",
        ]

    def test_stable_skips_dev(self):
        self.assertEqual(release.select_tag(self.tags, "stable"), "v0.2.0")

    def test_dev_takes_first_entry(self):
        self.assertEqual(
            release.select_tag(self.tags, "dev"),
            "dev-20260103-120000-ccc-v0.3.0",
        )

    def test_stable_missing_raises(self):
        with self.assertRaises(release.FeedError):
            release.select_tag(["dev-20260103-120000-ccc-v0.3.0"], "stable")

    def test_unknown_channel_raises(self):
        with self.assertRaises(ValueError):
            release.select_tag(self.tags, "beta")

    def test_resolve_tag_uses_fetch(self):
        seen = []

        def fake_fetch(url):
            seen.append(url)
            return _feed("v9.9.9")

        self.assertEqual(release.resolve_tag("stable", fetch=fake_fetch), "v9.9.9")
        self.assertEqual(seen, [release.FEED_URL])

    def test_explicit_version_skips_network(self):
        def fail(url):  # pragma: no cover - must not run
            raise AssertionError("network was used")

        self.assertEqual(release.resolve_tag("stable", "v1.2.3", fetch=fail), "v1.2.3")

    def test_download_urls(self):
        self.assertEqual(
            release.download_url("v1.0.0", "server"),
            "https://github.com/nesquikcode/tamuco/releases/download/v1.0.0/server",
        )
        self.assertEqual(
            release.checksums_url("dev-1"),
            "https://github.com/nesquikcode/tamuco/releases/download/dev-1/SHA256SUMS.txt",
        )


if __name__ == "__main__":
    unittest.main()
