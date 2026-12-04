//! Attachment thumbnails that are not stored inside the attachment itself.
//!
//! Photos and videos carry a small JPEG preview in the message, so the chat can
//! draw them before the original is downloaded. Videos are decoded through
//! `ffmpeg` when it is available on `PATH`; files without a visual preview fall
//! back to their extension label.

use std::{
    collections::HashMap,
    io::Cursor,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
};

use gpui::{Image, ImageFormat};

use crate::client::avatar;

/// Containers `ffmpeg` is asked to decode. The list only decides whether a
/// process is started; an unsupported codec simply falls back to the label.
const VIDEO_EXTENSIONS: &[&str] = &[
    "3g2", "3gp", "asf", "avi", "divx", "f4v", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg",
    "mpg", "mts", "mxf", "ogv", "rm", "rmvb", "ts", "vob", "webm", "wmv",
];

const AUDIO_EXTENSIONS: &[&str] = &[
    "aac", "aif", "aiff", "alac", "flac", "m4a", "mp3", "oga", "ogg", "opus", "wav", "wma",
];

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

/// True when the file name looks like a video container.
pub fn is_video(name: &str) -> bool {
    extension(name).is_some_and(|extension| VIDEO_EXTENSIONS.contains(&extension.as_str()))
}

/// True when the file name looks like a supported audio container.
pub fn is_audio(name: &str) -> bool {
    extension(name).is_some_and(|extension| AUDIO_EXTENSIONS.contains(&extension.as_str()))
}

/// Extracts the first video frame as a square thumbnail.
pub fn video_frame(path: &Path) -> Option<Arc<Image>> {
    first_video_frame(path).and_then(avatar::square_decoded)
}

/// Extracts the first video frame and encodes an aspect-preserving preview for
/// the attachment payload.
pub fn video_preview(path: &Path) -> Option<MediaPreview> {
    let frame = first_video_frame(path)?;
    encode_preview(&frame)
}

/// Encodes an aspect-preserving JPEG preview for a decoded photo.
pub fn photo_preview(decoded: &image::DynamicImage) -> Option<MediaPreview> {
    encode_preview(decoded)
}

/// Re-encodes the preview at a smaller size until it fits the message budget.
/// Eight attachments must still leave room for text inside one encrypted frame.
fn encode_preview(decoded: &image::DynamicImage) -> Option<MediaPreview> {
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

/// `.PDF`-style label shown when a file cannot produce a visual thumbnail.
pub fn extension_label(name: &str) -> String {
    match extension(name) {
        Some(extension) => format!(".{}", extension.to_uppercase()),
        None => "FILE".to_string(),
    }
}

/// Total media duration through `ffprobe`, when it is installed.
pub fn media_duration_ms(path: &Path) -> Option<u64> {
    let output = ffprobe_command(path).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let value = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some((value * 1000.0).round() as u64)
}

fn first_video_frame(path: &Path) -> Option<image::DynamicImage> {
    let output = video_command(path).output().ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    image::load_from_memory(&output.stdout).ok()
}

fn video_command(path: &Path) -> Command {
    let mut command = Command::new("ffmpeg");
    command
        .arg("-v")
        .arg("error")
        .arg("-nostdin")
        .arg("-i")
        .arg(path)
        .arg("-frames:v")
        .arg("1")
        .arg("-f")
        .arg("image2pipe")
        .arg("-vcodec")
        .arg("png")
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    hide_console(&mut command);
    command
}

fn ffprobe_command(path: &Path) -> Command {
    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    hide_console(&mut command);
    command
}

fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = command;
}

fn extension(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::trim)
        .filter(|extension| !extension.is_empty())
        .map(str::to_lowercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_labels_are_uppercase_and_dot_prefixed() {
        assert_eq!(extension_label("report.pdf"), ".PDF");
        assert_eq!(extension_label("archive.TAR.GZ"), ".GZ");
        assert_eq!(extension_label("README"), "FILE");
    }

    #[test]
    fn containers_are_detected_by_extension() {
        assert!(is_video("clip.MP4"));
        assert!(is_video("movie.mkv"));
        assert!(!is_video("photo.png"));
        assert!(!is_video("README"));
        assert!(is_audio("track.MP3"));
        assert!(is_audio("voice.ogg"));
        assert!(!is_audio("clip.mp4"));
    }

    #[test]
    fn photo_preview_is_jpeg_and_keeps_aspect_ratio() {
        let decoded = image::RgbaImage::from_pixel(400, 100, image::Rgba([10, 20, 30, 255]));
        let preview = photo_preview(&image::DynamicImage::ImageRgba8(decoded)).unwrap();
        assert_eq!((preview.width, preview.height), (400, 100));
        assert_eq!((preview.preview_width, preview.preview_height), (128, 32));
        assert!(preview.jpeg.starts_with(&[0xff, 0xd8]));
        assert!(jpeg_preview("test", &preview.jpeg).is_some());
    }

    #[test]
    fn first_video_frame_becomes_a_square_thumbnail() {
        if Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            // Video thumbnails degrade to extension labels without ffmpeg.
            return;
        }

        let path = std::env::temp_dir().join(format!("tamuco-video-{}.mp4", uuid::Uuid::new_v4()));
        let generated = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x32:d=1",
                "-c:v",
                "mpeg4",
                "-pix_fmt",
                "yuv420p",
                "-y",
            ])
            .arg(&path)
            .status();
        if !generated.is_ok_and(|status| status.success()) {
            let _ = std::fs::remove_file(path);
            return;
        }

        let frame = video_frame(&path).expect("first frame should decode");
        let decoded = image::load_from_memory(&frame.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (32, 32));

        let preview = video_preview(&path).expect("preview should encode");
        assert_eq!((preview.width, preview.height), (64, 32));
        assert_eq!((preview.preview_width, preview.preview_height), (128, 64));

        let _ = std::fs::remove_file(path);
    }
}
