//! Left-side settings drawer.
//!
//! Opened by the three-bar button next to the "Tamuco" title. The drawer
//! carries the account card and the settings shortcuts; picking an entry
//! closes the drawer and opens the matching dialog.
//!
//! The child modules hold the account card, the shortcut rows with their
//! hand-drawn icons, the release-channel/installer section and the outer
//! drawer shell; this root re-exports the render entry point.

mod account;
mod drawer;
mod rows;
mod updates;

pub use drawer::render;
