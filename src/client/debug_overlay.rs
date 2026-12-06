//! Dev-only renderer metrics overlay.
//!
//! The Android renderer (`vendor/gpui-pre-wgpu`) already logs a two-second
//! frame summary through `log::info!`, plus the `probe_scene` pixel breakdown
//! and the largest quads of the probed frame. Reading that on a device without
//! a usable logcat is painful, so this module captures those lines and renders
//! them as a read-only panel over the UI.
//!
//! Capture is a `log::Log` wrapper ([`install_logger`]) that forwards every
//! record to the platform logger (so logcat keeps its output) and additionally
//! stores the last [`CAPTURE_CAPACITY`] messages that start with `gpui-wgpu` in
//! a fixed-capacity ring buffer.
//!
//! Refresh: the overlay renders whatever the ring buffer holds at paint time.
//! No new timer is needed — `MainView::refresh_statuses` already forces a
//! repaint every 500 ms for the net workers, so a new renderer line shows up
//! within half a second without waking the view at 60 fps.
//!
//! The panel is measurably expensive, because it is a large translucent sheet:
//! on the test device (Mali-G57 MC2, 1080x2292) the first version covered
//! 1056x1578 device pixels and added ~5 ms of GPU time per frame, dropping the
//! theme page from ~100 fps to ~64. Two rules keep it affordable:
//!
//! - The background must stay a **plain** quad: no border and no corner radius.
//!   Both move it to the general SDF shader, which costs several times more per
//!   pixel than the flat-fill path on this class of GPU.
//! - It only shows what fits: the summary, the scene breakdown, the largest
//!   quads and the adapter line. The present-mode and surface records are left
//!   to logcat; repeating them only grew the sheet.
//!
//! Everything here is behind the `debug-overlay` feature; a build without it
//! has neither the drawer section nor the capture logger.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use gpui::{Context, Div, Rgba, Stateful, div, prelude::*, px};

use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::theme::Theme;

/// How many captured lines are kept. The 2 s summary plus its probe lines is
/// five records, so this holds a little under a minute of history.
const CAPTURE_CAPACITY: usize = 32;
/// Only records whose message starts with this are captured.
const CAPTURE_PREFIX: &str = "gpui-wgpu";
/// Number of `probe quad` lines shown in the overlay.
const QUAD_LINES: usize = 4;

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

struct CaptureLogger {
    #[cfg(target_os = "android")]
    inner: android_logger::AndroidLogger,
}

