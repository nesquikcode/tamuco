//! In-app update checks against the GitHub releases feed.
//!
//! The updater talks to `https://github.com/nesquikcode/tamuco/releases.atom`
//! without a token, so it works on every platform and in every build. The
//! build's own release tag is baked in at compile time (`TAMUCO_VERSION_TAG`
//! on CI); the channel preference lives in the client config.
//!
//! Checks and downloads run on background threads. The UI polls
//! [`status`] while the settings drawer is open, so no wake-up plumbing is
//! needed: the view already refreshes every 500 ms.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::client::config::UpdateChannel;

pub const FEED_URL: &str = "https://github.com/nesquikcode/tamuco/releases.atom";
pub const RELEASES_URL: &str = "https://github.com/nesquikcode/tamuco/releases/download";
const USER_AGENT: &str = concat!("tamuco/", env!("CARGO_PKG_VERSION"));
/// Upper bound for the downloaded installer. The APKs are well under 100 MiB.
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const FEED_BYTES: u64 = 4 * 1024 * 1024;

impl UpdateChannel {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Стабильная",
            Self::Dev => "Dev",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Stable => Self::Dev,
            Self::Dev => Self::Stable,
        }
    }
}

/// One release parsed from the atom feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
}

impl Release {
    /// Direct asset URL on GitHub.
    pub fn asset_url(&self, asset: &str) -> String {
        download_url(&self.tag, asset)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateStatus {
    /// No check has completed yet.
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading {
        progress: Option<f32>,
    },
    /// The installer was handed to the OS; the process is closing.
    Installing,
    Failed(String),
    /// No installer asset exists for this platform/architecture.
    Unsupported,
}

struct State {
    status: Mutex<UpdateStatus>,
    channel: Mutex<UpdateChannel>,
    checking: AtomicBool,
    downloading: AtomicBool,
}

fn state() -> &'static State {
    static STATE: OnceLock<State> = OnceLock::new();
    STATE.get_or_init(|| State {
        status: Mutex::new(UpdateStatus::Idle),
        channel: Mutex::new(UpdateChannel::Stable),
        checking: AtomicBool::new(false),
        downloading: AtomicBool::new(false),
    })
}

pub fn status() -> UpdateStatus {
    state().status.lock().unwrap().clone()
}

pub fn channel() -> UpdateChannel {
    *state().channel.lock().unwrap()
}

fn set_status(status: UpdateStatus) {
    *state().status.lock().unwrap() = status;
}

/// Updates the channel preference and forgets the previous result, so the
/// drawer never offers a release from the other channel.
pub fn set_channel(channel: UpdateChannel) {
    *state().channel.lock().unwrap() = channel;
    set_status(UpdateStatus::Idle);
}

/// Applies the persisted channel and starts the startup check.
pub fn start(channel: UpdateChannel) {
    set_channel(channel);
    check();
}

/// The release tag this binary was built from. CI sets it explicitly; local
/// builds fall back to the crate version, which compares as a stable tag.
pub fn current_tag() -> &'static str {
    option_env!("TAMUCO_VERSION_TAG")
        .or(option_env!("VERSION_NAME"))
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Re-checks when a system installer was dismissed without replacing this
/// build. On Android the updater keeps the app alive and leaves `Installing`
/// set while the installer activity is open; if the user cancels, opening the
/// drawer must not leave the update section stuck.
pub fn recheck_if_installing() {
    if matches!(status(), UpdateStatus::Installing) {
        check();
    }
}

/// Starts a check on the stored channel. No-op while a check is already
/// running; a previous result is replaced by `Checking`.
pub fn check() {
    let channel = channel();
    if state().checking.swap(true, Ordering::AcqRel) {
        return;
    }
    set_status(UpdateStatus::Checking);

    std::thread::Builder::new()
        .name("tamuco-update-check".to_string())
        .spawn(move || {
            let status = match fetch_feed() {
                Ok(entries) => match select_update(&entries, current_tag(), channel) {
                    Some(release) => UpdateStatus::Available(release),
                    None => UpdateStatus::UpToDate,
                },
                Err(reason) => UpdateStatus::Failed(reason),
            };
            set_status(status);
            state().checking.store(false, Ordering::Release);
        })
        .map(|_| ())
        .unwrap_or_else(|_| {
            set_status(UpdateStatus::Failed("не удалось запустить проверку".into()));
            state().checking.store(false, Ordering::Release);
        });
}

/// Downloads the release and hands it to the OS installer.
pub fn download(release: Release) {
    if state().downloading.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(asset) = asset_for(std::env::consts::OS, std::env::consts::ARCH) else {
        set_status(UpdateStatus::Unsupported);
        state().downloading.store(false, Ordering::Release);
        return;
    };
    let tag = release.tag.clone();
    set_status(UpdateStatus::Downloading {
        progress: Some(0.0),
    });

    std::thread::Builder::new()
        .name("tamuco-update-download".to_string())
        .spawn(move || {
            let result = download_and_install(&tag, asset);
            match result {
                Ok(()) => set_status(UpdateStatus::Installing),
                Err(reason) => {
                    set_status(UpdateStatus::Failed(reason));
                    state().downloading.store(false, Ordering::Release);
                }
            }
        })
        .map(|_| ())
        .unwrap_or_else(|_| {
            set_status(UpdateStatus::Failed("не удалось запустить загрузку".into()));
            state().downloading.store(false, Ordering::Release);
        });
}

fn fetch_feed() -> Result<Vec<Release>, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .build();
    let response = agent
        .get(FEED_URL)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/atom+xml")
        .call()
        .map_err(|err| format!("запрос к GitHub не удался: {err}"))?;
    let mut text = String::new();
    response
        .into_reader()
        .take(FEED_BYTES)
        .read_to_string(&mut text)
        .map_err(|err| format!("не удалось прочитать ответ: {err}"))?;
    let releases = parse_atom(&text);
    if releases.is_empty() {
        return Err("в ленте релизов нет записей".into());
    }
    Ok(releases)
}

