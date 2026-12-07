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

mod render;
mod state;
#[cfg(test)]
mod tests;

/// How many captured lines are kept. The 2 s summary plus its probe lines is
/// five records, so this holds a little under a minute of history.
const CAPTURE_CAPACITY: usize = 32;
/// Only records whose message starts with this are captured.
const CAPTURE_PREFIX: &str = "gpui-wgpu";
/// Number of `probe quad` lines shown in the overlay.
const QUAD_LINES: usize = 4;

pub use render::overlay;
pub use state::{clear_captured, drawer_section, install_logger};