impl CaptureLogger {
    fn new() -> Self {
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

fn store(message: &str) {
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

fn snapshot() -> Vec<String> {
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

/// Read-only metrics panel. Absolute, no id, no handlers and no focus handle,
/// so it neither participates in layout nor intercepts pointer or key input.
pub fn overlay(theme: &Theme, layout: Layout) -> Div {
    let lines = snapshot();
    let font = (theme.metrics.small_font_size - 2.0).max(8.0);
    let width = (layout.width - 8.0).clamp(160.0, 420.0);
    let padding = theme.metrics.small_spacing;
    let gap = 8.0;
    let cell_width = ((width - padding * 2.0 - gap) / 2.0).max(56.0);

    let mut panel = div()
        .absolute()
        .top(px(4.0))
        .left(px(4.0))
        .w(px(width))
        .max_h(px((layout.height * 0.62).max(80.0)))
        .overflow_hidden()
        .p(px(padding))
        // No border and no corner radius on purpose: either one sends the quad
        // to the renderer's general SDF shader, and a panel this large then
        // costs several milliseconds of GPU time per frame (see the module
        // docs). A flat translucent fill takes the cheap blended path.
        .bg(Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.72,
        })
        // Deliberately no `font_family("monospace")`: Android has no such
        // family in its font database, and gpui only warns and falls back when
        // its fallback stack is non-empty. There the family does not resolve
        // and `TextSystem::resolve_font_uncached` panics, taking the app down
        // as soon as the panel appears. The app's own font is fine for numbers.
        .text_size(px(font))
        .text_color(theme.colors.text_primary.rgba())
        .child(
            div()
                .flex()
                .justify_between()
                .gap(px(gap))
                .child("gpui-wgpu")
                .child(
                    div()
                        .text_color(theme.colors.text_muted.rgba())
                        .child(format!("{} lines", lines.len())),
                ),
        );

    match lines.iter().rev().find_map(|line| parse_frame(line)) {
        Some(frame) => {
            panel = panel.child(grid(frame.summary, cell_width, gap, theme));
            panel = panel.child(subtitle("scene", theme));
            if frame.scene.is_empty() {
                panel = panel.child(muted_row("no probe this window", theme));
            } else {
                panel = panel.child(grid(frame.scene, cell_width, gap, theme));
            }
        }
        None => {
            panel = panel.child(muted_row("waiting for the first summary…", theme));
        }
    }

    let quads: Vec<&str> = lines
        .iter()
        .rev()
        .filter_map(|line| line.strip_prefix("gpui-wgpu probe quad "))
        .take(QUAD_LINES)
        .collect();
    if !quads.is_empty() {
        panel = panel.child(subtitle("quads", theme));
        // Newest first, as captured.
        for quad in quads {
            panel = panel.child(clipped_row(quad, theme));
        }
    }

    if let Some(device) = last_line(&lines, "gpui-wgpu: ") {
        panel = panel.child(subtitle("device", theme));
        panel = panel.child(clipped_row(device, theme));
    }

    panel
}

fn subtitle(label: &'static str, theme: &Theme) -> Div {
    div()
        .pt(px(4.0))
        .text_color(theme.colors.text_muted.rgba())
        .child(label)
}

fn muted_row(text: impl Into<gpui::SharedString>, theme: &Theme) -> Div {
    div()
        .text_color(theme.colors.text_muted.rgba())
        .child(text.into())
}

fn clipped_row(text: &str, theme: &Theme) -> Div {
    div()
        .truncate()
        .text_color(theme.colors.text_secondary.rgba())
        .child(text.to_string())
}

fn last_line<'a>(lines: &'a [String], prefix: &str) -> Option<&'a str> {
    lines
        .iter()
        .rev()
        .find(|line| line.starts_with(prefix))
        .map(|line| line.as_str())
}

/// Two `label value` cells per row. Long values are clipped by the cell width
/// so a wider number never reflows the panel.
fn grid(cells: Vec<(String, String)>, cell_width: f32, gap: f32, theme: &Theme) -> Div {
    let mut grid = div().flex().flex_wrap().gap(px(2.0)).pt(px(2.0));
    for (label, value) in cells {
        grid = grid.child(
            div()
                .flex()
                .items_center()
                .gap(px(gap / 2.0))
                .w(px(cell_width))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(theme.colors.text_muted.rgba())
                        .child(label),
                )
                .child(div().flex_1().min_w(px(0.0)).truncate().child(value)),
        );
    }
    grid
}

struct FrameSummary {
    summary: Vec<(String, String)>,
    scene: Vec<(String, String)>,
}

/// Parses one `gpui-wgpu frames=… probe_scene=…` line. Values stay verbatim
/// (including `-1.00` and the `ms` suffix) because they are compared between
/// builds.
fn parse_frame(line: &str) -> Option<FrameSummary> {
    let mut tokens = line.strip_prefix("gpui-wgpu ")?.split_whitespace();
    let mut values: Vec<(&str, &str)> = Vec::new();
    for token in tokens.by_ref() {
        let (key, value) = token.split_once('=')?;
        values.push((key, value));
    }

    let scene = values
        .iter()
        .find(|(key, _)| *key == "probe_scene")
        .map(|(_, value)| parse_scene(value))
        .unwrap_or_default();

    let mut summary = Vec::new();
    for key in [
        "frames",
        "fps",
        "interval",
        "acquire",
        "render",
        "present",
        "other",
        "max_interval",
        "probe_drain",
        "probe_gpu",
        "probe_present",
        "acquire>8ms",
        "present>2ms",
    ] {
        if let Some((_, value)) = values.iter().find(|(name, _)| *name == key) {
            summary.push((key.to_string(), value.to_string()));
        }
    }

    Some(FrameSummary { summary, scene })
}

