//! Shared hand-drawn navigation icons.
//!
//! The icons are painted with `canvas` and stroke `PathBuilder` geometry rather
//! than text glyphs, so they render identically on every platform. The bundled
//! Android font does not carry arrow characters such as `←`, which is why the
//! back arrow used to look broken there.

use gpui::{IntoElement, PathBuilder, Rgba, canvas, point, prelude::*, px};

/// Left-pointing back arrow: a horizontal shaft with two head strokes.
///
/// The geometry is normalized to the square the canvas is given, so callers
/// only choose the box `size` and `color`. Both the drawer card and the mobile
/// chat header use this same shape so the affordance stays consistent.
pub fn back_icon(color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let thickness = px((size * 0.12).max(1.5));

            let mut arrow = PathBuilder::stroke(thickness);
            // Shaft.
            arrow.move_to(point(px(left + width * 0.64), px(top + height * 0.50)));
            arrow.line_to(point(px(left + width * 0.34), px(top + height * 0.50)));
            // Upper head stroke.
            arrow.move_to(point(px(left + width * 0.34), px(top + height * 0.50)));
            arrow.line_to(point(px(left + width * 0.50), px(top + height * 0.32)));
            // Lower head stroke.
            arrow.move_to(point(px(left + width * 0.34), px(top + height * 0.50)));
            arrow.line_to(point(px(left + width * 0.50), px(top + height * 0.68)));
            if let Ok(path) = arrow.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
}
