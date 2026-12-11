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

/// Three horizontal dots, used by the chat-settings button in the header.
///
/// Each dot is a small filled octagon: `PathBuilder` has no circle primitive,
/// and eight segments already look round at icon sizes.
pub fn more_icon(color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let radius = size * 0.09;
            let mut dots = PathBuilder::fill();
            for x in [0.22_f32, 0.5, 0.78] {
                let cx = left + width * x;
                let cy = top + height * 0.5;
                let points: Vec<_> = (0..8)
                    .map(|step| {
                        let angle = step as f32 / 8.0 * std::f32::consts::TAU;
                        point(px(cx + radius * angle.cos()), px(cy + radius * angle.sin()))
                    })
                    .collect();
                dots.add_polygon(&points, true);
            }
            if let Ok(path) = dots.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
}

/// Diagonal pencil with a triangular tip, used by the chat avatar button.
pub fn pencil_icon(color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let point_at = |x: f32, y: f32| point(px(left + width * x), px(top + height * y));

            let mut pencil = PathBuilder::fill();
            // Tip.
            pencil.move_to(point_at(0.88, 0.12));
            pencil.line_to(point_at(0.66, 0.20));
            pencil.line_to(point_at(0.80, 0.34));
            pencil.close();
            // Shaft down to the eraser end.
            pencil.move_to(point_at(0.66, 0.20));
            pencil.line_to(point_at(0.18, 0.68));
            pencil.line_to(point_at(0.32, 0.82));
            pencil.line_to(point_at(0.80, 0.34));
            pencil.close();
            if let Ok(path) = pencil.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
}
