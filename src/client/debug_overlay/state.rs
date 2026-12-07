//! Capture state for the debug overlay: the process-global ring buffer, the
//! `log::Log` wrapper that fills it, and the drawer rows that toggle and clear
//! the panel.
//!
//! The parent module keeps the public surface; everything here is an
//! implementation detail except the three exported entry points, which the
//! parent re-exports under their original paths.
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use gpui::{Context, Div, Stateful, div, prelude::*, px};

use super::{CAPTURE_CAPACITY, CAPTURE_PREFIX};
use crate::client::frames::main::MainView;
use crate::client::theme::Theme;

/// Captured renderer lines, oldest first. Bounded by [`CAPTURE_CAPACITY`].
static CAPTURED: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Installs the capture logger. Call once, before the platform logger.
///
/// On Android the wrapper owns an `android_logger` instance with the same tag
/// and level `gpui-mobile` uses, so the wrapper both forwards to logcat and
/// captures. The `gpui_mobile::android::init_logger()` call that follows then
/// fails to install (a debug record is dropped) and changes nothing. On
/// desktop there is no logger today; the wrapper prints records to stderr so a
/// dev build still shows them.
pub fn install_logger() {
    static LOGGER: OnceLock<CaptureLogger> = OnceLock::new();
    let logger = LOGGER.get_or_init(CaptureLogger::new);
    if log::set_logger(logger).is_ok() {
        log::set_max_level(log::LevelFilter::Info);
        // The vendor installer would have written this line after winning
        // `set_logger`; it now loses the race, so keep the record identical.
        #[cfg(target_os = "android")]
        log::info!("gpui-android logger initialised");
    }
}

pub(super) struct CaptureLogger {
    #[cfg(target_os = "android")]
    inner: android_logger::AndroidLogger,
}

impl CaptureLogger {
    pub(super) fn new() -> Self {
        Self {
            #[cfg(target_os = "android")]
            inner: android_logger::AndroidLogger::new(
                android_logger::Config::default()
                    .with_max_level(log::LevelFilter::Info)
                    .with_tag("gpui-android"),
            ),
        }
    }
}

impl log::Log for CaptureLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        #[cfg(target_os = "android")]
        {
            self.inner.enabled(metadata)
        }
        #[cfg(not(target_os = "android"))]
        {
            metadata.level() <= log::Level::Info
        }
    }

    fn log(&self, record: &log::Record) {
        if record.level() <= log::Level::Info {
            // Format once and keep the string: the ring buffer stores lines,
            // not `Arguments`, so the overlay can read them without the
            // renderer's formatting context.
            let message = record.args().to_string();
            if message.starts_with(CAPTURE_PREFIX) {
                store(&message);
            }
        }

        #[cfg(target_os = "android")]
        self.inner.log(record);
        #[cfg(not(target_os = "android"))]
        {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "[{}] {}",
                record.level(),
                record.args()
            );
        }
    }

    fn flush(&self) {
        #[cfg(target_os = "android")]
        self.inner.flush();
    }
}

pub(super) fn store(message: &str) {
    let mut lines = CAPTURED.lock().unwrap_or_else(|poison| poison.into_inner());
    if lines.len() == CAPTURE_CAPACITY {
        lines.pop_front();
    }
    lines.push_back(message.to_string());
}

/// Drops every captured line. Called from the drawer's "Clear lines" action.
pub fn clear_captured() {
    CAPTURED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear();
}

pub(super) fn snapshot() -> Vec<String> {
    CAPTURED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .iter()
        .cloned()
        .collect()
}

/// Bottom section of the left drawer. The caller inserts a flexible spacer
/// before it so it sits below the settings shortcuts, not inside the list.
pub fn drawer_section(theme: &Theme, overlay_open: bool, cx: &mut Context<MainView>) -> Div {
    let toggle = drawer_row("debug-overlay-toggle", "Overlay", theme)
        .on_click(cx.listener(MainView::toggle_debug_overlay))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(if overlay_open {
                    theme.colors.accent.rgba()
                } else {
                    theme.colors.text_muted.rgba()
                })
                .child(if overlay_open { "On" } else { "Off" }),
        );
    // A second, deliberately small action: the panel only shows what it saw,
    // and the ring keeps old lines so a cleared screen fills again in ~2 s.
    let clear = drawer_row("debug-overlay-clear", "Clear lines", theme)
        .on_click(cx.listener(MainView::clear_debug_overlay));

    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .border_t_1()
        .border_color(theme.colors.divider.rgba())
        .p(px(theme.metrics.small_spacing))
        .child(
            div()
                .px(px(theme.metrics.small_spacing))
                .py(px(6.0))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Debug"),
        )
        .child(toggle)
        .child(clear)
}

fn drawer_row(id: &'static str, label: &'static str, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme.metrics.spacing))
        .h(px(36.0))
        .px(px(theme.metrics.small_spacing + 2.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .text_size(px(theme.metrics.font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .hover(|style| {
            style
                .bg(theme.colors.hover.rgba())
                .text_color(theme.colors.text_primary.rgba())
        })
        .child(label)
}
