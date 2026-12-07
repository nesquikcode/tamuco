//! Attachment thumbnails that are not stored inside the attachment itself.
//!
//! Photos and videos carry a small JPEG preview in the message, so the chat can
//! draw them before the original is downloaded. Videos are decoded through
//! `ffmpeg` when it is available on `PATH`; files without a visual preview fall
//! back to their extension label.

#[cfg(not(target_os = "android"))]
use std::process::{Command, Stdio};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::Cursor,
    path::Path,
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

/// Longest side of a chat photo thumbnail. The chat draws these at most a few
/// hundred pixels wide, so a 512 px copy is indistinguishable from the original
/// while costing a fraction of the memory and no per-layout sampling of the
/// multi-megapixel file.
const CHAT_IMAGE_MAX_SIDE: u32 = 512;

/// Number of decoded chat thumbnails kept in memory. Oldest entries are evicted
/// first; a re-render after eviction simply schedules a new decode.
const CHAT_IMAGE_CACHE_LIMIT: usize = 64;

/// Number of failed digests remembered so a corrupt file is not decoded again
/// every time the view repaints.
const CHAT_IMAGE_FAILURE_LIMIT: usize = 128;

/// Decodes allowed to run at the same time. A 12 MP JPEG costs about 50 MB of
/// RGBA while it is being downscaled, and a long message list can request many
/// thumbnails in one frame, so the worker pool is deliberately tiny; requests
/// that find it busy simply return `None` and are retried on the next repaint.
const CHAT_IMAGE_DECODE_LIMIT: usize = 2;

#[derive(Default)]
struct ChatImages {
    images: HashMap<String, Arc<Image>>,
    /// Insertion order of ready images, used to evict the oldest entry.
    order: VecDeque<String>,
    /// Digests whose file could not be decoded. Bounded the same way.
    failed: HashSet<String>,
    failed_order: VecDeque<String>,
    /// Digests currently being decoded by a worker thread.
    in_flight: HashSet<String>,
}

impl ChatImages {
    fn get(&self, key: &str) -> Option<Arc<Image>> {
        self.images.get(key).map(Arc::clone)
    }

    fn insert(&mut self, key: String, image: Arc<Image>) {
        if self.images.insert(key.clone(), image).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > CHAT_IMAGE_CACHE_LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                self.images.remove(&oldest);
            }
        }
    }

    fn fail(&mut self, key: String) {
        if self.failed.insert(key.clone()) {
            self.failed_order.push_back(key);
        }
        while self.failed_order.len() > CHAT_IMAGE_FAILURE_LIMIT {
            if let Some(oldest) = self.failed_order.pop_front() {
                self.failed.remove(&oldest);
            }
        }
    }

    fn forget(&mut self, key: &str) {
        self.images.remove(key);
        self.order.retain(|cached| cached != key);
        self.failed.remove(key);
        self.failed_order.retain(|cached| cached != key);
    }
}

fn chat_images() -> &'static Mutex<ChatImages> {
    static CACHE: OnceLock<Mutex<ChatImages>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ChatImages::default()))
}

fn chat_image_key(sha256: &str) -> String {
    format!("chat:{sha256}")
}

