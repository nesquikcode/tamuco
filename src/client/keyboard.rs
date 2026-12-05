//! Portable stubs for the software keyboard on platforms that have one.
//!
//! The UI calls [`show_keyboard`]/[`hide_keyboard`] when a text field gains
//! or loses focus. On Android they delegate to gpui-mobile's IME control; on
//! desktop they are no-ops (there is no software keyboard).
//!
//! Tapping a field always calls [`show_keyboard`], never a toggle: the system
//! back button can hide the IME behind our back, and a local "shown" flag would
//! then be stale. [`is_keyboard_shown`] asks the *real* IME state on Android
//! (via `InputMethodManager.isActive()`) for diagnostics; elsewhere it is
//! always `false`.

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

/// Current height of the software keyboard in logical points, or `0.0` when it
/// is hidden (or on desktop). Android reports it from a layout listener so the
/// root can shrink and keep the message input and dialogs visible.
pub fn keyboard_height() -> f32 {
    #[cfg(target_os = "android")]
    {
        gpui_mobile::keyboard_height()
    }
    #[cfg(not(target_os = "android"))]
    {
        0.0
    }
}

/// Whether the software keyboard is currently shown.
///
/// On Android this queries `InputMethodManager.isActive()` through
/// gpui-mobile's public JNI helpers, so it stays correct when the user
/// hides the keyboard with the system back button.
pub fn is_keyboard_shown() -> bool {
    #[cfg(target_os = "android")]
    {
        android_ime_is_shown()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// `InputMethodManager.isActive()` — true while the IME is displayed and
/// attached to our activity. Falls back to `false` on any JNI error.
#[cfg(target_os = "android")]
fn android_ime_is_shown() -> bool {
    use gpui_mobile::android::jni::{activity, with_env};
    use jni::objects::JValue;

    with_env(|env| {
        let activity = activity(env)?;
        let service = env.new_string("input_method").map_err(|e| e.to_string())?;
        let imm = env
            .call_method(
                &activity,
                jni::jni_str!("getSystemService"),
                jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[JValue::Object(&service)],
            )
            .and_then(|v| v.l())
            .map_err(|e| e.to_string())?;
        let active = env
            .call_method(&imm, jni::jni_str!("isActive"), jni::jni_sig!("()Z"), &[])
            .and_then(|v| v.z())
            .map_err(|e| e.to_string())?;
        Ok(active)
    })
    .unwrap_or(false)
}
