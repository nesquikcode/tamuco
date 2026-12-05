/// Compatibility definitions for bionic symbols newer than `minSdk`.
#[cfg(target_os = "android")]
mod android_compat;
#[cfg(feature = "client")]
pub mod client;
pub mod logging;
pub mod protocol;
#[cfg(feature = "server")]
pub mod server;
