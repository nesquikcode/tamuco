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

#[cfg(not(target_os = "android"))]
pub fn run() -> ! {
    panic!("client-mobile is only built for Android")
}

#[cfg(target_os = "android")]
pub fn run() {
    unreachable!("use android_main on Android");
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: android_activity::AndroidApp) {
    gpui_mobile::android::init_logger();
    gpui_mobile::android::jni::install_panic_hook();

    let _platform = gpui_mobile::android::jni::init_platform(&app);
    let Some(shared) = gpui_mobile::android::jni::shared_platform() else {
        log::error!("tamuco: shared_platform() returned None — aborting");
        return;
    };

    gpui::Application::with_platform(shared.into_rc()).run(|cx: &mut gpui::App| {
        crate::client::app::bootstrap(cx);
        crate::client::app::open_main_window(cx);
    });
}
