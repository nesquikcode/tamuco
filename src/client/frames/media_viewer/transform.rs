//! Gestures and pixel transforms for the fullscreen viewer.
//!
//! Zoom and pan are pure geometry: the picture is laid out at its fitted size,
//! then scaled around the centre by `zoom` and shifted by `pan`, clipped to the
//! media rectangle. Panning can never move a picture edge inside that
//! rectangle, so the viewer never shows the backdrop through a "hole" at the
//! side of a zoomed photo.
//!
//! Rotation is applied to the pixels instead of the layout because this GPUI
//! snapshot has no transform for raster sprites. Photos are displayed from the
//! bounded chat thumbnail (512 px), so decoding, rotating and re-encoding one
//! is cheap and happens only when the quarter turn changes.

use std::io::Cursor;
use std::sync::Arc;

use gpui::{Image, ImageFormat, PinchEvent, ScrollDelta};

use crate::client::net::NetState;
use crate::client::thumbnail;

use super::MediaItem;

/// Smallest and largest zoom relative to the fitted picture.
pub const MIN_ZOOM: f32 = 1.0;
pub const MAX_ZOOM: f32 = 4.0;

/// What a two-finger gesture asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PinchAction {
    /// Multiply the zoom by `1 + delta`.
    Zoom(f32),
    /// Turn the picture by whole 90° steps; positive is clockwise.
    Rotate(isize),
}

/// Reads gpui's `PinchEvent`. Android encodes a twist as a pinch carrying the
/// shift modifier and whole quarter turns in `delta` (see gpui-mobile's
/// `pinch` module); every other pinch is a zoom step.
pub fn pinch_action(event: &PinchEvent) -> PinchAction {
    if event.modifiers.shift {
        let turns = event.delta.round() as isize;
        if turns == 0 {
            PinchAction::Zoom(0.0)
        } else {
            PinchAction::Rotate(turns)
        }
    } else {
        PinchAction::Zoom(event.delta)
    }
}

/// Converts a wheel step into a signed number of notches. Line deltas are
/// already notches; pixel deltas are used by precise trackpads and are
/// normalized so a normal swipe is one page.
pub fn scroll_steps(delta: &ScrollDelta) -> f32 {
    match delta {
        ScrollDelta::Lines(point) => point.y,
        ScrollDelta::Pixels(point) => f32::from(point.y) / 60.0,
    }
}

/// Clamps a requested pan to the part of the picture that hangs outside the
/// media rectangle at the current zoom.
pub fn clamp_pan(pan: (f32, f32), width: f32, height: f32, zoom: f32) -> (f32, f32) {
    let over_x = ((width * zoom - width) * 0.5).max(0.0);
    let over_y = ((height * zoom - height) * 0.5).max(0.0);
    (pan.0.clamp(-over_x, over_x), pan.1.clamp(-over_y, over_y))
}

/// The picture a photo item shows: the cached chat thumbnail, or the preview
/// embedded in the message until the original arrives.
pub fn photo_image(net: &NetState, item: &MediaItem) -> Option<Arc<Image>> {
    net.cached_file(&item.sha256)
        .and_then(|path| thumbnail::chat_image(&item.sha256, &path))
        .or_else(|| item.preview.clone())
}

/// Re-encodes `image` rotated by `turns` clockwise quarter turns. Returns the
/// original image for a zero turn and `None` if the bytes cannot be decoded.
pub fn rotate_image(image: &Arc<Image>, turns: u8) -> Option<Arc<Image>> {
    let turns = turns % 4;
    if turns == 0 {
        return Some(image.clone());
    }
    let decoded = image::load_from_memory(&image.bytes).ok()?;
    let decoded = match turns {
        1 => decoded.rotate90(),
        2 => decoded.rotate180(),
        _ => decoded.rotate270(),
    };
    let mut bytes = Vec::new();
    decoded
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Jpeg)
        .ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TouchPhase, point, px};

    fn pinch(delta: f32, shift: bool) -> PinchEvent {
        PinchEvent {
            position: point(px(1.0), px(1.0)),
            delta,
            modifiers: Modifiers {
                shift,
                ..Default::default()
            },
            phase: TouchPhase::Moved,
        }
    }

    #[test]
    fn pinch_without_shift_zooms() {
        assert_eq!(pinch_action(&pinch(0.25, false)), PinchAction::Zoom(0.25));
    }

    #[test]
    fn shifted_pinch_rotates_by_quarter_turns() {
        assert_eq!(pinch_action(&pinch(1.0, true)), PinchAction::Rotate(1));
        assert_eq!(pinch_action(&pinch(-1.0, true)), PinchAction::Rotate(-1));
    }

    #[test]
    fn shifted_zero_pinch_is_a_no_op() {
        assert_eq!(pinch_action(&pinch(0.0, true)), PinchAction::Zoom(0.0));
    }

    #[test]
    fn wheel_lines_are_notches() {
        assert_eq!(scroll_steps(&ScrollDelta::Lines(point(0.0, -1.0))), -1.0);
        assert_eq!(scroll_steps(&ScrollDelta::Lines(point(0.0, 2.0))), 2.0);
    }

    #[test]
    fn pixel_wheel_is_normalized() {
        assert_eq!(
            scroll_steps(&ScrollDelta::Pixels(point(px(0.0), px(-120.0)))),
            -2.0
        );
    }

    #[test]
    fn pan_is_bounded_by_the_picture_overhang() {
        // 100 px wide at 2x leaves 50 px hanging on each side.
        assert_eq!(clamp_pan((20.0, 0.0), 100.0, 100.0, 2.0), (20.0, 0.0));
        assert_eq!(clamp_pan((80.0, 0.0), 100.0, 100.0, 2.0), (50.0, 0.0));
        assert_eq!(clamp_pan((-80.0, 0.0), 100.0, 100.0, 2.0), (-50.0, 0.0));
        // A fitted picture cannot move at all.
        assert_eq!(clamp_pan((10.0, 10.0), 100.0, 100.0, 1.0), (0.0, 0.0));
    }

    fn gradient(width: u32, height: u32) -> Arc<Image> {
        let mut image = image::RgbaImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255]);
        }
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        Arc::new(Image::from_bytes(ImageFormat::Png, bytes))
    }

    #[test]
    fn a_quarter_turn_swaps_dimensions() {
        let source = gradient(40, 20);
        let rotated = rotate_image(&source, 1).expect("rotate");
        let decoded = image::load_from_memory(&rotated.bytes).expect("decode");
        assert_eq!(decoded.width(), 20);
        assert_eq!(decoded.height(), 40);
    }

    #[test]
    fn a_full_turn_keeps_the_dimensions() {
        let source = gradient(40, 20);
        let rotated = rotate_image(&source, 4).expect("rotate");
        assert_eq!(rotated.bytes, source.bytes);
    }
}
