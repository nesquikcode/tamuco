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

/// Longest side of a chat photo thumbnail. A tile is capped at 320 logical px
/// and Android can apply a `ui_scale` of ~1.35, so the widest on-screen edge is
/// ~432 device px; 512 px keeps that crisp with headroom for portrait tiles that
/// are widened to the bubble width.
const CHAT_IMAGE_MAX_SIDE: u32 = 512;

/// JPEG quality of the downscaled thumbnail. The encoder subsamples chroma
/// 4:2:2, so 85 is visually indistinguishable from the source at tile size while
/// encoding several times faster than PNG and producing far fewer bytes for the
/// renderer to upload.
const CHAT_IMAGE_JPEG_QUALITY: u8 = 85;

/// Number of decoded chat thumbnails kept in memory. The least recently drawn
/// entry is evicted first; a re-render after eviction simply schedules a new
/// decode.
const CHAT_IMAGE_CACHE_LIMIT: usize = 64;

/// Number of failed digests remembered so a corrupt file is not decoded again
/// every time the view repaints.
const CHAT_IMAGE_FAILURE_LIMIT: usize = 128;

/// Lower bound of the decode pool. Two decodes keep the UI responsive on a
/// dual-core phone.
const CHAT_IMAGE_DECODE_MIN: usize = 2;

/// Upper bound of the decode pool. Every in-flight decode holds one
/// full-resolution RGBA buffer (a 12 MP photo costs ~48 MB), and a long message
/// list can request many thumbnails in one frame, so the pool is capped instead
/// of starting one decode per visible photo.
const CHAT_IMAGE_DECODE_MAX: usize = 4;

/// Decodes allowed to run at the same time. Scales with the cores of the device
/// within [`CHAT_IMAGE_DECODE_MIN`]..=[`CHAT_IMAGE_DECODE_MAX`]; requests that
/// find the pool busy simply return `None` and are retried on the next repaint.
fn chat_decode_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::thread::available_parallelism().map_or(CHAT_IMAGE_DECODE_MIN, |cores| {
            cores
                .get()
                .clamp(CHAT_IMAGE_DECODE_MIN, CHAT_IMAGE_DECODE_MAX)
        })
    })
}

#[derive(Default)]
struct ChatImages {
    /// Keyed by the content digest. `Arc<str>` lets the eviction queue point at
    /// the same key without copying the digest, and `Arc<Image>` keeps a ready
    /// thumbnail shared with every element that draws it.
    images: HashMap<Arc<str>, Arc<Image>>,
    /// Recency order, used to evict the least recently drawn entry.
    order: VecDeque<Arc<str>>,
    /// Digests whose file could not be decoded. Bounded the same way.
    failed: HashSet<Arc<str>>,
    failed_order: VecDeque<Arc<str>>,
    /// Digests currently being decoded by a worker thread.
    in_flight: HashSet<Arc<str>>,
}

impl ChatImages {
    fn get(&mut self, sha256: &str) -> Option<Arc<Image>> {
        let image = self.images.get(sha256).map(Arc::clone)?;
        self.touch(sha256);
        Some(image)
    }

    /// Moves a cache hit to the back of the eviction queue, so scrolling back
    /// does not evict the photos that are still on screen. Reuses the key that
    /// is already queued instead of allocating a new one.
    fn touch(&mut self, sha256: &str) {
        if self.order.back().is_some_and(|cached| &**cached == sha256) {
            return;
        }
        let Some(position) = self.order.iter().position(|cached| &**cached == sha256) else {
            return;
        };
        if let Some(key) = self.order.remove(position) {
            self.order.push_back(key);
        }
    }

    fn insert(&mut self, sha256: &str, image: Arc<Image>) {
        let key: Arc<str> = Arc::from(sha256);
        if self.images.insert(Arc::clone(&key), image).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > CHAT_IMAGE_CACHE_LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                self.images.remove(&oldest);
            }
        }
    }

    fn fail(&mut self, sha256: &str) {
        let key: Arc<str> = Arc::from(sha256);
        if self.failed.insert(Arc::clone(&key)) {
            self.failed_order.push_back(key);
        }
        while self.failed_order.len() > CHAT_IMAGE_FAILURE_LIMIT {
            if let Some(oldest) = self.failed_order.pop_front() {
                self.failed.remove(&oldest);
            }
        }
    }

    fn forget(&mut self, sha256: &str) {
        self.images.remove(sha256);
        self.order.retain(|cached| &**cached != sha256);
        self.failed.remove(sha256);
        self.failed_order.retain(|cached| &**cached != sha256);
    }
}

fn chat_images() -> &'static Mutex<ChatImages> {
    static CACHE: OnceLock<Mutex<ChatImages>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ChatImages::default()))
}

