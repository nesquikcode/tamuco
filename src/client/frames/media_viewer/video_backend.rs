//! Platform video backend selection.
//!
//! Each platform owns its implementation file. This module only compiles the
//! matching one and re-exports its `Backend` for `MediaVideo`.

#[cfg(not(target_os = "android"))]
mod desktop;
#[cfg(target_os = "android")]
mod android;

#[cfg(not(target_os = "android"))]
pub use desktop::Backend;
#[cfg(target_os = "android")]
pub use android::Backend;