fn download_and_install(tag: &str, asset: &str) -> Result<(), String> {
    let target = download_path(tag);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("создать папку: {err}"))?;
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .build();
    let url = download_url(tag, asset);
    let response = agent
        .get(&url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|err| format!("скачивание не удалось: {err}"))?;
    let total = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0);
    if total.is_some_and(|size| size > MAX_DOWNLOAD_BYTES) {
        return Err("файл обновления слишком большой".into());
    }

    let mut reader = response.into_reader();
    let staging = target.with_extension("part");
    let mut file = std::fs::File::create(&staging).map_err(|err| format!("открыть файл: {err}"))?;
    let mut buffer = [0u8; 64 * 1024];
    let mut written = 0u64;
    let mut last_report = Instant::now();
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|err| format!("чтение файла: {err}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|err| format!("запись файла: {err}"))?;
        written += read as u64;
        if written > MAX_DOWNLOAD_BYTES {
            let _ = std::fs::remove_file(&staging);
            return Err("файл обновления слишком большой".into());
        }
        if last_report.elapsed() >= Duration::from_millis(150) {
            last_report = Instant::now();
            let progress = total.map(|size| (written as f32 / size as f32).clamp(0.0, 1.0));
            set_status(UpdateStatus::Downloading { progress });
        }
    }
    file.flush().map_err(|err| format!("сброс файла: {err}"))?;
    drop(file);
    if written == 0 {
        let _ = std::fs::remove_file(&staging);
        return Err("GitHub вернул пустой файл".into());
    }
    if let Some(size) = total
        && written != size
    {
        let _ = std::fs::remove_file(&staging);
        return Err(format!("скачано {written} из {size} байт"));
    }
    if target.exists() {
        std::fs::remove_file(&target).map_err(|err| format!("удалить старый файл: {err}"))?;
    }
    std::fs::rename(&staging, &target).map_err(|err| format!("сохранить файл: {err}"))?;
    set_status(UpdateStatus::Downloading {
        progress: Some(1.0),
    });
    install(&target)
}

/// File name of the installer for this platform, or `None` when the updater
/// cannot install anything here.
pub fn asset_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("android", "aarch64") => Some("tamuco-arm64-v8a.apk"),
        ("android", "arm") => Some("tamuco-armeabi-v7a.apk"),
        ("windows", _) => Some("client-desktop.exe"),
        _ => None,
    }
}

pub fn download_url(tag: &str, asset: &str) -> String {
    format!("{RELEASES_URL}/{tag}/{asset}")
}