/// Returns the cached, downscaled thumbnail for a downloaded photo, starting a
/// background decode when it is not ready yet.
///
/// The UI thread only performs a hash lookup and a short lock. A detached thread
/// reads, decodes, downscales to [`CHAT_IMAGE_MAX_SIDE`] and encodes a JPEG into
/// the cache; until then callers should keep drawing the embedded preview, and
/// the next repaint will find the image. Returns `None` while decoding is in
/// progress, when the file is missing, or when it already failed to decode.
pub fn chat_image(sha256: &str, path: &Path) -> Option<Arc<Image>> {
    chat_image_with(sha256, path, false)
}

/// Same cache and worker pool as [`chat_image`], but decodes the first frame of
/// a downloaded video instead of treating the file as a still image.
///
/// Decoding goes through [`first_video_frame`], so the whole container is never
/// read into memory. Until the worker finishes callers should keep drawing the
/// preview embedded in the message; the digest is shared with the photo cache,
/// so [`has_chat_image`], [`chat_image_pending`] and [`clear_chat_image`] work
/// for videos as well.
pub fn video_chat_image(sha256: &str, path: &Path) -> Option<Arc<Image>> {
    chat_image_with(sha256, path, true)
}

/// Shared cache lookup, claim and worker spawn for photos and videos. `video`
/// only selects the decoder that runs on the worker thread.
fn chat_image_with(sha256: &str, path: &Path, video: bool) -> Option<Arc<Image>> {
    if let Ok(mut cache) = chat_images().lock()
        && let Some(image) = cache.get(sha256)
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
    if let Some(image) = cache.get(sha256) {
        return Some(image);
    }
    if cache.in_flight.len() >= chat_decode_limit()
        || cache.failed.contains(sha256)
        || !cache.in_flight.insert(Arc::from(sha256))
    {
        return None;
    }
    drop(cache);

    let path = path.to_path_buf();
    let key: Arc<str> = Arc::from(sha256);
    std::thread::spawn(move || {
        let decoded = if video {
            decode_video_chat_image(&path)
        } else {
            decode_chat_image(&path)
        };
        if let Ok(mut cache) = chat_images().lock() {
            cache.in_flight.remove(&*key);
            match decoded {
                Some(image) => cache.insert(&key, image),
                None => cache.fail(&key),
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
        .is_ok_and(|cache| cache.images.contains_key(sha256))
}

/// True when the thumbnail is not cached yet but may still arrive: the decode
/// is running, waiting for a free slot, or the caller should try again. A digest
/// that already failed reports `false`, so a caller that wakes the UI on this
/// predicate does not repaint forever for a corrupt file.
pub fn chat_image_pending(sha256: &str) -> bool {
    chat_images()
        .lock()
        .is_ok_and(|cache| !cache.images.contains_key(sha256) && !cache.failed.contains(sha256))
}

/// Drops every cached state for one digest. Mostly useful for tests and for
/// callers that know a file changed.
pub fn clear_chat_image(sha256: &str) {
    if let Ok(mut cache) = chat_images().lock() {
        cache.forget(sha256);
    }
}

/// Reads and downscales a photo for the chat. Runs on the worker thread; never
/// call it from the UI thread.
fn decode_chat_image(path: &Path) -> Option<Arc<Image>> {
    let bytes = std::fs::read(path).ok()?;
    let decoded = image::load_from_memory(&bytes).ok()?;
    downscale_chat_image(decoded)
}

/// Extracts the first frame of a video and downscales it like a photo. Runs on
/// the worker thread; the container is handed to the platform decoder or
/// `ffmpeg`, never read into memory as an image.
fn decode_video_chat_image(path: &Path) -> Option<Arc<Image>> {
    downscale_chat_image(first_video_frame(path)?)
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
    // JPEG is much cheaper to encode than PNG and still decodes to the same
    // dimensions. The encoder reads the RGB channels straight from the buffer
    // (alpha, which a photo does not need, is dropped per pixel), so no second
    // thumbnail-sized buffer is allocated for the conversion.
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, CHAT_IMAGE_JPEG_QUALITY)
        .encode_image(&thumbnail)
        .ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Jpeg, jpeg)))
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
        let Some(path) = tiny_mp4() else {
            // Video thumbnails degrade to extension labels without ffmpeg.
            return;
        };

        let (preview, thumbnail) = video_details(&path);
        let preview = preview.expect("preview should encode");
        assert_eq!((preview.width, preview.height), (64, 32));
        assert_eq!((preview.preview_width, preview.preview_height), (128, 64));
        assert!(thumbnail.is_some(), "upload tray should get a thumbnail");

        let _ = std::fs::remove_file(path);
    }

    /// Generates a one-second 64×32 mp4 in the temp directory. Returns `None`
    /// when ffmpeg is not installed, so video tests can skip quietly.
    fn tiny_mp4() -> Option<std::path::PathBuf> {
        if Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_err()
        {
            return None;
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
        if generated.is_ok_and(|status| status.success()) {
            Some(path)
        } else {
            let _ = std::fs::remove_file(path);
            None
        }
    }

    #[test]
    fn video_chat_thumbnail_is_the_first_frame() {
        let Some(path) = tiny_mp4() else {
            // Without ffmpeg a downloaded video falls back to its label.
            return;
        };
        crate::client::path_cache::record(&path, true);

        let sha256 = format!("test-video-{}", uuid::Uuid::new_v4());
        assert!(
            video_chat_image(&sha256, &path).is_none(),
            "first call schedules a decode"
        );
        let image = wait_for_video_chat_image(&sha256, &path)
            .expect("first frame should be decoded");
        assert!(
            image.bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "frame thumbnails are JPEG encoded"
        );
        let decoded = image::load_from_memory(&image.bytes).unwrap();
        assert_eq!(
            (decoded.width(), decoded.height()),
            (64, 32),
            "the frame keeps the video aspect ratio"
        );
        assert!(has_chat_image(&sha256), "the shared cache reports videos too");
        assert!(
            !chat_image_pending(&sha256),
            "a cached video thumbnail is not pending"
        );

        clear_chat_image(&sha256);
        let _ = std::fs::remove_file(path);
    }

    fn wait_for_video_chat_image(sha256: &str, path: &Path) -> Option<Arc<Image>> {
        for _ in 0..500 {
            if let Some(image) = video_chat_image(sha256, path) {
                return Some(image);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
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
        for _ in 0..500 {
            if let Ok(cache) = chat_images().lock()
                && cache.failed.contains(sha256)
                && !cache.in_flight.contains(sha256)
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
        assert!(
            image.bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "downscaled thumbnails are JPEG encoded"
        );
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
            let cache = chat_images().lock().unwrap();
            assert!(
                !cache.in_flight.contains(sha256.as_str()),
                "no slot may leak"
            );
            assert!(
                !cache.failed.contains(sha256.as_str()),
                "a miss is not a failure"
            );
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

        let key: Arc<str> = Arc::from(sha256.as_str());
        chat_images().lock().unwrap().in_flight.insert(key.clone());
        assert!(chat_image(&sha256, &path).is_none());
        std::thread::sleep(std::time::Duration::from_millis(200));
        {
            let cache = chat_images().lock().unwrap();
            assert!(cache.in_flight.contains(&*key), "the claim stays untouched");
            assert!(!cache.images.contains_key(&*key), "no duplicate decode ran");
        }

        // Release the fake claim; the next call should schedule the real work.
        chat_images().lock().unwrap().in_flight.remove(&*key);
        assert!(wait_for_chat_image(&sha256, &path).is_some());

        clear_chat_image(&sha256);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn chat_image_cache_evicts_the_oldest_entry() {
        let image = tiny_png_image();

        let mut cache = ChatImages::default();
        for index in 0..=CHAT_IMAGE_CACHE_LIMIT {
            cache.insert(&index.to_string(), Arc::clone(&image));
        }
        assert_eq!(cache.images.len(), CHAT_IMAGE_CACHE_LIMIT);
        assert!(!cache.images.contains_key("0"));
        assert!(
            cache
                .images
                .contains_key(CHAT_IMAGE_CACHE_LIMIT.to_string().as_str())
        );
    }

    #[test]
    fn chat_image_cache_keeps_recently_drawn_entries() {
        let image = tiny_png_image();

        let mut cache = ChatImages::default();
        for index in 0..CHAT_IMAGE_CACHE_LIMIT {
            cache.insert(&index.to_string(), Arc::clone(&image));
        }
        // Drawing the oldest photo moves it to the back of the eviction queue.
        assert!(cache.get("0").is_some());
        cache.insert("new", Arc::clone(&image));

        assert!(cache.images.contains_key("0"), "a drawn entry survives");
        assert!(!cache.images.contains_key("1"), "the idle entry is evicted");
    }

    #[test]
    fn decode_pool_is_bounded_and_adaptive() {
        let limit = chat_decode_limit();
        assert!(
            (CHAT_IMAGE_DECODE_MIN..=CHAT_IMAGE_DECODE_MAX).contains(&limit),
            "pool stays within safe bounds"
        );
        assert_eq!(limit, chat_decode_limit(), "the pool size is computed once");
    }

    fn tiny_png_image() -> Arc<Image> {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        Arc::new(Image::from_bytes(ImageFormat::Png, png))
    }
}
