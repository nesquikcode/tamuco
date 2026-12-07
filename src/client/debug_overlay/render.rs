//! Paint pass for the debug overlay: the metrics panel, its rows and grid
//! cells, and the parsers that turn captured renderer lines into those cells.
use gpui::{Div, Rgba, div, prelude::*, px};

use super::QUAD_LINES;
use super::state::snapshot;
use crate::client::layout::Layout;
use crate::client::theme::Theme;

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

pub(super) fn last_line<'a>(lines: &'a [String], prefix: &str) -> Option<&'a str> {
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

pub(super) struct FrameSummary {
    pub(super) summary: Vec<(String, String)>,
    pub(super) scene: Vec<(String, String)>,
}

/// Parses one `gpui-wgpu frames=… probe_scene=…` line. Values stay verbatim
/// (including `-1.00` and the `ms` suffix) because they are compared between
/// builds.
pub(super) fn parse_frame(line: &str) -> Option<FrameSummary> {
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