/// Returns the cached, downscaled thumbnail for a downloaded photo, starting a
/// background decode when it is not ready yet.
///
/// The UI thread only performs a hash lookup and a short lock. A detached thread
/// reads, decodes, downscales to [`CHAT_IMAGE_MAX_SIDE`] and encodes a PNG into
/// the cache; until then callers should keep drawing the embedded preview, and
/// the next repaint will find the image. Returns `None` while decoding is in
/// progress, when the file is missing, or when it already failed to decode.
pub fn chat_image(sha256: &str, path: &Path) -> Option<Arc<Image>> {
    let key = chat_image_key(sha256);
    if let Ok(cache) = chat_images().lock()
        && let Some(image) = cache.get(&key)
    {
        return Some(image);
    }

    // A missing file must not claim an in-flight slot: the download may simply
    // not have finished yet.
    if !crate::client::path_cache::exists(path) {
        return None;
    }

    let Ok(mut cache) = chat_images().lock() else {
        return None;
    };
    // Another thread may have finished between the lookup above and this lock.
    if let Some(image) = cache.get(&key) {
        return Some(image);
    }
    // Keep the worker pool small: a busy pool is retried on the next repaint
    // rather than starting one decode (and one full-resolution RGBA buffer) per
    // visible photo.
    if cache.in_flight.len() >= CHAT_IMAGE_DECODE_LIMIT
        || cache.failed.contains(&key)
        || !cache.in_flight.insert(key.clone())
    {
        return None;
    }
    drop(cache);

    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let decoded = decode_chat_image(&path);
        if let Ok(mut cache) = chat_images().lock() {
            cache.in_flight.remove(&key);
            match decoded {
                Some(image) => cache.insert(key, image),
                None => cache.fail(key),
            }
        }
    });

    None
}

/// Whether a downscaled thumbnail is already cached. Failed digests report
/// `false`.
pub fn has_chat_image(sha256: &str) -> bool {
    chat_images()
        .lock()
        .is_ok_and(|cache| cache.images.contains_key(&chat_image_key(sha256)))
}

/// Drops every cached state for one digest. Mostly useful for tests and for
/// callers that know a file changed.
pub fn clear_chat_image(sha256: &str) {
    if let Ok(mut cache) = chat_images().lock() {
        cache.forget(&chat_image_key(sha256));
    }
}

/// Reads and downscales a photo for the chat. Runs on the worker thread; never
/// call it from the UI thread.
fn decode_chat_image(path: &Path) -> Option<Arc<Image>> {
    let bytes = std::fs::read(path).ok()?;
    let decoded = image::load_from_memory(&bytes).ok()?;
    downscale_chat_image(decoded)
}

fn downscale_chat_image(decoded: image::DynamicImage) -> Option<Arc<Image>> {
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }

    // `thumbnail` preserves the aspect ratio; small images are kept as-is
    // because it would scale them up to the bounds.
    let thumbnail = if width <= CHAT_IMAGE_MAX_SIDE && height <= CHAT_IMAGE_MAX_SIDE {
        decoded
    } else {
        decoded.thumbnail(CHAT_IMAGE_MAX_SIDE, CHAT_IMAGE_MAX_SIDE)
    };
    let mut png = Vec::new();
    thumbnail
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

/// True when the file name looks like a video container.
pub fn is_video(name: &str) -> bool {
    extension(name).is_some_and(|extension| VIDEO_EXTENSIONS.contains(&extension.as_str()))
}

/// True when the file name looks like a supported audio container.
pub fn is_audio(name: &str) -> bool {
    extension(name).is_some_and(|extension| AUDIO_EXTENSIONS.contains(&extension.as_str()))
}

