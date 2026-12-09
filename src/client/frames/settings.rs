//! Settings pages reachable from the left-side drawer.
//!
//! Appearance edits the current theme's hex colors in place. Every valid edit
//! is applied to the live theme immediately and written back to the theme JSON,
//! so there is no separate save step. The window background type is desktop
//! only; Android hides it entirely.

pub mod appearance;
pub mod memory;
pub mod page;
pub mod plugins;
pub mod theme;

pub use memory::{CACHE_PAGE, CacheView};
pub use page::{SettingsPage, overlay};
pub use theme::ThemeEditDraft;
