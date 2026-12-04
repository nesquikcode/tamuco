//! Portable stubs for the software keyboard on platforms that have one.
//!
//! The UI calls [`show_keyboard`]/[`hide_keyboard`] when a text field gains
//! or loses focus. On Android they delegate to gpui-mobile's IME control; on
//! desktop they are no-ops (there is no software keyboard).
//!
//! [`is_keyboard_shown`]/[`toggle_keyboard`] ask the *real* IME state on
//! Android (via `InputMethodManager.isActive()`) instead of tracking it
//! locally, so a keyboard dismissed with the system back button is detected
//! too. Elsewhere the state defaults to hidden.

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

/// Toggles the software keyboard: show when hidden, hide when shown.
///
/// Android queries the real IME state so a keyboard the user dismissed
/// with the system button is toggled the right way.
pub fn toggle_keyboard() {
    if is_keyboard_shown() {
        hide_keyboard();
    } else {
        show_keyboard();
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
        let service = env
            .new_string("input_method")
            .map_err(|e| e.to_string())?;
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
            .call_method(
                &imm,
                jni::jni_str!("isActive"),
                jni::jni_sig!("()Z"),
                &[],
            )
            .and_then(|v| v.z())
            .map_err(|e| e.to_string())?;
        Ok(active)
    })
    .unwrap_or(false)
}
