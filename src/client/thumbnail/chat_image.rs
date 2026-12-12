//! Bounded cache of downscaled chat thumbnails and its decode worker pool.
//!
//! Photos and videos share one cache keyed by the content digest, so a video
//! thumbnail is awaited with the same predicates as a photo. The UI thread only
//! performs a hash lookup and a short lock; the decode runs on a detached
//! worker thread within a pool that scales with the device cores.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use gpui::{App, Image, ImageFormat, Window};

use super::video::first_video_frame;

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
pub(super) const CHAT_IMAGE_CACHE_LIMIT: usize = 64;

/// Number of failed digests remembered so a corrupt file is not decoded again
/// every time the view repaints.
const CHAT_IMAGE_FAILURE_LIMIT: usize = 128;

/// Lower bound of the decode pool. Two decodes keep the UI responsive on a
/// dual-core phone.
pub(super) const CHAT_IMAGE_DECODE_MIN: usize = 2;

/// Upper bound of the decode pool. Every in-flight decode holds one
/// full-resolution RGBA buffer (a 12 MP photo costs ~48 MB), and a long message
/// list can request many thumbnails in one frame, so the pool is capped instead
/// of starting one decode per visible photo.
pub(super) const CHAT_IMAGE_DECODE_MAX: usize = 4;

/// Decodes allowed to run at the same time. Scales with the cores of the device
/// within [`CHAT_IMAGE_DECODE_MIN`]..=[`CHAT_IMAGE_DECODE_MAX`]; requests that
/// find the pool busy simply return `None` and are retried on the next repaint.
pub(super) fn chat_decode_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::thread::available_parallelism().map_or(CHAT_IMAGE_DECODE_MIN, |cores| {
            cores
                .get()
                .clamp(CHAT_IMAGE_DECODE_MIN, CHAT_IMAGE_DECODE_MAX)
        })
    })
}

/// Bumped whenever a decode finishes, successfully or not. Detached workers
/// cannot notify a view, so the idle poll compares this counter and repaints
/// once per completion instead of the tile asking for a frame every paint.
static CHAT_IMAGE_REVISION: AtomicU64 = AtomicU64::new(0);

/// Decodes currently running or queued in the worker pool. While this is
/// non-zero the idle poll ticks faster so a finished thumbnail appears within
/// a few frames, without repainting at vsync.
static CHAT_IMAGE_DECODING: AtomicUsize = AtomicUsize::new(0);

/// Monotonic counter of finished decodes; see [`chat_image_revision`].
pub fn chat_image_revision() -> u64 {
    CHAT_IMAGE_REVISION.load(Ordering::Relaxed)
}

/// True while at least one thumbnail decode is running or queued.
pub fn chat_decode_active() -> bool {
    CHAT_IMAGE_DECODING.load(Ordering::Relaxed) > 0
}

#[derive(Default)]
pub(super) struct ChatImages {
    /// Keyed by the content digest. `Arc<str>` lets the eviction queue point at
    /// the same key without copying the digest, and `Arc<Image>` keeps a ready
    /// thumbnail shared with every element that draws it.
    pub(super) images: HashMap<Arc<str>, Arc<Image>>,
    /// Recency order, used to evict the least recently drawn entry.
    order: VecDeque<Arc<str>>,
    /// Digests whose file could not be decoded. Bounded the same way.
    pub(super) failed: HashSet<Arc<str>>,
    failed_order: VecDeque<Arc<str>>,
    /// Digests currently being decoded by a worker thread.
    pub(super) in_flight: HashSet<Arc<str>>,
    /// Images dropped by the capacity limit, waiting for the UI thread to
    /// release their atlas tiles and decoded buffers. Eviction runs on a decode
    /// worker, which cannot touch the window or the app asset cache.
    evicted: Vec<Arc<Image>>,
}

impl ChatImages {
    pub(super) fn get(&mut self, sha256: &str) -> Option<Arc<Image>> {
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

    pub(super) fn insert(&mut self, sha256: &str, image: Arc<Image>) {
        let key: Arc<str> = Arc::from(sha256);
        if self.images.insert(Arc::clone(&key), image).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > CHAT_IMAGE_CACHE_LIMIT {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(image) = self.images.remove(&oldest) {
                self.evicted.push(image);
            }
        }
    }

    /// Hands the evicted images to the UI thread, which is the only place that
    /// can release their sprite-atlas tiles and asset-cache entries.
    ///
    /// An image whose id is still cached under another digest is skipped: GPUI
    /// keys both the asset cache and the atlas by the hash of the bytes, so
    /// releasing it would drop the tile the live entry is drawing. Identical
    /// thumbnails can only collide when two files downscale to the same JPEG.
    pub(super) fn take_evicted(&mut self) -> Vec<Arc<Image>> {
        std::mem::take(&mut self.evicted)
            .into_iter()
            .filter(|image| !self.images.values().any(|cached| cached.id() == image.id()))
            .collect()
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

pub(super) fn chat_images() -> &'static Mutex<ChatImages> {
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
    CHAT_IMAGE_DECODING.fetch_add(1, Ordering::Relaxed);
    std::thread::spawn(move || {
        // Bumped when the worker leaves, so a panic cannot leave the pool
        // looking busy forever.
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                CHAT_IMAGE_DECODING.fetch_sub(1, Ordering::Relaxed);
                CHAT_IMAGE_REVISION.fetch_add(1, Ordering::Relaxed);
            }
        }
        let _done = Done;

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

/// Releases the GPU and asset-cache state of thumbnails the LRU evicted.
///
/// The cache only owns the encoded JPEG bytes. GPUI keeps the decoded
/// `RenderImage` and its sprite-atlas tile alive until `drop_image` and
/// `remove_asset` run, and both need the UI thread, so eviction records the
/// images here and the frame drains them. Without this, the atlas keeps a tile
/// per photo ever shown (and roughly one 1 MB decoded image), even though the
/// LRU is bounded. A re-render after eviction simply schedules a new decode.
pub fn release_evicted_chat_images(window: &mut Window, cx: &mut App) {
    let evicted = chat_images()
        .lock()
        .map(|mut cache| cache.take_evicted())
        .unwrap_or_default();
    for image in evicted {
        if let Some(render) = Arc::clone(&image).get_render_image(window, cx) {
            // Atlas tiles are keyed by image id, so this frees them even after
            // the scene that painted them is gone.
            let _ = window.drop_image(render);
        }
        image.remove_asset(cx);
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
