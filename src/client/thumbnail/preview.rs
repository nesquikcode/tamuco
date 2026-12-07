//! Preview encoding: the aspect-preserving JPEG preview that travels inside a
//! message, the cache of decoded previews, and the extension label used as the
//! fallback when a file has no visual thumbnail.

use std::{
    collections::HashMap,
    io::Cursor,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

use gpui::{Image, ImageFormat};

use super::video::{AUDIO_EXTENSIONS, VIDEO_EXTENSIONS};

/// A JPEG preview that keeps the aspect ratio of the original.
pub struct MediaPreview {
    pub jpeg: Vec<u8>,
    pub width: u16,
    pub height: u16,
    pub preview_width: u16,
    pub preview_height: u16,
}

fn preview_cache() -> &'static Mutex<HashMap<String, Arc<Image>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Image>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Encodes an aspect-preserving JPEG preview for a decoded photo.
pub fn photo_preview(decoded: &image::DynamicImage) -> Option<MediaPreview> {
    encode_preview(decoded)
}

/// Re-encodes the preview at a smaller size until it fits the message budget.
/// Eight attachments must still leave room for text inside one encrypted frame.
pub(super) fn encode_preview(decoded: &image::DynamicImage) -> Option<MediaPreview> {
    const MAX_PREVIEW_BYTES: usize = 4096;

    let (width, height) = (decoded.width(), decoded.height());
    for (max_side, quality) in [(128u32, 72u8), (96, 62), (64, 55), (48, 50)] {
        let resized = decoded.thumbnail(max_side, max_side);
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality);
        encoder.encode_image(&resized).ok()?;
        if jpeg.len() <= MAX_PREVIEW_BYTES {
            return Some(MediaPreview {
                jpeg,
                width: width.min(u16::MAX as u32) as u16,
                height: height.min(u16::MAX as u32) as u16,
                preview_width: resized.width() as u16,
                preview_height: resized.height() as u16,
            });
        }
    }

    None
}

/// Decodes and caches a JPEG preview embedded in a message. `key` is the
/// content digest, so repeated renders never decode the same preview twice.
pub fn jpeg_preview(key: &str, bytes: &[u8]) -> Option<Arc<Image>> {
    if bytes.is_empty() {
        return None;
    }
    let cache_key = format!("jpeg:{key}");
    if let Ok(cache) = preview_cache().lock()
        && let Some(image) = cache.get(&cache_key)
    {
        return Some(Arc::clone(image));
    }

    let image = Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes.to_vec()));
    if let Ok(mut cache) = preview_cache().lock() {
        cache.insert(cache_key, Arc::clone(&image));
    }
    Some(image)
}

/// Converts the legacy fixed 32×32 RGBA preview into an `Image` and caches it.
pub fn raw_preview(key: &str, preview: &[u8], width: u16, height: u16) -> Option<Arc<Image>> {
    let width = width as usize;
    let height = height as usize;
    if width == 0 || height == 0 || preview.len() < width * height * 4 {
        return None;
    }

    let cache_key = format!("raw:{key}:{width}x{height}");
    if let Ok(cache) = preview_cache().lock()
        && let Some(image) = cache.get(&cache_key)
    {
        return Some(Arc::clone(image));
    }

    let rgba = image::RgbaImage::from_raw(width as u32, height as u32, preview.to_vec())?;
    let mut png = Vec::new();
    rgba.write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    let image = Arc::new(Image::from_bytes(ImageFormat::Png, png));
    if let Ok(mut cache) = preview_cache().lock() {
        cache.insert(cache_key, Arc::clone(&image));
    }
    Some(image)
}

/// True when the file name looks like a video container.
pub fn is_video(name: &str) -> bool {
    extension(name).is_some_and(|extension| VIDEO_EXTENSIONS.contains(&extension.as_str()))
}

/// True when the file name looks like a supported audio container.
pub fn is_audio(name: &str) -> bool {
    extension(name).is_some_and(|extension| AUDIO_EXTENSIONS.contains(&extension.as_str()))
}

/// `.PDF`-style label shown when a file cannot produce a visual thumbnail.
pub fn extension_label(name: &str) -> String {
    match extension(name) {
        Some(extension) => format!(".{}", extension.to_uppercase()),
        None => "FILE".to_string(),
    }
}

fn extension(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::trim)
        .filter(|extension| !extension.is_empty())
        .map(str::to_lowercase)
}
