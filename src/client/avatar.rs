//! Square avatar rendering and the baked per-user chat colour.
//!
//! GPUI clips children to rectangles, and rounding an `img` only works when the
//! image bounds match the avatar box. So avatars are center-cropped to a square
//! before rendering instead of being stretched by `ObjectFit::Fill`.

use std::{
    collections::HashMap,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use gpui::{Hsla, Image, ImageFormat, Img, ObjectFit, Rgba, StyledImage, img, prelude::*};
use uuid::Uuid;

/// Avatars are displayed at most around 64 px, so 256 px covers HiDPI screens
/// without keeping huge decoded photos around.
const MAX_AVATAR_SIZE: u32 = 256;

/// How long a decoded avatar is trusted without re-checking its modification
/// time. Avatar paths often live on Android's FUSE-backed external storage,
/// where a `stat` is expensive enough to matter when it runs for every
/// visible avatar on every frame.
const CACHE_TTL: Duration = Duration::from_secs(2);

struct CachedAvatar {
    modified: Option<SystemTime>,
    checked: Instant,
    image: Arc<Image>,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, CachedAvatar>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedAvatar>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Baked chat colours of one user, both derived from the UUID.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UserColors {
    /// Plate behind the avatar (or its fallback initial).
    pub avatar: Rgba,
    /// Nickname text drawn on a message bubble.
    pub nick: Rgba,
}

/// FNV-1a over all 16 UUID bytes. Every byte feeds the hash, so users whose
/// UUIDs differ only in the version/variant nibble still get different hues.
fn uuid_hash(uuid: Uuid) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in uuid.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Maps a UUID onto a bright pastel: the hue comes from the hash, saturation
/// and lightness are fixed so every user is equally readable on the dark
/// bubbles. Pure and deterministic, which is what lets the same user keep the
/// same colour on every device and across restarts.
fn pastel_colors(uuid: Uuid) -> UserColors {
    let hue = (uuid_hash(uuid) % 3_600) as f32 / 3_600.0;
    UserColors {
        avatar: Rgba::from(Hsla {
            h: hue,
            s: 0.52,
            l: 0.68,
            a: 1.0,
        }),
        nick: Rgba::from(Hsla {
            h: hue,
            s: 0.72,
            l: 0.74,
            a: 1.0,
        }),
    }
}

/// Upper bound on the baked colours. A session sees a handful of users, so the
/// map only grows when the user opens a lot of servers or chats.
const USER_COLOR_LIMIT: usize = 256;

/// Baked colours for a user UUID. The hash itself is cheap, but the message
/// list asks for it once per visible row per frame, so the conversion is done
/// once and the pastel is reused. Colours are baked for other users only; a
/// client never asks for its own (own messages have no nick or avatar).
pub fn user_colors(uuid: Uuid) -> UserColors {
    fn baked() -> &'static Mutex<HashMap<Uuid, UserColors>> {
        static CACHE: OnceLock<Mutex<HashMap<Uuid, UserColors>>> = OnceLock::new();
        CACHE.get_or_init(|| Mutex::new(HashMap::new()))
    }

    if let Ok(cache) = baked().lock()
        && let Some(colors) = cache.get(&uuid)
    {
        return *colors;
    }

    let colors = pastel_colors(uuid);
    if let Ok(mut cache) = baked().lock() {
        if cache.len() >= USER_COLOR_LIMIT {
            cache.clear();
        }
        cache.insert(uuid, colors);
    }
    colors
}

/// Text colour for the initial on a pastel plate. The plate is always light,
/// so a dark glyph keeps contrast; it is a constant instead of a theme colour
/// because it must not follow a light theme's `text_primary`.
pub fn initial_text_color() -> Rgba {
    Rgba {
        r: 0.09,
        g: 0.10,
        b: 0.12,
        a: 0.92,
    }
}

/// Whether an avatar file exists. The settings UI calls this on every frame to
/// decide between the image and the initial, so the answer comes from the
/// shared short-lived [`crate::client::path_cache`].
pub fn path_exists(path: &Path) -> bool {
    crate::client::path_cache::exists(path)
}

/// Returns a square-cropped avatar image, loading and caching it on first use.
///
/// `None` means the file could not be decoded as a raster image; callers can
/// still fall back to the original path (for example for SVG).
pub fn square_image(path: &Path) -> Option<Arc<Image>> {
    if let Ok(cache) = cache().lock()
        && let Some(cached) = cache.get(path)
        && cached.checked.elapsed() < CACHE_TTL
    {
        return Some(Arc::clone(&cached.image));
    }

    let modified = std::fs::metadata(path).ok()?.modified().ok();

    let cached_image = cache().lock().ok().and_then(|cache| {
        let cached = cache.get(path)?;
        (cached.modified == modified).then(|| Arc::clone(&cached.image))
    });
    if let Some(image) = cached_image {
        if let Ok(mut cache) = cache().lock() {
            cache.insert(
                path.to_path_buf(),
                CachedAvatar {
                    modified,
                    checked: Instant::now(),
                    image: Arc::clone(&image),
                },
            );
        }
        return Some(image);
    }

    let bytes = std::fs::read(path).ok()?;
    let image = square_image_bytes(&bytes)?;

    if let Ok(mut cache) = cache().lock() {
        cache.insert(
            path.to_path_buf(),
            CachedAvatar {
                modified,
                checked: Instant::now(),
                image: Arc::clone(&image),
            },
        );
    }

    Some(image)
}

/// Square-crops and scales already encoded image bytes without touching the
/// path-based avatar cache. Used for one-off attachment thumbnails.
pub fn square_image_bytes(bytes: &[u8]) -> Option<Arc<Image>> {
    let decoded = image::load_from_memory(bytes).ok()?;
    square_decoded(decoded)
}

/// Square-crops and scales an already decoded image.
pub fn square_decoded(decoded: image::DynamicImage) -> Option<Arc<Image>> {
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }

    // Center crop to a square, then scale down so cached images stay small.
    let side = width.min(height);
    let mut square = decoded.crop_imm((width - side) / 2, (height - side) / 2, side, side);
    if side > MAX_AVATAR_SIZE {
        square = square.resize_exact(
            MAX_AVATAR_SIZE,
            MAX_AVATAR_SIZE,
            image::imageops::FilterType::Triangle,
        );
    }

    let mut png = Vec::new();
    square
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

/// Avatar element: square-cropped and round when decoding works, otherwise the
/// original file is displayed with the previous cover fit.
pub fn element(path: &Path) -> Img {
    let element = match square_image(path) {
        Some(image) => img(image).object_fit(ObjectFit::Fill),
        None => img(path.to_path_buf()).object_fit(ObjectFit::Cover),
    };

    element.size_full().rounded_full()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn avatar_is_center_cropped_to_a_square() {
        let path = std::env::temp_dir().join(format!("tamuco-avatar-{}.png", Uuid::new_v4()));

        let mut source = image::RgbaImage::from_pixel(4, 2, image::Rgba([255, 0, 0, 255]));
        for x in 1..3 {
            for y in 0..2 {
                source.put_pixel(x, y, image::Rgba([0, 255, 0, 255]));
            }
        }
        source.save(&path).unwrap();

        let image = square_image(&path).expect("avatar should decode");
        let decoded = image::load_from_memory(&image.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
        assert_eq!(
            decoded.to_rgba8().get_pixel(0, 0).0,
            [0, 255, 0, 255],
            "center columns should survive the crop"
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn user_colors_are_deterministic_and_shared_by_uuid() {
        let uuid = Uuid::parse_str("6f1c1d8e-9c39-4f4e-9a9e-2f6f1a7b1c2d").unwrap();
        assert_eq!(user_colors(uuid), user_colors(uuid));
        assert_eq!(user_colors(uuid), pastel_colors(uuid));
    }

    #[test]
    fn user_colors_are_bright_pastels_that_differ_per_user() {
        let mut seen = std::collections::HashSet::new();
        for value in 0u128..64 {
            let colors = user_colors(Uuid::from_u128(value));
            for color in [colors.avatar, colors.nick] {
                assert!(
                    (0.6..=0.8).contains(&lightness(color)),
                    "color {color:?} is not a bright pastel"
                );
            }
            assert!(
                (0.45..=0.65).contains(&saturation(colors.avatar)),
                "avatar {colors:?} is not a pastel"
            );
            seen.insert(colours_key(colors.avatar));
        }
        assert!(
            seen.len() >= 48,
            "the hue has to spread over the wheel, got {} distinct colours",
            seen.len()
        );
    }

    fn lightness(color: Rgba) -> f32 {
        let max = color.r.max(color.g).max(color.b);
        let min = color.r.min(color.g).min(color.b);
        (max + min) * 0.5
    }

    fn saturation(color: Rgba) -> f32 {
        let max = color.r.max(color.g).max(color.b);
        let min = color.r.min(color.g).min(color.b);
        let l = (max + min) * 0.5;
        let denominator = 1.0 - (2.0 * l - 1.0).abs();
        if denominator <= f32::EPSILON {
            0.0
        } else {
            (max - min) / denominator
        }
    }

    fn colours_key(color: Rgba) -> (u32, u32, u32) {
        let channel = |value: f32| (value * 255.0).round() as u32;
        (channel(color.r), channel(color.g), channel(color.b))
    }
}
