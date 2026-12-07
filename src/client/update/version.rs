//! Release tag parsing, tag ordering and channel-aware update selection.

use super::*;

/// The release tag this binary was built from. CI sets it explicitly; local
/// builds fall back to the crate version, which compares as a stable tag.
pub fn current_tag() -> &'static str {
    option_env!("TAMUCO_VERSION_TAG")
        .or(option_env!("VERSION_NAME"))
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The tag comparator: semver first, then a pre-release suffix (`v0.1.0b`),
/// then dev builds over stable builds of the same version, then the dev build
/// timestamp, then the commit prefix.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct VersionKey {
    semver: (u64, u64, u64),
    /// Trailing letters after the patch number. A final version (`v0.1.0`)
    /// outranks its pre-release suffixes, and suffixes sort alphabetically.
    stability: Stability,
    /// 0 = stable, 1 = dev.
    dev: u8,
    /// `(YYYYMMDD, HHMMSS)` from the dev tag; `(0, 0)` for stable.
    stamp: (u32, u32),
    sha: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Stability {
    /// `v0.1.0b`: a non-numeric suffix on the patch component.
    PreRelease(String),
    /// `v0.1.0`.
    Final,
}

pub(super) fn parse_tag(tag: &str) -> Option<VersionKey> {
    if let Some(rest) = tag.strip_prefix("dev-") {
        // dev-<yyyymmdd>-<hhmmss>-<sha>-v<semver>
        let (date, rest) = rest.split_once('-')?;
        let (time, rest) = rest.split_once('-')?;
        let (sha, semver) = rest.rsplit_once("-v")?;
        if date.len() != 8 || time.len() != 6 {
            return None;
        }
        let date = date.parse::<u32>().ok()?;
        let time = time.parse::<u32>().ok()?;
        if sha.is_empty() {
            return None;
        }
        let (semver, stability) = parse_semver(semver)?;
        Some(VersionKey {
            semver,
            stability,
            dev: 1,
            stamp: (date, time),
            sha: sha.to_string(),
        })
    } else {
        let (semver, stability) = parse_semver(tag.strip_prefix('v').unwrap_or(tag))?;
        Some(VersionKey {
            semver,
            stability,
            dev: 0,
            stamp: (0, 0),
            sha: String::new(),
        })
    }
}

/// Parses the version part of a tag. Tags here use both plain semver
/// (`v0.2.0`) and a trailing letter on the patch component (`v0.1.0b`), so the
/// numeric core is parsed strictly and the letters become
/// [`Stability::PreRelease`].
pub(super) fn parse_semver(input: &str) -> Option<((u64, u64, u64), Stability)> {
    let core = input.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parse_digits(parts.next()?)?;
    let minor = parse_digits(parts.next()?)?;
    let (patch, suffix) = split_digits(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    if !suffix.is_empty() && !suffix.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let stability = if suffix.is_empty() {
        Stability::Final
    } else {
        Stability::PreRelease(suffix.to_ascii_lowercase())
    };
    Some(((major, minor, patch), stability))
}

/// A component that must be all digits, e.g. the major or minor number.
fn parse_digits(part: &str) -> Option<u64> {
    if part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

/// Splits a component into its leading digits and an optional trailing suffix:
/// `0b` becomes `(0, "b")`, `0` becomes `(0, "")`.
fn split_digits(part: &str) -> Option<(u64, &str)> {
    let end = part
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(part.len());
    if end == 0 {
        return None;
    }
    Some((part[..end].parse().ok()?, &part[end..]))
}

/// Picks the newest release the given channel may install, or `None` when the
/// running build is already up to date.
pub fn select_update(
    releases: &[Release],
    current_tag: &str,
    channel: UpdateChannel,
) -> Option<Release> {
    let current = parse_tag(current_tag);
    let mut best: Option<(VersionKey, &Release)> = None;
    for release in releases {
        let Some(key) = parse_tag(&release.tag) else {
            continue;
        };
        if channel == UpdateChannel::Stable && key.dev > 0 {
            continue;
        }
        if best.as_ref().is_none_or(|(best_key, _)| key > *best_key) {
            best = Some((key, release));
        }
    }

    let (best_key, release) = best?;
    if release.tag == current_tag {
        return None;
    }
    match current {
        Some(current) if best_key <= current => None,
        _ => Some(release.clone()),
    }
}
