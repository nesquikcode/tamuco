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
//!
//! This module root keeps the shared state and the public API. Feed parsing
//! lives in [`feed`], tag ordering in [`version`], and the download/install
//! flow in [`install`].

use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use crate::client::config::UpdateChannel;

mod feed;
mod install;
mod version;

#[cfg(test)]
mod tests;

use feed::fetch_feed;
use install::download_and_install;

pub use feed::parse_atom;
pub use install::{asset_for, download_url};
pub use version::{current_tag, select_update};

pub const FEED_URL: &str = "https://github.com/nesquikcode/tamuco/releases.atom";
pub const RELEASES_URL: &str = "https://github.com/nesquikcode/tamuco/releases/download";
const USER_AGENT: &str = concat!("tamuco/", env!("CARGO_PKG_VERSION"));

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

/// Bumped whenever [`UpdateStatus`] changes. Background workers update the
/// status without notifying any view, so the idle poll compares this counter
/// (like the net and thumbnail revisions) and repaints once per change.
static REVISION: AtomicU64 = AtomicU64::new(0);

/// Monotonic counter of completed status changes; see the revision static.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Relaxed)
}

/// True while an installer is downloading. The idle poll shortens its tick so
/// the percent text follows the download instead of jumping from 0% to install.
pub fn is_downloading() -> bool {
    matches!(
        *state().status.lock().unwrap(),
        UpdateStatus::Downloading { .. }
    )
}

pub fn channel() -> UpdateChannel {
    *state().channel.lock().unwrap()
}

fn set_status(status: UpdateStatus) {
    *state().status.lock().unwrap() = status;
    REVISION.fetch_add(1, Ordering::Release);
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
