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
    /// Turn the picture by `quarters` quarter turns; the value is fractional,
    /// so the picture follows the fingers smoothly.
    Rotate(f32),
    /// The twisting pair separated: settle on the nearest quarter turn.
    RotateEnd,
}

/// Reads gpui's `PinchEvent`. Android encodes a twist as a pinch carrying the
/// shift modifier and the angle change in `delta` (see gpui-mobile's `pinch`
/// module), measured in quarter turns; `delta == 0` marks the end of a twist.
/// Every other pinch is a zoom step.
pub fn pinch_action(event: &PinchEvent) -> PinchAction {
    if event.modifiers.shift {
        if event.delta == 0.0 {
            PinchAction::RotateEnd
        } else {
            PinchAction::Rotate(event.delta)
        }
    } else {
        PinchAction::Zoom(event.delta)
    }
}

/// Nearest absolute multiple of a quarter turn.
pub fn snap_quarter(angle: f32) -> f32 {
    (angle / std::f32::consts::FRAC_PI_2).round() * std::f32::consts::FRAC_PI_2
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

/// Clamps a requested pan so the picture edges stay on the screen edges.
///
/// `pan` is the offset of the picture centre from the frame centre. The
/// picture may only move along an axis while it is larger than the frame on
/// that axis; the free travel is half the overhang, so a picture edge can
/// reach the frame edge but never cross it. At or below the fitted size the
/// picture is locked to the centre, which keeps the backdrop out of view.
pub fn clamp_pan(
    pan: (f32, f32),
    draw_width: f32,
    draw_height: f32,
    frame_width: f32,
    frame_height: f32,
) -> (f32, f32) {
    let over_x = ((draw_width - frame_width) * 0.5).max(0.0);
    let over_y = ((draw_height - frame_height) * 0.5).max(0.0);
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
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY);
    encoder.encode_image(&decoded).ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes)))
}

/// Long side cap of the raster painted while a twist is in progress. It matches
/// the chat thumbnail cap, so the gesture raster carries the same detail as the
/// settled quarter-turn image instead of looking soft next to it.
pub const PREVIEW_MAX: u32 = 512;

/// JPEG quality of the gesture raster and the settled quarter turn. Matches the
/// chat thumbnail encoder: re-encoding at the default 75 left visible block
/// noise on flat areas.
const JPEG_QUALITY: u8 = 85;

/// Angle step of the twist preview. The raster is rebuilt only when the
/// displayed angle crosses a step, which bounds the work per gesture frame.
const PREVIEW_STEP: f32 = std::f32::consts::PI / 45.0;

/// Quantizes a display angle to the twist-preview step.
pub fn quantize_angle(angle: f32) -> f32 {
    (angle / PREVIEW_STEP).round() * PREVIEW_STEP
}

/// Decodes a chat thumbnail into the small RGBA bitmap the twist preview is
/// rotated from. One decode per gesture keeps the fractional rotation cheap.
/// The long side is capped at [`PREVIEW_MAX`] with the source aspect kept: a
/// square cap would squeeze a portrait or panorama and the rotated raster would
/// no longer line up with the fitted picture.
pub fn preview_source(image: &Arc<Image>) -> Option<image::RgbaImage> {
    let decoded = image::load_from_memory(&image.bytes).ok()?.to_rgba8();
    let (width, height) = decoded.dimensions();
    let longest = width.max(height);
    if longest <= PREVIEW_MAX {
        return Some(decoded);
    }
    let scale = PREVIEW_MAX as f32 / longest as f32;
    let target_width = ((width as f32 * scale).round() as u32).max(1);
    let target_height = ((height as f32 * scale).round() as u32).max(1);
    Some(image::imageops::resize(
        &decoded,
        target_width,
        target_height,
        image::imageops::FilterType::Triangle,
    ))
}

/// Rotates a small bitmap by an arbitrary `angle` (clockwise radians) onto a
/// black canvas and encodes it as a JPEG. Used only while a twist is in
/// progress: GPUI can paint raster images on the axes only, so the pixels are
/// turned here. Black corners are invisible against the viewer backdrop and
/// JPEG encoding keeps one gesture frame cheap.
pub fn rotate_preview(source: &image::RgbaImage, angle: f32) -> Option<Arc<Image>> {
    let (width, height) = source.dimensions();
    if width == 0 || height == 0 {
        return None;
    }
    let (sin, cos) = angle.sin_cos();
    let out_width = (width as f32 * cos.abs() + height as f32 * sin.abs())
        .ceil()
        .max(1.0) as u32;
    let out_height = (height as f32 * cos.abs() + width as f32 * sin.abs())
        .ceil()
        .max(1.0) as u32;
    let mut rotated = image::RgbImage::new(out_width, out_height);

    let source_center = (width as f32 * 0.5, height as f32 * 0.5);
    let target_center = (out_width as f32 * 0.5, out_height as f32 * 0.5);
    for y in 0..out_height {
        for x in 0..out_width {
            // Map the target pixel back through the inverse rotation.
            let dx = x as f32 + 0.5 - target_center.0;
            let dy = y as f32 + 0.5 - target_center.1;
            let sx = source_center.0 + dx * cos + dy * sin;
            let sy = source_center.1 - dx * sin + dy * cos;
            let pixel = sample_bilinear(source, sx, sy);
            let alpha = pixel[3] as f32 / 255.0;
            rotated.put_pixel(
                x,
                y,
                image::Rgb([
                    (f32::from(pixel[0]) * alpha).round() as u8,
                    (f32::from(pixel[1]) * alpha).round() as u8,
                    (f32::from(pixel[2]) * alpha).round() as u8,
                ]),
            );
        }
    }

    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY);
    encoder
        .encode_image(&image::DynamicImage::ImageRgb8(rotated))
        .ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes)))
}

