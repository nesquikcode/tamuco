//! Square avatar rendering.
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

use gpui::{Image, ImageFormat, Img, ObjectFit, StyledImage, img, prelude::*};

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
}
