//! Tests for feed parsing, tag ordering and installer asset selection.

use super::version::{Stability, parse_semver, parse_tag};
use super::*;

const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Release notes from tamuco</title>
  <entry>
    <id>tag:github.com,2008:Repository/1/dev-20261206-120000-abcdef1-v0.2.0</id>
    <updated>2026-12-06T12:00:00Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/nesquikcode/tamuco/releases/tag/dev-20261206-120000-abcdef1-v0.2.0"/>
    <title>Dev</title>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1/v0.2.0</id>
    <updated>2026-12-01T00:00:00Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/nesquikcode/tamuco/releases/tag/v0.2.0"/>
    <title>Stable</title>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1/v0.1.0</id>
    <link rel="alternate" type="text/html" href="https://github.com/nesquikcode/tamuco/releases/tag/v0.1.0"/>
  </entry>
</feed>"#;

#[test]
fn atom_entries_are_read_in_order() {
    let releases = parse_atom(FEED);
    assert_eq!(releases.len(), 3);
    assert_eq!(releases[0].tag, "dev-20261206-120000-abcdef1-v0.2.0");
    assert_eq!(releases[1].tag, "v0.2.0");
    assert_eq!(releases[2].tag, "v0.1.0");
    assert_eq!(
        releases[1].asset_url("tamuco-arm64-v8a.apk"),
        "https://github.com/nesquikcode/tamuco/releases/download/v0.2.0/tamuco-arm64-v8a.apk"
    );
}

#[test]
fn stable_channel_ignores_dev_builds() {
    let releases = parse_atom(FEED);
    let picked = select_update(&releases, "v0.1.0", UpdateChannel::Stable).unwrap();
    assert_eq!(picked.tag, "v0.2.0");
    assert!(select_update(&releases, "v0.2.0", UpdateChannel::Stable).is_none());
}

#[test]
fn dev_channel_prefers_newer_dev_builds() {
    let releases = parse_atom(FEED);
    let picked = select_update(
        &releases,
        "dev-20261205-120000-1111111-v0.2.0",
        UpdateChannel::Dev,
    )
    .unwrap();
    assert_eq!(picked.tag, "dev-20261206-120000-abcdef1-v0.2.0");
    assert!(
        select_update(
            &releases,
            "dev-20261206-120000-abcdef1-v0.2.0",
            UpdateChannel::Dev
        )
        .is_none()
    );
}

#[test]
fn letter_suffixed_tags_are_parsed_and_ordered() {
    let older = parse_tag("dev-20261206-214721-3688dae-v0.1.0b").unwrap();
    let newer = parse_tag("dev-20261207-000303-36815cb-v0.1.0b").unwrap();
    assert!(
        newer > older,
        "a later dev stamp must win inside one beta line"
    );
    assert_eq!(
        parse_semver("0.1.0b").unwrap(),
        ((0, 1, 0), Stability::PreRelease("b".into()))
    );
    assert!(parse_tag("v0.1.0").unwrap() > parse_tag("v0.1.0b").unwrap());
    assert!(parse_tag("v0.1.0c").unwrap() > parse_tag("v0.1.0b").unwrap());
}

#[test]
fn letter_suffixed_dev_build_is_offered_to_an_older_build() {
    let releases = vec![
        Release {
            tag: "dev-20261207-000303-36815cb-v0.1.0b".into(),
        },
        Release {
            tag: "dev-20261206-214721-3688dae-v0.1.0b".into(),
        },
    ];
    let current = "dev-20261206-214721-3688dae-v0.1.0b";
    let picked = select_update(&releases, current, UpdateChannel::Dev).unwrap();
    assert_eq!(picked.tag, "dev-20261207-000303-36815cb-v0.1.0b");
    assert!(
        select_update(
            &releases,
            "dev-20261207-000303-36815cb-v0.1.0b",
            UpdateChannel::Dev
        )
        .is_none()
    );
}

#[test]
fn dev_build_is_newer_than_the_matching_stable_release() {
    let dev = Release {
        tag: "dev-20261206-120000-abcdef1-v0.2.0".into(),
    };
    let stable = Release {
        tag: "v0.2.0".into(),
    };
    assert!(
        select_update(&[stable.clone()], dev.tag.as_str(), UpdateChannel::Dev).is_none(),
        "same commit as a dev build must not be offered as a stable update"
    );
    let picked = select_update(&[dev], "v0.2.0", UpdateChannel::Dev).unwrap();
    assert_eq!(picked.tag, "dev-20261206-120000-abcdef1-v0.2.0");
}

#[test]
fn newer_stable_version_beats_an_older_dev_build() {
    let releases = vec![
        Release {
            tag: "dev-20261206-120000-abcdef1-v0.1.0".into(),
        },
        Release {
            tag: "v0.2.0".into(),
        },
    ];
    let picked = select_update(&releases, "v0.1.0", UpdateChannel::Dev).unwrap();
    assert_eq!(picked.tag, "v0.2.0");
}

#[test]
fn unparsable_current_tag_is_treated_as_older() {
    let releases = vec![Release {
        tag: "v0.2.0".into(),
    }];
    assert!(select_update(&releases, "local build", UpdateChannel::Stable).is_some());
}

#[test]
fn installer_asset_depends_on_platform_and_arch() {
    assert_eq!(
        asset_for("android", "aarch64"),
        Some("tamuco-arm64-v8a.apk")
    );
    assert_eq!(asset_for("android", "arm"), Some("tamuco-armeabi-v7a.apk"));
    assert_eq!(asset_for("android", "x86_64"), None);
    assert_eq!(asset_for("windows", "x86_64"), Some("client-desktop.exe"));
    assert_eq!(asset_for("linux", "x86_64"), None);
}

#[test]
fn tag_parsing_rejects_garbage() {
    assert!(parse_tag("v1.2.3").is_some());
    assert!(parse_tag("1.2.3").is_some());
    assert!(parse_tag("v1.2").is_none());
    assert!(parse_tag("dev-2026-120000-abcdef1-v0.1.0").is_none());
    assert!(parse_tag("nightly").is_none());
}