/// Bilinear sample with premultiplied alpha, so the transparent corners of the
/// rotated rectangle blend without a dark fringe.
fn sample_bilinear(source: &image::RgbaImage, x: f32, y: f32) -> image::Rgba<u8> {
    let width = source.width() as i64;
    let height = source.height() as i64;
    let x0 = x.floor() as i64;
    let y0 = y.floor() as i64;
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;

    let mut rgb = [0.0_f32; 3];
    let mut alpha = 0.0_f32;
    for (dx, dy, weight) in [
        (0, 0, (1.0 - fx) * (1.0 - fy)),
        (1, 0, fx * (1.0 - fy)),
        (0, 1, (1.0 - fx) * fy),
        (1, 1, fx * fy),
    ] {
        let sample_x = x0 + dx;
        let sample_y = y0 + dy;
        if weight <= 0.0 || sample_x < 0 || sample_y < 0 || sample_x >= width || sample_y >= height
        {
            continue;
        }
        let pixel = source.get_pixel(sample_x as u32, sample_y as u32).0;
        let sample_alpha = pixel[3] as f32 * weight;
        for channel in 0..3 {
            rgb[channel] += pixel[channel] as f32 * sample_alpha;
        }
        alpha += sample_alpha;
    }

    if alpha <= 0.0 {
        return image::Rgba([0, 0, 0, 0]);
    }
    image::Rgba([
        (rgb[0] / alpha).round().clamp(0.0, 255.0) as u8,
        (rgb[1] / alpha).round().clamp(0.0, 255.0) as u8,
        (rgb[2] / alpha).round().clamp(0.0, 255.0) as u8,
        alpha.round().clamp(0.0, 255.0) as u8,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TouchPhase, point, px};
    use std::io::Cursor;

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
    fn shifted_pinch_rotates_by_the_twist() {
        assert_eq!(pinch_action(&pinch(1.0, true)), PinchAction::Rotate(1.0));
        assert_eq!(pinch_action(&pinch(-1.0, true)), PinchAction::Rotate(-1.0));
        assert_eq!(pinch_action(&pinch(0.5, true)), PinchAction::Rotate(0.5));
    }

    #[test]
    fn shifted_zero_pinch_ends_a_twist() {
        assert_eq!(pinch_action(&pinch(0.0, true)), PinchAction::RotateEnd);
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
    fn pan_is_bounded_by_the_screen_overhang() {
        // A 200 px picture in a 100 px frame leaves 50 px of travel each way.
        assert_eq!(
            clamp_pan((20.0, 0.0), 200.0, 200.0, 100.0, 100.0),
            (20.0, 0.0)
        );
        assert_eq!(
            clamp_pan((80.0, 0.0), 200.0, 200.0, 100.0, 100.0),
            (50.0, 0.0)
        );
        assert_eq!(
            clamp_pan((-80.0, 0.0), 200.0, 200.0, 100.0, 100.0),
            (-50.0, 0.0)
        );
        // A picture that fits the screen cannot move at all.
        assert_eq!(
            clamp_pan((10.0, 10.0), 100.0, 100.0, 100.0, 100.0),
            (0.0, 0.0)
        );
        // Each axis is independent: a wide picture may pan horizontally while
        // its height still fits the frame.
        assert_eq!(
            clamp_pan((30.0, 30.0), 200.0, 80.0, 100.0, 100.0),
            (30.0, 0.0)
        );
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

    #[test]
    fn preview_angles_are_quantized_to_a_step() {
        assert_eq!(quantize_angle(PREVIEW_STEP * 0.4), 0.0);
        assert!((quantize_angle(PREVIEW_STEP * 0.6) - PREVIEW_STEP).abs() < 1e-6);
        assert!(quantize_angle(PREVIEW_STEP * 0.6) > 0.0);
    }

    #[test]
    fn a_fractional_turn_paints_the_rotated_bounding_box() {
        let source = image::RgbaImage::from_pixel(40, 20, image::Rgba([10, 20, 30, 255]));
        let rotated = rotate_preview(&source, std::f32::consts::FRAC_PI_4).expect("rotate");
        let decoded = image::load_from_memory(&rotated.bytes).expect("decode");
        // 45°: (40 + 20) / √2 ≈ 42.4, rounded up to 43 on both axes.
        assert_eq!(decoded.width(), 43);
        assert_eq!(decoded.height(), 43);
    }

    #[test]
    fn preview_source_keeps_the_source_aspect() {
        // A square cap would squeeze this 2:1 picture into 512×512 and the
        // rotated raster would no longer line up with the fitted frame.
        let source = gradient(1024, 512);
        let preview = preview_source(&source).expect("decode");
        assert_eq!(preview.dimensions(), (512, 256));

        let tall = gradient(300, 900);
        let preview = preview_source(&tall).expect("decode");
        assert_eq!(preview.dimensions(), (171, 512));
    }

    #[test]
    fn a_small_preview_source_is_not_resized() {
        let source = gradient(320, 180);
        let preview = preview_source(&source).expect("decode");
        assert_eq!(preview.dimensions(), (320, 180));
    }
}
