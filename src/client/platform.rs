//! Thin platform shims for gaps in gpui 0.2.2.

use std::path::Path;

use gpui::Window;

/// Shows a downloaded attachment in the platform file manager. On Windows
/// this opens Explorer with the file selected; on Android the cache is private
/// to the app, so there is no system path to reveal yet.
pub fn reveal_file(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        // `explorer` expects `/select,<path>` as one argument.
        let _ = std::process::Command::new("explorer")
            .arg("/select,")
            .arg(path)
            .spawn();
    }

    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn();
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let parent = path.parent().unwrap_or(path);
        let _ = std::process::Command::new("xdg-open").arg(parent).spawn();
    }

    #[cfg(not(any(
        target_os = "windows",
        target_os = "macos",
        all(unix, not(target_os = "macos"))
    )))]
    {
        let _ = path;
    }
}

/// Maximize ⇄ restore, matching the native title-bar behavior.
///
/// gpui's `zoom_window()` on Windows only ever sends `SW_MAXIMIZE`; there is
/// no public restore/set-bounds API. When the window is already maximized we
/// send the native `SW_RESTORE` command instead, which makes Windows put the
/// window back to the size and position it had before maximizing.
pub fn toggle_maximize(window: &Window) {
    if window.is_maximized() {
        restore_window();
    } else {
        window.zoom_window();
    }
}

#[cfg(target_os = "windows")]
fn restore_window() {
    const SW_RESTORE: i32 = 9;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetForegroundWindow() -> *mut core::ffi::c_void;
        /// Posted, not sent: size/resize messages are delivered after the
        /// current click dispatch finishes, so GPUI's app lock is free when
        /// `bounds_changed` runs and the layout picks up the restored size.
        fn ShowWindowAsync(hwnd: *mut core::ffi::c_void, n_cmd_show: i32) -> i32;
    }

    // The click that reached us happened on this window, so it is the
    // foreground window at callback time.
    unsafe {
        ShowWindowAsync(GetForegroundWindow(), SW_RESTORE);
    }
}

#[cfg(not(target_os = "windows"))]
fn restore_window() {
    // No restore API on this platform in gpui 0.2.2; stay maximized.
}
