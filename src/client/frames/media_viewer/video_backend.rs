//! Platform video backend selection.
//!
//! Each platform owns its implementation file. This module only compiles the
//! matching one and re-exports its `Backend` for `MediaVideo`.

use std::path::Path;

#[cfg(target_os = "android")]
mod android;
#[cfg(not(target_os = "android"))]
mod desktop;

#[cfg(target_os = "android")]
pub use android::Backend;
#[cfg(not(target_os = "android"))]
pub use desktop::Backend;

/// Where a player reads its bytes from: the cache file, or the loopback
/// stream that feeds a still-downloading video.
#[derive(Clone, Copy, Debug)]
pub enum Source<'a> {
    File(&'a Path),
    Url(&'a str),
}