/// First video frame as the aspect-preserving preview that travels with the
/// message and the square thumbnail of the upload tray. Both come from a single
/// decode: on Android the frame is extracted through `MediaMetadataRetriever`,
/// on desktop through ffmpeg.
pub fn video_details(path: &Path) -> (Option<MediaPreview>, Option<Arc<Image>>) {
    let Some(frame) = first_video_frame(path) else {
        return (None, None);
    };
    let preview = encode_preview(&frame);
    let thumbnail = avatar::square_decoded(frame);
    (preview, thumbnail)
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

/// Total media duration through the platform metadata reader (Android) or
/// `ffprobe` (desktop), when either is available.
pub fn media_duration_ms(path: &Path) -> Option<u64> {
    #[cfg(target_os = "android")]
    {
        android_media_duration_ms(path)
    }

    #[cfg(not(target_os = "android"))]
    {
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
}

/// Longest side of the frame extracted for an upload preview. Large enough for
/// a crisp thumbnail, small enough for the 4 KiB preview budget after
/// [`encode_preview`] downscales it.
#[cfg(target_os = "android")]
const ANDROID_VIDEO_FRAME_SIDE: i32 = 320;

#[cfg(target_os = "android")]
fn first_video_frame(path: &Path) -> Option<image::DynamicImage> {
    let bytes = android_video_frame(path)?;
    image::load_from_memory(&bytes).ok()
}

/// Asks the Activity for the first video frame as JPEG bytes. The platform's
/// `MediaMetadataRetriever` handles every container the system codecs support,
/// which is the only decoder available on a phone.
#[cfg(target_os = "android")]
fn android_video_frame(path: &Path) -> Option<Vec<u8>> {
    use gpui_mobile::android::jni::{activity, with_env};
    use jni::objects::{JByteArray, JValue};

    let path = path.to_string_lossy().into_owned();
    with_env(|env| {
        let activity = activity(env)?;
        let path = env
            .new_string(path.clone())
            .map_err(|err| err.to_string())?;
        let array = env
            .call_method(
                &activity,
                jni::jni_str!("videoFrame"),
                jni::jni_sig!("(Ljava/lang/String;I)[B"),
                &[JValue::Object(&path), JValue::Int(ANDROID_VIDEO_FRAME_SIDE)],
            )
            .and_then(|value| value.l())
            .map_err(|err| err.to_string())?;
        if array.is_null() {
            return Ok(None);
        }
        let array = JByteArray::cast_local(env, array).map_err(|err| err.to_string())?;
        let bytes = env
            .convert_byte_array(&array)
            .map_err(|err| err.to_string())?;
        if bytes.is_empty() {
            Ok(None)
        } else {
            Ok(Some(bytes))
        }
    })
    .ok()
    .flatten()
}

#[cfg(target_os = "android")]
fn android_media_duration_ms(path: &Path) -> Option<u64> {
    use gpui_mobile::android::jni::{activity, with_env};
    use jni::objects::JValue;

    let path = path.to_string_lossy().into_owned();
    let duration = with_env(|env| {
        let activity = activity(env)?;
        let path = env
            .new_string(path.clone())
            .map_err(|err| err.to_string())?;
        env.call_method(
            &activity,
            jni::jni_str!("videoDurationMs"),
            jni::jni_sig!("(Ljava/lang/String;)J"),
            &[JValue::Object(&path)],
        )
        .and_then(|value| value.j())
        .map_err(|err| err.to_string())
    })
    .ok()?;

    u64::try_from(duration)
        .ok()
        .filter(|duration| *duration > 0)
}

#[cfg(not(target_os = "android"))]
fn first_video_frame(path: &Path) -> Option<image::DynamicImage> {
    let output = video_command(path).output().ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    image::load_from_memory(&output.stdout).ok()
}

#[cfg(not(target_os = "android"))]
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

#[cfg(not(target_os = "android"))]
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

#[cfg(not(target_os = "android"))]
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

        let (preview, thumbnail) = video_details(&path);
        let preview = preview.expect("preview should encode");
        assert_eq!((preview.width, preview.height), (64, 32));
        assert_eq!((preview.preview_width, preview.preview_height), (128, 64));
        assert!(thumbnail.is_some(), "upload tray should get a thumbnail");

        let _ = std::fs::remove_file(path);
    }

    fn wait_for_chat_image(sha256: &str, path: &Path) -> Option<Arc<Image>> {
        for _ in 0..500 {
            if let Some(image) = chat_image(sha256, path) {
                return Some(image);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }

    fn wait_for_chat_failure(sha256: &str) -> bool {
        let key = chat_image_key(sha256);
        for _ in 0..500 {
            if let Ok(cache) = chat_images().lock()
                && cache.failed.contains(&key)
                && !cache.in_flight.contains(&key)
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    fn temp_png_path() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("tamuco-chat-{}.png", uuid::Uuid::new_v4()))
    }

    #[test]
    fn chat_thumbnail_is_downscaled_and_reused() {
        let sha256 = format!("test-{}", uuid::Uuid::new_v4());
        let path = temp_png_path();
        image::RgbaImage::from_pixel(1600, 900, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .unwrap();
        crate::client::path_cache::record(&path, true);

        assert!(
            chat_image(&sha256, &path).is_none(),
            "first call schedules a decode"
        );
        let image = wait_for_chat_image(&sha256, &path).expect("thumbnail should be generated");
        let decoded = image::load_from_memory(&image.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (512, 288));
        assert!(
            chat_image(&sha256, &path).is_some(),
            "ready image comes from the cache"
        );

        clear_chat_image(&sha256);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn missing_chat_file_does_not_claim_an_in_flight_slot() {
        let sha256 = format!("test-{}", uuid::Uuid::new_v4());
        let path = temp_png_path();
        assert!(chat_image(&sha256, &path).is_none());

        {
            let key = chat_image_key(&sha256);
            let cache = chat_images().lock().unwrap();
            assert!(!cache.in_flight.contains(&key), "no slot may leak");
            assert!(!cache.failed.contains(&key), "a miss is not a failure");
        }

        image::RgbaImage::from_pixel(64, 32, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .unwrap();
        crate::client::path_cache::record(&path, true);
        let image = wait_for_chat_image(&sha256, &path).expect("real file should decode");
        let decoded = image::load_from_memory(&image.bytes).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (64, 32),
            "small images are not scaled up"
        );

        clear_chat_image(&sha256);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn corrupt_chat_file_is_not_retried() {
        let sha256 = format!("test-{}", uuid::Uuid::new_v4());
        let path = temp_png_path();
        std::fs::write(&path, b"not a png").unwrap();
        crate::client::path_cache::record(&path, true);

        assert!(chat_image(&sha256, &path).is_none());
        assert!(wait_for_chat_failure(&sha256), "failure should be recorded");

        // Replace the corrupt bytes with a valid image. The negative cache
        // entry must prevent another decode attempt for the same digest.
        image::RgbaImage::from_pixel(64, 32, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .unwrap();
        crate::client::path_cache::record(&path, true);
        assert!(chat_image(&sha256, &path).is_none());
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !has_chat_image(&sha256),
            "a failed digest must not be decoded again"
        );

        clear_chat_image(&sha256);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn chat_image_is_not_decoded_twice_while_in_flight() {
        let sha256 = format!("test-{}", uuid::Uuid::new_v4());
        let path = temp_png_path();
        image::RgbaImage::from_pixel(64, 32, image::Rgba([10, 20, 30, 255]))
            .save(&path)
            .unwrap();
        crate::client::path_cache::record(&path, true);

        let key = chat_image_key(&sha256);
        chat_images().lock().unwrap().in_flight.insert(key.clone());
        assert!(chat_image(&sha256, &path).is_none());
        std::thread::sleep(std::time::Duration::from_millis(200));
        {
            let cache = chat_images().lock().unwrap();
            assert!(cache.in_flight.contains(&key), "the claim stays untouched");
            assert!(!cache.images.contains_key(&key), "no duplicate decode ran");
        }

        // Release the fake claim; the next call should schedule the real work.
        chat_images().lock().unwrap().in_flight.remove(&key);
        assert!(wait_for_chat_image(&sha256, &path).is_some());

        clear_chat_image(&sha256);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn chat_image_cache_evicts_the_oldest_entry() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let image = Arc::new(Image::from_bytes(ImageFormat::Png, png));

        let mut cache = ChatImages::default();
        for index in 0..=CHAT_IMAGE_CACHE_LIMIT {
            cache.insert(format!("chat:{index}"), Arc::clone(&image));
        }
        assert_eq!(cache.images.len(), CHAT_IMAGE_CACHE_LIMIT);
        assert!(!cache.images.contains_key("chat:0"));
        assert!(
            cache
                .images
                .contains_key(&format!("chat:{CHAT_IMAGE_CACHE_LIMIT}"))
        );
    }
}