/// `q40/5.0M,qx5.0M,qo12/4.6M,…` -> labelled cells. The numbers are not
/// reformatted; only the `q`/`qx` keys gain a readable name.
fn parse_scene(value: &str) -> Vec<(String, String)> {
    if value.is_empty() || value == "-" {
        return Vec::new();
    }

    let mut cells = Vec::new();
    for part in value.split(',') {
        let (label, rest) = if let Some(rest) = part.strip_prefix("qx") {
            ("raster", rest)
        } else if let Some(rest) = part.strip_prefix("qo") {
            ("opaque", rest)
        } else if let Some(rest) = part.strip_prefix("qb") {
            ("blend", rest)
        } else if let Some(rest) = part.strip_prefix("qc") {
            ("complex", rest)
        } else if let Some(rest) = part.strip_prefix('q') {
            ("quads", rest)
        } else if let Some(rest) = part.strip_prefix('s') {
            ("shadow", rest)
        } else if let Some(rest) = part.strip_prefix('p') {
            ("paths", rest)
        } else if let Some(rest) = part.strip_prefix('m') {
            ("mono", rest)
        } else if let Some(rest) = part.strip_prefix('u') {
            ("subpx", rest)
        } else if let Some(rest) = part.strip_prefix('c') {
            ("poly", rest)
        } else {
            continue;
        };
        cells.push((label.to_string(), rest.to_string()));
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::Log as _;

    /// The capture ring is global; serialize the two tests that touch it.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    const FRAME: &str = "gpui-wgpu frames=32 fps=15.9 acquire=0.10ms acquire>8ms=0 render=1.20ms present=1.49ms present>2ms=7 other=60.41ms interval=62.95ms max_interval=508.44ms probe_drain=0.25ms probe_gpu=4.42ms probe_present=1.30ms probe_scene=q40/5.0M,qx5.0M,qo12/4.6M,qb1/0.4M,qc27/0.1M,s0/0.0M,p1/0.0M/18v,m112/0.1M,u0/0.0M,c1/0.0M";
    const FRAME_NO_PROBE: &str = "gpui-wgpu frames=32 fps=15.9 acquire=-1.00ms acquire>8ms=0 render=-1.00ms present=-1.00ms present>2ms=0 other=-1.00ms interval=62.95ms max_interval=508.44ms probe_drain=-1.00ms probe_gpu=-1.00ms probe_present=-1.00ms probe_scene=-";

    #[test]
    fn parses_the_frame_line_verbatim() {
        let frame = parse_frame(FRAME).expect("frame line");
        let get = |label: &str| {
            frame
                .summary
                .iter()
                .find(|(name, _)| name == label)
                .map(|(_, value)| value.as_str())
                .unwrap()
        };

        assert_eq!(get("fps"), "15.9");
        assert_eq!(get("acquire"), "0.10ms");
        assert_eq!(get("render"), "1.20ms");
        assert_eq!(get("interval"), "62.95ms");
        assert_eq!(get("max_interval"), "508.44ms");
        assert_eq!(get("probe_gpu"), "4.42ms");
        assert_eq!(get("frames"), "32");
        // `probe_scene` becomes its own breakdown, not a cell.
        assert!(!frame.summary.iter().any(|(name, _)| name == "probe_scene"));
    }

    #[test]
    fn parses_the_scene_breakdown() {
        let frame = parse_frame(FRAME).expect("frame line");
        let get = |label: &str| {
            frame
                .scene
                .iter()
                .find(|(name, _)| name == label)
                .map(|(_, value)| value.as_str())
                .unwrap()
        };

        assert_eq!(get("quads"), "40/5.0M");
        assert_eq!(get("raster"), "5.0M");
        assert_eq!(get("opaque"), "12/4.6M");
        assert_eq!(get("complex"), "27/0.1M");
        assert_eq!(get("shadow"), "0/0.0M");
        assert_eq!(get("paths"), "1/0.0M/18v");
        assert_eq!(get("mono"), "112/0.1M");
        assert_eq!(get("poly"), "1/0.0M");
    }

    #[test]
    fn missing_probe_is_an_empty_breakdown() {
        let frame = parse_frame(FRAME_NO_PROBE).expect("frame line");
        assert!(frame.scene.is_empty());
        assert_eq!(
            frame
                .summary
                .iter()
                .find(|(name, _)| name == "probe_gpu")
                .map(|(_, value)| value.as_str()),
            Some("-1.00ms")
        );
    }

    #[test]
    fn only_gpui_wgpu_lines_are_captured() {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        clear_captured();
        let logger = CaptureLogger::new();
        for message in [
            "gpui-wgpu frames=1 fps=60.0",
            "unrelated",
            "gpui-wgpu probe quad 1x2@0,0 alpha=1.00",
        ] {
            logger.log(
                &log::Record::builder()
                    .args(format_args!("{message}"))
                    .level(log::Level::Info)
                    .target("test")
                    .build(),
            );
        }
        let lines = snapshot();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("gpui-wgpu frames="));
        assert_eq!(
            last_line(&lines, "gpui-wgpu probe quad "),
            Some("gpui-wgpu probe quad 1x2@0,0 alpha=1.00")
        );
        clear_captured();
    }

    #[test]
    fn capture_ring_is_bounded() {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        clear_captured();
        for index in 0..(CAPTURE_CAPACITY + 5) {
            store(&format!("gpui-wgpu line={index}"));
        }
        let lines = snapshot();
        assert_eq!(lines.len(), CAPTURE_CAPACITY);
        assert_eq!(lines[0], "gpui-wgpu line=5");
        clear_captured();
    }
}
