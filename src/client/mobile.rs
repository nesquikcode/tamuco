//! Android entry point.
//!
//! `android_main` is called by `android-activity` on a dedicated native
//! thread. We initialise the `gpui-mobile` platform, hand it to GPUI via
//! `Application::with_platform`, and open the fullscreen main window once
//! the native surface is ready.
//!
//! The `run` stub exists so the `client-mobile` binary compiles on
//! non-Android hosts (e.g. `cargo check --all-features` on Windows); the
//! real entry point is `android_main`.

#[cfg(target_os = "android")]
use std::collections::VecDeque;
#[cfg(target_os = "android")]
use std::path::PathBuf;
#[cfg(target_os = "android")]
use std::sync::Mutex;

#[cfg(not(target_os = "android"))]
pub fn run() -> ! {
    panic!("client-mobile is only built for Android")
}

#[cfg(target_os = "android")]
pub fn run() {
    unreachable!("use android_main on Android");
}

/// Text received from the software keyboard, waiting to be applied on the
/// GPUI main thread. gpui-mobile delivers it via
/// [`gpui_mobile::set_text_input_callback`], which runs on the native thread;
/// `MainView` drains this queue during render and routes it like a
/// hardware key event.
#[cfg(target_os = "android")]
static IME_TEXT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Installs the software-keyboard text callback. Must be called once from
/// `android_main` before the app window opens.
#[cfg(target_os = "android")]
pub fn install_ime_callback() {
    gpui_mobile::set_text_input_callback(Some(Box::new(|text| {
        IME_TEXT.lock().unwrap().push_back(text.to_string());
    })));
}

/// Drains text queued by the software keyboard.
#[cfg(target_os = "android")]
pub fn take_ime_text() -> Vec<String> {
    let mut queue = IME_TEXT.lock().unwrap();
    std::mem::take(&mut *queue).into_iter().collect()
}

/// Routes notification taps and external `tamuco://` links into the UI queue.
/// `onNewIntent` calls the registered handler while the app runs; the initial
/// intent is read once here, for a tap that cold-starts the process.
#[cfg(target_os = "android")]
pub fn install_deep_link_handler() {
    use gpui_mobile::packages::deeplink;

    deeplink::set_deep_link_handler(|url| {
        crate::client::notifications::queue_link(url.to_string());
    });
    if let Ok(Some(url)) = deeplink::get_initial_link() {
        crate::client::notifications::queue_link(url);
    }
}

/// Height of the software keyboard in logical points, pushed by
/// `GpuiInputActivity`'s layout listener. gpui-mobile uses it to schedule a
/// frame, and the root shrinks by this amount so nothing hides behind the IME.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_gpui_mobile_GpuiInputActivity_nativeKeyboardHeight(
    _env: *mut std::ffi::c_void,
    _class: *mut std::ffi::c_void,
    height: f32,
) {
    gpui_mobile::set_keyboard_height(height.max(0.0));
}

/// Reachable user directory for configuration and themes:
/// `/storage/emulated/0/Android/data/<pkg>/files`. The user can edit the
/// config and themes here with a file manager; it does not need
/// permissions on modern Android.
#[cfg(target_os = "android")]
pub fn config_dir() -> PathBuf {
    gpui_mobile::android::jni::android_app()
        .and_then(|app| app.external_data_path())
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Private app storage for keys and downloaded files: the internal files
/// directory (`/data/data/<pkg>/files`). Unlike the external dir it is not
/// user-visible, matching the requirement that credentials and file blobs
/// stay private.
#[cfg(target_os = "android")]
pub fn private_dir() -> PathBuf {
    gpui_mobile::packages::path_provider::documents_directory()
        .unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    // The dev overlay installs first so its wrapper owns the global logger and
    // forwards to logcat itself; the vendor init below then becomes a no-op.
    #[cfg(feature = "debug-overlay")]
    crate::client::debug_overlay::install_logger();
    gpui_mobile::android::init_logger();
    gpui_mobile::android::jni::install_panic_hook();

    let _platform = gpui_mobile::android::jni::init_platform(&app);
    let Some(shared) = gpui_mobile::android::jni::shared_platform() else {
        log::error!("tamuco: shared_platform() returned None — aborting");
        return;
    };

    gpui::Application::with_platform(shared.into_rc()).run(|cx: &mut gpui::App| {
        crate::client::mobile::install_ime_callback();
        crate::client::mobile::install_deep_link_handler();
        crate::client::app::bootstrap(cx);
        crate::client::app::open_main_window(cx);
    });
}
