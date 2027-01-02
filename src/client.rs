#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod animation;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod audio;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod avatar;
pub mod config;
pub mod display;
pub mod formatting;
pub mod keyboard;
pub mod layout;
pub mod links;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod media_library;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod platform;
pub mod plugins;
pub mod state;

#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod app;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod frames;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod net;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod notifications;
pub mod path_cache;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod theme;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod thumbnail;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod update;
#[cfg(any(feature = "desktop", feature = "mobile"))]
pub mod widgets;

#[cfg(feature = "debug-overlay")]
pub mod debug_overlay;

#[cfg(feature = "desktop")]
pub mod desktop;

#[cfg(feature = "mobile")]
pub mod mobile;
