//! Portable stubs for the software keyboard on platforms that have one.
//!
//! The UI calls [`show_keyboard`]/[`hide_keyboard`] when a text field gains
//! or loses focus. On Android they delegate to gpui-mobile's IME control; on
//! desktop they are no-ops (there is no software keyboard).

/// Shows the software keyboard (Android only; no-op elsewhere).
pub fn show_keyboard() {
    #[cfg(target_os = "android")]
    gpui_mobile::show_keyboard();
}

/// Hides the software keyboard (Android only; no-op elsewhere).
pub fn hide_keyboard() {
    #[cfg(target_os = "android")]
    gpui_mobile::hide_keyboard();
}