fn download_path(tag: &str) -> PathBuf {
    let file = format!("tamuco-{}.install", sanitize_tag(tag));
    #[cfg(target_os = "android")]
    {
        gpui_mobile::packages::path_provider::cache_directory()
            .map(|dir| dir.join("updates"))
            .unwrap_or_else(|_| std::env::temp_dir().join("tamuco-updates"))
            .join(file)
    }
    #[cfg(all(not(target_os = "android"), windows))]
    {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir)
            .join(file)
    }
    #[cfg(not(any(target_os = "android", windows)))]
    {
        std::env::temp_dir().join(file)
    }
}

fn sanitize_tag(tag: &str) -> String {
    tag.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(target_os = "android")]
fn install(path: &Path) -> Result<(), String> {
    use gpui_mobile::android::jni::{activity, with_env};
    use jni::objects::JValue;

    let path = path.to_string_lossy().into_owned();
    with_env(|env| {
        let activity = activity(env)?;
        let path = env
            .new_string(path.clone())
            .map_err(|err| err.to_string())?;
        let accepted = env
            .call_method(
                &activity,
                jni::jni_str!("installUpdate"),
                jni::jni_sig!("(Ljava/lang/String;)Z"),
                &[JValue::Object(&path)],
            )
            .and_then(|value| value.z())
            .map_err(|err| err.to_string())?;
        if accepted {
            Ok(())
        } else {
            Err("установщик отклонил файл".to_string())
        }
    })
}

#[cfg(all(not(target_os = "android"), windows))]
fn install(path: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|err| format!("текущий exe: {err}"))?;
    let backup = PathBuf::from(format!("{}.old", exe.display()));
    let script = format!(
        "$ErrorActionPreference='SilentlyContinue'; \
         Start-Sleep -Milliseconds 800; \
         Move-Item -LiteralPath {exe} -Destination {backup} -Force; \
         Move-Item -LiteralPath {new} -Destination {exe} -Force; \
         Start-Process -FilePath {exe}; \
         Start-Sleep -Milliseconds 1500; \
         Remove-Item -LiteralPath {backup} -Force",
        exe = ps_quote(&exe.to_string_lossy()),
        backup = ps_quote(&backup.to_string_lossy()),
        new = ps_quote(&path.to_string_lossy()),
    );
    let mut command = std::process::Command::new("powershell");
    command.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-Command",
        &script,
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
        .spawn()
        .map_err(|err| format!("запустить установщик: {err}"))?;
    std::process::exit(0);
}

#[cfg(all(not(target_os = "android"), not(windows)))]
fn install(_path: &Path) -> Result<(), String> {
    Err("обновление недоступно на этой платформе".into())
}

#[cfg(all(not(target_os = "android"), windows))]
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Parses the `releases.atom` feed into release tags in feed order (newest
/// first). Tolerant on purpose: only `<entry>` blocks with a tag link are
/// used, everything else is ignored.
pub fn parse_atom(xml: &str) -> Vec<Release> {
    let mut releases = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<entry>") {
        let body = &rest[start + "<entry>".len()..];
        let Some(end) = body.find("</entry>") else {
            break;
        };
        if let Some(tag) = entry_tag(&body[..end]) {
            releases.push(Release { tag });
        }
        rest = &body[end + "</entry>".len()..];
    }
    releases
}

fn entry_tag(entry: &str) -> Option<String> {
    // GitHub's alternate link is the canonical release page.
    if let Some(start) = entry.find("releases/tag/") {
        let tail = &entry[start + "releases/tag/".len()..];
        let end = tail.find(['"', '<', '&']).unwrap_or(tail.len());
        let tag = tail[..end].trim();
        if !tag.is_empty() {
            return Some(tag.to_string());
        }
    }
    None
}

/// The tag comparator: semver first, then a pre-release suffix (`v0.1.0b`),
/// then dev builds over stable builds of the same version, then the dev build
/// timestamp, then the commit prefix.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct VersionKey {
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
enum Stability {
    /// `v0.1.0b`: a non-numeric suffix on the patch component.
    PreRelease(String),
    /// `v0.1.0`.
    Final,
}

fn parse_tag(tag: &str) -> Option<VersionKey> {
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
fn parse_semver(input: &str) -> Option<((u64, u64, u64), Stability)> {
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

#[cfg(test)]
mod tests {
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
}
