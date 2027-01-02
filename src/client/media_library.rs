//! Device media library for the attachment bottom sheet.
//!
//! The sheet shows files that live on the device, not files already cached by
//! the app: Android lists MediaStore entries (images and videos on the *Media*
//! tab, audio on *Music*, every other document on *Files*), desktop scans the
//! standard user folders (Pictures, Videos, Music, Downloads, Documents).
//!
//! Like the chat thumbnail cache, everything the UI touches is a snapshot:
//!
//! * [`snapshot`] returns an `Arc<LibrarySnapshot>` the render thread can keep
//!   across frames; a mutation invalidates the cached snapshot and bumps
//!   [`revision`], which the idle poll compares like `NetState::revision`.
//! * Listing and paging run on detached worker threads (`open_tab`,
//!   `load_more`, `refresh`); the render thread only locks for the snapshot
//!   lookup and never performs JNI or filesystem I/O.
//! * [`thumbnail`] behaves like `thumbnail::chat_image`: a cache hit is a hash
//!   lookup, a miss schedules a decode on a bounded worker pool (2–4 workers)
//!   and reports completion through [`thumbnail_revision`]. Evicted images are
//!   released with [`release_evicted_thumbnails`].
//! * Android runtime permissions (READ_MEDIA_IMAGES/VIDEO/AUDIO on API 33+,
//!   READ_EXTERNAL_STORAGE on API ≤ 32) are exposed as a cached
//!   [`PermissionState`] per tab; [`request_permissions`] shows the system
//!   dialog from a worker thread and reloads the tab once granted.
//! * [`import_to_cache`] turns a selected item into a readable local file:
//!   Android copies the content URI into the app cache exactly like the path
//!   picker does, desktop returns the original path.
//!
//! Platform code lives in `media_library/android.rs` (JNI bridge to
//! `GpuiMediaLibrary.java`) and `media_library/desktop.rs` (recursive scan of
//! the standard folders). `Browse…` through `cx.prompt_for_paths` stays
//! available for files MediaStore cannot see.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{App, Image, Window};

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as platform;
#[cfg(not(target_os = "android"))]
mod desktop;
#[cfg(not(target_os = "android"))]
use desktop as platform;

/// Number of items one listing request produces. Android asks MediaStore for
/// one row more to learn whether another page exists without a second query.
pub const PAGE_SIZE: usize = 60;

/// Decoded thumbnails kept in memory. The least recently drawn entry is evicted
/// first, matching `thumbnail::chat_image`.
const THUMBNAIL_CACHE_LIMIT: usize = 96;

/// Failed ids remembered so a corrupt file is not decoded on every repaint.
const THUMBNAIL_FAILURE_LIMIT: usize = 128;

/// Upper bound of images waiting for [`release_evicted_thumbnails`]. The UI
/// thread drains the queue every frame; the cap only matters if nobody ever
/// calls it, so the queue cannot grow without bound.
const THUMBNAIL_EVICTED_LIMIT: usize = THUMBNAIL_CACHE_LIMIT;

/// Bounds of the thumbnail decode pool. Every in-flight decode holds one
/// decoded bitmap (a 12 MP photo is ~48 MB in RGBA), so a grid that requests
/// dozens of tiles in one frame must not start one decode per tile.
const THUMBNAIL_DECODE_MIN: usize = 2;
const THUMBNAIL_DECODE_MAX: usize = 4;

/// The three tabs of the attachment sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaTab {
    /// Images and videos.
    Media,
    /// Audio files.
    Music,
    /// Documents and every other non-media file.
    Files,
}

impl MediaTab {
    pub const ALL: [Self; 3] = [Self::Media, Self::Music, Self::Files];

    pub const fn index(self) -> usize {
        match self {
            Self::Media => 0,
            Self::Music => 1,
            Self::Files => 2,
        }
    }
}

/// What a library entry is. The kind selects both the tab it appears in and
/// whether the grid asks for a visual thumbnail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    Other,
}

impl MediaKind {
    pub const fn tab(self) -> MediaTab {
        match self {
            Self::Image | Self::Video => MediaTab::Media,
            Self::Audio => MediaTab::Music,
            Self::Other => MediaTab::Files,
        }
    }

    /// Images and videos get a visual thumbnail; audio and documents show an
    /// extension label or an icon.
    pub const fn is_visual(self) -> bool {
        matches!(self, Self::Image | Self::Video)
    }

    pub const fn is_playable(self) -> bool {
        matches!(self, Self::Video | Self::Audio)
    }
}

/// Where the bytes of an entry live before it is imported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaSource {
    /// A real filesystem path (desktop library).
    LocalPath(PathBuf),
    /// A MediaStore `content://` URI (Android library).
    ContentUri(String),
}

/// One entry of the device library. Cheap to clone; snapshots own clones of
/// the loaded entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaItem {
    /// Stable identity: the MediaStore content URI on Android, a FNV-1a hash
    /// of the absolute path on desktop. Also the thumbnail cache key.
    pub id: String,
    /// Display name without any directory (file name).
    pub name: String,
    /// Bytes reported by the platform; `0` when MediaStore does not know it.
    pub size: u64,
    pub kind: MediaKind,
    /// Duration for audio and video when the platform reports it in metadata
    /// (Android MediaStore). Desktop entries carry `None`; the chat attachment
    /// flow probes the duration after selection when ffprobe is available.
    pub duration_ms: Option<u64>,
    /// Newest-first sort key in milliseconds since the Unix epoch: `DATE_ADDED`
    /// on Android, last modification time on desktop.
    pub date_ms: Option<u64>,
    pub source: MediaSource,
}

impl MediaItem {
    /// The original path for desktop entries. Android entries have no path
    /// until [`import_to_cache`] copies them into the app cache.
    pub fn local_path(&self) -> Option<&std::path::Path> {
        match &self.source {
            MediaSource::LocalPath(path) => Some(path),
            MediaSource::ContentUri(_) => None,
        }
    }
}

/// Cached runtime permission state of one tab.
///
/// Desktop always reports [`PermissionState::Granted`]. Android updates the
/// cache from worker threads — [`permission_state`] itself never calls JNI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionState {
    /// The tab has not been opened yet; the check is still pending.
    Unknown,
    Granted,
    /// Not granted and the system dialog has not been shown in this session.
    /// The UI shows "Разрешить доступ" and calls [`request_permissions`].
    Requestable,
    /// The user was already asked (or the tab failed its permission check) and
    /// the permission is still missing. Offer the button plus a settings hint
    /// via [`open_permission_settings`].
    Denied,
}

/// Lifecycle of the listing of one tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryStatus {
    /// Never opened; [`open_tab`] starts the first page.
    Idle,
    /// The first page is being loaded.
    Loading,
    /// Listing loaded (possibly empty); items may be extended with
    /// [`load_more`].
    Ready,
    /// Android: the tab's runtime permission is not granted. Use
    /// [`permission_state`] to decide whether to show the request button.
    NeedsPermission,
    /// The first page failed; see [`LibrarySnapshot::error`].
    Failed,
}

/// Immutable view of one tab for the UI. Grab it with [`snapshot`] every frame
/// (cheap `Arc` clone) and keep it across the frame.
#[derive(Clone, Debug)]
pub struct LibrarySnapshot {
    pub tab: MediaTab,
    /// Revision of the library state when this snapshot was built.
    pub revision: u64,
    /// Entries loaded so far, newest first.
    pub items: Arc<[MediaItem]>,
    pub status: LibraryStatus,
    /// Detail for [`LibraryStatus::Failed`] or a failed [`load_more`]. Cleared
    /// by the next successful page.
    pub error: Option<String>,
    /// Another page can be requested with [`load_more`].
    pub has_more: bool,
    /// A [`load_more`] request is in flight; `items` stay valid.
    pub loading_more: bool,
    /// Cached permission state of this tab.
    pub permission: PermissionState,
}

/// A worker job: `(tab, generation, offset)`.
type LoadRequest = (MediaTab, u64, usize);

/// Result of one platform listing call. Produced on a worker thread. Each
/// platform constructs only its own variants (Android pages, desktop complete
/// list); the shared state handles all of them.
#[allow(dead_code)]
enum LoadResult {
    /// Android: the tab's runtime permission is missing; no query was made.
    NeedsPermission,
    /// Android: one MediaStore page for the given offset. `consumed` is the
    /// number of rows the query advanced over (malformed rows still move the
    /// offset so a paging loop cannot repeat a page forever).
    Page {
        items: Vec<MediaItem>,
        has_more: bool,
        consumed: usize,
    },
    /// Desktop: the whole tab was scanned. The state splits it into the first
    /// page and a buffer that [`load_more`] reveals without another scan.
    CompleteList(Vec<MediaItem>),
    Failed(String),
}

/// Maps a permission check result to the public state. Pure so the mapping is
/// testable without Android.
fn permission_state_from(granted: bool, requested_before: bool) -> PermissionState {
    if granted {
        PermissionState::Granted
    } else if requested_before {
        PermissionState::Denied
    } else {
        PermissionState::Requestable
    }
}

/// Extension → kind classification shared by the desktop scan and the Android
/// extension fallback (some providers leave the MIME column empty).
fn classify_extension(extension: &str) -> MediaKind {
    match extension.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "heic" | "heif" | "avif" | "tif"
        | "tiff" => MediaKind::Image,
        "mp4" | "m4v" | "webm" | "mkv" | "mov" | "avi" | "3gp" | "3g2" | "wmv" | "flv" | "mpg"
        | "mpeg" | "ts" | "m2ts" | "mts" | "ogv" | "asf" => MediaKind::Video,
        "mp3" | "m4a" | "m4b" | "aac" | "ogg" | "oga" | "opus" | "wav" | "flac" | "aiff"
        | "aif" | "wma" | "alac" => MediaKind::Audio,
        _ => MediaKind::Other,
    }
}

/// FNV-1a 64-bit hash. Used for desktop item ids (stable across runs, unlike
/// `DefaultHasher`) and for Android thumbnail file names.
fn fnv1a64(bytes: &[u8]) -> u64 {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

/// File-system-safe key for one cached thumbnail (hex only, checked again on
/// the Java side before it becomes a file name).
fn thumb_key(id: &str) -> String {
    format!("{:016x}", fnv1a64(id.as_bytes()))
}

/// Parses one row returned by `GpuiMediaLibrary.queryTab`:
/// `uri \t name \t size \t mime \t durationMs \t dateMs`.
#[cfg(any(target_os = "android", test))]
fn parse_android_row(row: &str) -> Option<MediaItem> {
    let mut fields = row.split('\t');
    let uri = fields.next()?;
    if uri.is_empty() {
        return None;
    }
    let name = fields.next().unwrap_or_default();
    let size = fields
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let mime = fields.next().unwrap_or_default();
    let duration_ms = fields
        .next()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .map(|value| value as u64);
    let date_ms = fields
        .next()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
        .map(|value| value as u64);
    let name = if name.is_empty() {
        uri.rsplit('/').next().unwrap_or("file").to_string()
    } else {
        name.to_string()
    };
    let kind = kind_from_mime(mime, &name);
    Some(MediaItem {
        id: uri.to_string(),
        name,
        size,
        kind,
        duration_ms,
        date_ms,
        source: MediaSource::ContentUri(uri.to_string()),
    })
}

#[cfg(any(target_os = "android", test))]
fn kind_from_mime(mime: &str, name: &str) -> MediaKind {
    let mime = mime.trim().to_ascii_lowercase();
    if mime.starts_with("image/") {
        return MediaKind::Image;
    }
    if mime.starts_with("video/") {
        return MediaKind::Video;
    }
    if mime.starts_with("audio/") {
        return MediaKind::Audio;
    }
    if !mime.is_empty() && mime != "application/octet-stream" {
        return MediaKind::Other;
    }
    let extension = std::path::Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("");
    classify_extension(extension)
}

// ── Library state ───────────────────────────────────────────────────────────

/// One tab's listing state. Kept separate so switching tabs returns to the
/// already loaded page set without another scan.
struct TabData {
    /// Incremented on every reload; worker results from an older generation
    /// are dropped.
    generation: u64,
    permission: PermissionState,
    /// A runtime permission request was started in this session.
    requested: bool,
    /// A permission dialog is currently pending.
    requesting: bool,
    status: LibraryStatus,
    error: Option<String>,
    loading_more: bool,
    has_more: bool,
    /// Query offset for the next Android page.
    next_offset: usize,
    visible: Vec<MediaItem>,
    seen: HashSet<String>,
    /// Desktop remainder of a completed scan.
    buffered: VecDeque<MediaItem>,
    snapshot: Option<Arc<LibrarySnapshot>>,
}

impl Default for TabData {
    fn default() -> Self {
        Self {
            generation: 0,
            permission: PermissionState::Unknown,
            requested: false,
            requesting: false,
            status: LibraryStatus::Idle,
            error: None,
            loading_more: false,
            has_more: false,
            next_offset: 0,
            visible: Vec::new(),
            seen: HashSet::new(),
            buffered: VecDeque::new(),
            snapshot: None,
        }
    }
}

struct LibraryState {
    current_tab: MediaTab,
    revision: u64,
    tabs: [TabData; 3],
}

impl LibraryState {
    fn new() -> Self {
        #[allow(unused_mut)]
        let mut tabs: [TabData; 3] = Default::default();
        // Desktop has no library permission prompt; Android starts Unknown
        // and learns the real state from the worker.
        #[cfg(not(target_os = "android"))]
        for tab in &mut tabs {
            tab.permission = PermissionState::Granted;
        }
        Self {
            current_tab: MediaTab::Media,
            revision: 0,
            tabs,
        }
    }

    fn bump(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }

    /// Clears a tab and marks it loading. Returns the generation the worker
    /// result must carry to be applied.
    fn reset_tab(&mut self, tab: MediaTab) -> u64 {
        let generation;
        {
            let data = &mut self.tabs[tab.index()];
            data.generation = data.generation.wrapping_add(1);
            data.visible.clear();
            data.seen.clear();
            data.buffered.clear();
            data.next_offset = 0;
            data.status = LibraryStatus::Loading;
            data.error = None;
            data.loading_more = false;
            data.has_more = false;
            data.snapshot = None;
            generation = data.generation;
        }
        self.bump();
        generation
    }

    /// Switches to `tab`. Starts the first page when the tab has nothing
    /// usable yet (never loaded, permission was missing, or the last load
    /// failed); an already loaded tab is served from cache.
    fn open_tab(&mut self, tab: MediaTab) -> Option<LoadRequest> {
        self.current_tab = tab;
        let status = self.tabs[tab.index()].status;
        if matches!(status, LibraryStatus::Ready | LibraryStatus::Loading) {
            return None;
        }
        let generation = self.reset_tab(tab);
        Some((tab, generation, 0))
    }

    /// Forces the current tab to be listed again.
    fn refresh(&mut self) -> LoadRequest {
        let tab = self.current_tab;
        let generation = self.reset_tab(tab);
        (tab, generation, 0)
    }

    /// Advances the current tab by one page. Desktop pages are already
    /// buffered from the scan, so they are revealed synchronously (`None`);
    /// Android returns a request for the next MediaStore page.
    fn load_more(&mut self) -> Option<LoadRequest> {
        let tab = self.current_tab;
        let data = &mut self.tabs[tab.index()];
        if data.status != LibraryStatus::Ready || data.loading_more || !data.has_more {
            return None;
        }
        if !data.buffered.is_empty() {
            let mut revealed = 0;
            while revealed < PAGE_SIZE {
                let Some(item) = data.buffered.pop_front() else {
                    break;
                };
                if data.seen.insert(item.id.clone()) {
                    data.visible.push(item);
                }
                revealed += 1;
            }
            data.has_more = !data.buffered.is_empty();
            data.error = None;
            data.snapshot = None;
            self.bump();
            return None;
        }
        data.loading_more = true;
        data.error = None;
        let offset = data.next_offset;
        let generation = data.generation;
        data.snapshot = None;
        self.bump();
        Some((tab, generation, offset))
    }

    fn apply_load_result(
        &mut self,
        tab: MediaTab,
        generation: u64,
        offset: usize,
        result: LoadResult,
    ) {
        let requested = self.tabs[tab.index()].requested;
        let data = &mut self.tabs[tab.index()];
        if data.generation != generation {
            return;
        }
        data.loading_more = false;
        match result {
            LoadResult::NeedsPermission => {
                data.permission = permission_state_from(false, requested);
                data.status = LibraryStatus::NeedsPermission;
                data.error = None;
                data.has_more = false;
                data.next_offset = 0;
                data.visible.clear();
                data.seen.clear();
                data.buffered.clear();
            }
            LoadResult::Page {
                items,
                has_more,
                consumed,
            } => {
                data.permission = PermissionState::Granted;
                if offset == 0 {
                    data.visible.clear();
                    data.seen.clear();
                }
                for item in items {
                    if data.seen.insert(item.id.clone()) {
                        data.visible.push(item);
                    }
                }
                data.next_offset = offset.saturating_add(consumed);
                data.has_more = has_more;
                data.status = LibraryStatus::Ready;
                data.error = None;
            }
            LoadResult::CompleteList(items) => {
                data.permission = PermissionState::Granted;
                data.visible.clear();
                data.seen.clear();
                data.buffered.clear();
                // Only the visible page is marked as seen: buffered items are
                // deduplicated when `load_more` reveals them, so the first
                // reveal cannot be swallowed by the `seen` set.
                let mut listed = HashSet::new();
                for item in items {
                    if !listed.insert(item.id.clone()) {
                        continue;
                    }
                    if data.visible.len() < PAGE_SIZE {
                        data.seen.insert(item.id.clone());
                        data.visible.push(item);
                    } else {
                        data.buffered.push_back(item);
                    }
                }
                data.has_more = !data.buffered.is_empty();
                data.next_offset = data.visible.len();
                data.status = LibraryStatus::Ready;
                data.error = None;
            }
            LoadResult::Failed(message) => {
                // A failed page (including a MediaStore query rejected with
                // SecurityException) never upgrades the permission state: a
                // missing grant is reported through `NeedsPermission`, so the
                // «Разрешить доступ» button stays reachable.
                if offset == 0 && data.visible.is_empty() {
                    data.status = LibraryStatus::Failed;
                }
                data.error = Some(message);
            }
        }
        data.snapshot = None;
        self.bump();
    }

    /// Marks a permission request as running; refuses a second one.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn begin_permission_request(&mut self, tab: MediaTab) -> bool {
        let data = &mut self.tabs[tab.index()];
        if data.requesting {
            return false;
        }
        data.requesting = true;
        true
    }

    /// Clears the `requesting` guard after a request that never produced a
    /// result (worker spawn failure or panic). Keeps the tab in the "asked,
    /// denied" state so the «Разрешить доступ» button becomes usable again
    /// instead of staying disabled forever.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn abort_permission_request(&mut self, tab: MediaTab) {
        let data = &mut self.tabs[tab.index()];
        if !data.requesting {
            return;
        }
        data.requesting = false;
        data.requested = true;
        data.permission = permission_state_from(false, true);
        data.snapshot = None;
        self.bump();
    }

    /// Applies the outcome of a runtime permission request. Returns a reload
    /// request when the grant now lets the current tab load.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    fn apply_permission_result(&mut self, tab: MediaTab, granted: bool) -> Option<LoadRequest> {
        let reload;
        {
            let current = self.current_tab;
            let data = &mut self.tabs[tab.index()];
            data.requesting = false;
            data.requested = true;
            data.permission = permission_state_from(granted, true);
            data.snapshot = None;
            reload = granted && current == tab && data.status == LibraryStatus::NeedsPermission;
            if !granted && data.status == LibraryStatus::Ready {
                data.status = LibraryStatus::NeedsPermission;
                data.visible.clear();
                data.seen.clear();
                data.buffered.clear();
                data.has_more = false;
                data.next_offset = 0;
                data.error = None;
            }
        }
        if reload {
            let generation = self.reset_tab(tab);
            return Some((tab, generation, 0));
        }
        self.bump();
        None
    }

    fn snapshot(&mut self, tab: MediaTab) -> Arc<LibrarySnapshot> {
        let revision = self.revision;
        let data = &mut self.tabs[tab.index()];
        if let Some(snapshot) = &data.snapshot {
            return Arc::clone(snapshot);
        }
        let snapshot = Arc::new(LibrarySnapshot {
            tab,
            revision,
            items: Arc::from(data.visible.clone()),
            status: data.status,
            error: data.error.clone(),
            has_more: data.has_more,
            loading_more: data.loading_more,
            permission: data.permission,
        });
        data.snapshot = Some(Arc::clone(&snapshot));
        snapshot
    }
}

// ── Global state and public listing API ─────────────────────────────────────

static STATE: OnceLock<Mutex<LibraryState>> = OnceLock::new();
static REVISION: AtomicU64 = AtomicU64::new(0);

fn state() -> &'static Mutex<LibraryState> {
    STATE.get_or_init(|| Mutex::new(LibraryState::new()))
}

fn with_state<T>(f: impl FnOnce(&mut LibraryState) -> T) -> T {
    let mut guard = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let outcome = f(&mut guard);
    REVISION.store(guard.revision, Ordering::Release);
    outcome
}

/// Monotonic revision of the library state. Bumped after every mutation; the
/// idle poll compares it (like `NetState::revision`) and repaints on change.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

/// True while a listing, a page or a permission request is in flight. The idle
/// poll shortens its tick while this is true, mirroring `chat_decode_active`.
pub fn is_loading() -> bool {
    let guard = state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.tabs.iter().any(|tab| {
        matches!(tab.status, LibraryStatus::Loading) || tab.loading_more || tab.requesting
    })
}

/// True while the library needs a fast poll: a listing/permission request or a
/// thumbnail decode is running.
pub fn is_active() -> bool {
    is_loading() || thumbnail_decode_active()
}

/// Switches to `tab` and starts loading its first page when the tab has not
/// been loaded yet (or failed, or needs its permission re-checked). Call when
/// the sheet opens and when the user taps a tab. Cheap and non-blocking.
pub fn open_tab(tab: MediaTab) {
    let request = with_state(|state| state.open_tab(tab));
    spawn_page(request);
}

/// Forces the current tab to be listed again (also re-checks the Android
/// permission). Clears the previous items and failure cache.
pub fn refresh() {
    clear_failed_thumbnails();
    let request = with_state(|state| state.refresh());
    spawn_page(Some(request));
}

/// Requests the next page of the current tab. No-op while loading, when there
/// is no next page, or when the tab is not loaded. Desktop pages are served
/// from the buffered scan instantly; Android queries MediaStore on a worker.
pub fn load_more() {
    let request = with_state(|state| state.load_more());
    spawn_page(request);
}

/// Immutable snapshot of one tab. The first call after a change builds it;
/// later calls return the same `Arc`, so calling it every frame is cheap.
pub fn snapshot(tab: MediaTab) -> Arc<LibrarySnapshot> {
    with_state(|state| state.snapshot(tab))
}

/// Cached permission state of a tab. Non-blocking — updated by the worker that
/// loads the tab and by [`request_permissions`].
pub fn permission_state(tab: MediaTab) -> PermissionState {
    with_state(|state| state.tabs[tab.index()].permission)
}

/// Clears the per-tab `requesting` guard when the permission worker exits
/// without applying a result (panic in the JNI helper or in the state).
/// `requesting` is a UI guard only: it must never stay `true`, otherwise the
/// «Разрешить доступ» button is dead until the app restarts.
#[cfg(target_os = "android")]
struct RequestingGuard {
    tab: MediaTab,
    armed: bool,
}

#[cfg(target_os = "android")]
impl RequestingGuard {
    fn new(tab: MediaTab) -> Self {
        Self { tab, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(target_os = "android")]
impl Drop for RequestingGuard {
    fn drop(&mut self) {
        if self.armed {
            with_state(|state| state.abort_permission_request(self.tab));
        }
    }
}

/// Starts the Android runtime permission request for `tab` on a worker thread
/// (the system dialog blocks the caller until the user answers). Returns
/// `true` when a request was started. Once granted the current tab reloads
/// automatically and [`revision`] moves; when denied the state becomes
/// [`PermissionState::Denied`]. Desktop always returns `false`.
pub fn request_permissions(tab: MediaTab) -> bool {
    #[cfg(target_os = "android")]
    {
        if !with_state(|state| state.begin_permission_request(tab)) {
            return false;
        }
        let spawned = std::thread::Builder::new()
            .name("tamuco-media-perm".to_string())
            .spawn(move || {
                // Contract: every outcome — grant, refusal, overlap rejection
                // (Java returns denied), JNI error or panic — must clear the
                // tab's `requesting` flag. `catch_unwind` turns a panic into a
                // denial so `apply_permission_result` runs, and the guard is
                // the finally-equivalent for a panic in the state code itself.
                let mut guard = RequestingGuard::new(tab);
                let granted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    platform::request_permission(tab)
                }))
                .unwrap_or(false);
                let reload = with_state(|state| state.apply_permission_result(tab, granted));
                guard.disarm();
                spawn_page(reload);
            })
            .is_ok();
        if !spawned {
            with_state(|state| state.abort_permission_request(tab));
        }
        spawned
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = tab;
        false
    }
}

/// Opens the system app-settings page (the fallback hint after a denied
/// permission). Runs on a worker thread; returns `true` when dispatched.
/// No-op on desktop.
pub fn open_permission_settings() -> bool {
    #[cfg(target_os = "android")]
    {
        std::thread::Builder::new()
            .name("tamuco-media-settings".to_string())
            .spawn(|| {
                let _ = platform::open_settings();
            })
            .is_ok()
    }
    #[cfg(not(target_os = "android"))]
    {
        false
    }
}

/// Turns a selected library entry into a readable local file. Blocking — call
/// from a worker/background executor, never from the render thread.
///
/// Desktop returns the original path unchanged. Android copies the
/// `content://` stream into `cache/gpui-import-<uuid>/<display_name>` (the
/// same layout `GpuiPathPicker` uses) so the existing attachment flow can read
/// it after the URI grant is gone. Entries larger than the protocol limit are
/// rejected before copying.
pub fn import_to_cache(item: &MediaItem) -> Result<PathBuf, String> {
    let limit = crate::protocol::MAX_FILE_SIZE;
    if item.size > limit {
        return Err(format!("файл больше {} МБ", limit >> 20));
    }
    let path = platform::import(item)?;
    // The platform's SIZE column is advisory (a streaming copy can exceed
    // it), so validate the real file before handing the path to the upload
    // flow. A rejected copy must not leave its `gpui-import-<uuid>` directory
    // in the cache.
    if let Err(message) = validate_imported(&path, limit) {
        discard_imported(&path);
        return Err(message);
    }
    Ok(path)
}

/// Post-copy validation shared by both platforms: the imported path must be a
/// non-empty regular file within the protocol limit.
fn validate_imported(path: &Path, limit: u64) -> Result<(), String> {
    let metadata =
        std::fs::metadata(path).map_err(|_| "не удалось прочитать выбранный файл".to_string())?;
    if !metadata.is_file() {
        return Err("выбранный файл недоступен".to_string());
    }
    let size = metadata.len();
    if size == 0 {
        return Err("файл пустой".to_string());
    }
    if size > limit {
        return Err(format!("файл больше {} МБ", limit >> 20));
    }
    Ok(())
}

/// Removes the `cache/gpui-import-<uuid>` directory that holds an imported
/// file (Android copy of a content URI). Call it when the user cancels the
/// attachment or the upload fails, passing the path returned by
/// [`import_to_cache`] (the imported file) or the import directory itself.
///
/// Safety: only an immediate child of the app cache directory whose name
/// starts with `gpui-import-` is ever removed. The candidate is canonicalized
/// and its parent compared with the canonical cache root, so symlinks,
/// `..` segments and paths outside the cache are no-ops. All errors are
/// ignored — discarding is best-effort cleanup.
pub fn discard_imported(path: &Path) {
    let Some(root) = import_cache_root() else {
        return;
    };
    discard_imported_in(&root, path);
}

/// Cache directory the Java helpers write `gpui-import-<uuid>` into
/// (`Context.getCacheDir()`). Desktop imports keep the original path, so
/// there is nothing to discard there.
fn import_cache_root() -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    {
        gpui_mobile::packages::path_provider::cache_directory().ok()
    }
    #[cfg(not(target_os = "android"))]
    {
        None
    }
}

/// Testable core of [`discard_imported`] with an explicit cache root.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn discard_imported_in(cache_root: &Path, path: &Path) {
    // Accept either the imported file or its `gpui-import-<uuid>` directory.
    let directory = if path.is_dir() {
        path
    } else {
        match path.parent() {
            Some(parent) => parent,
            None => return,
        }
    };
    let Ok(canonical_root) = std::fs::canonicalize(cache_root) else {
        return;
    };
    // Resolves symlinks and `..`: a link inside the cache that points
    // elsewhere is rejected by the parent check below.
    let Ok(canonical_dir) = std::fs::canonicalize(directory) else {
        return;
    };
    if canonical_dir.parent() != Some(canonical_root.as_path()) {
        return;
    }
    let Some(name) = canonical_dir.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    if !name.starts_with("gpui-import-") {
        return;
    }
    let _ = std::fs::remove_dir_all(&canonical_dir);
}

fn spawn_page(request: Option<LoadRequest>) {
    let Some((tab, generation, offset)) = request else {
        return;
    };
    let spawned = std::thread::Builder::new()
        .name(format!("tamuco-media-{}", tab.index()))
        .spawn(move || {
            let result = platform::load_page(tab, offset, PAGE_SIZE);
            with_state(|state| state.apply_load_result(tab, generation, offset, result));
        })
        .is_ok();
    if !spawned {
        with_state(|state| {
            state.apply_load_result(
                tab,
                generation,
                offset,
                LoadResult::Failed("не удалось запустить поток загрузки".to_string()),
            );
        });
    }
}

// ── Thumbnails ──────────────────────────────────────────────────────────────

/// Bumped whenever a thumbnail decode finishes, successfully or not.
static THUMBNAIL_REVISION: AtomicU64 = AtomicU64::new(0);

/// Decodes currently running in the worker pool.
static THUMBNAIL_DECODING: AtomicUsize = AtomicUsize::new(0);

/// Monotonic counter of finished thumbnail decodes.
pub fn thumbnail_revision() -> u64 {
    THUMBNAIL_REVISION.load(Ordering::Relaxed)
}

/// True while at least one thumbnail decode is running.
pub fn thumbnail_decode_active() -> bool {
    THUMBNAIL_DECODING.load(Ordering::Relaxed) > 0
}

fn thumbnail_decode_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::thread::available_parallelism().map_or(THUMBNAIL_DECODE_MIN, |cores| {
            cores
                .get()
                .clamp(THUMBNAIL_DECODE_MIN, THUMBNAIL_DECODE_MAX)
        })
    })
}

#[derive(Default)]
struct Thumbnails {
    images: HashMap<Arc<str>, Arc<Image>>,
    order: VecDeque<Arc<str>>,
    failed: HashSet<Arc<str>>,
    failed_order: VecDeque<Arc<str>>,
    in_flight: HashSet<Arc<str>>,
    /// Images evicted or cleared by the capacity limit, waiting for the UI
    /// thread to release their atlas tiles and decoded buffers.
    evicted: Vec<Arc<Image>>,
}

impl Thumbnails {
    fn get(&mut self, id: &str) -> Option<Arc<Image>> {
        let image = self.images.get(id).map(Arc::clone)?;
        self.touch(id);
        Some(image)
    }

    fn touch(&mut self, id: &str) {
        if self.order.back().is_some_and(|cached| &**cached == id) {
            return;
        }
        let Some(position) = self.order.iter().position(|cached| &**cached == id) else {
            return;
        };
        if let Some(key) = self.order.remove(position) {
            self.order.push_back(key);
        }
    }

    fn insert(&mut self, id: &str, image: Arc<Image>) {
        let key: Arc<str> = Arc::from(id);
        if self.images.insert(Arc::clone(&key), image).is_none() {
            self.order.push_back(key);
        }
        while self.order.len() > THUMBNAIL_CACHE_LIMIT {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(image) = self.images.remove(&oldest) {
                self.push_evicted(image);
            }
        }
    }

    /// Queues an image for [`release_evicted_thumbnails`], dropping the
    /// oldest pending one if the queue is full (nobody is draining it).
    fn push_evicted(&mut self, image: Arc<Image>) {
        while self.evicted.len() >= THUMBNAIL_EVICTED_LIMIT {
            self.evicted.remove(0);
        }
        self.evicted.push(image);
    }

    /// Hands evicted images to the UI thread. An image still cached under
    /// another id is skipped for the same atlas-key reason as `chat_image`.
    fn take_evicted(&mut self) -> Vec<Arc<Image>> {
        std::mem::take(&mut self.evicted)
            .into_iter()
            .filter(|image| !self.images.values().any(|cached| cached.id() == image.id()))
            .collect()
    }

    fn fail(&mut self, id: &str) {
        let key: Arc<str> = Arc::from(id);
        if self.failed.insert(Arc::clone(&key)) {
            self.failed_order.push_back(key);
        }
        while self.failed_order.len() > THUMBNAIL_FAILURE_LIMIT {
            if let Some(oldest) = self.failed_order.pop_front() {
                self.failed.remove(&oldest);
            }
        }
    }

    fn forget(&mut self, id: &str) {
        if let Some(image) = self.images.remove(id) {
            // Hand the image to the eviction queue like `clear` does, so
            // `release_evicted_thumbnails` still drops its GPU atlas entry
            // and asset when this is called outside tests.
            self.push_evicted(image);
        }
        self.order.retain(|cached| &**cached != id);
        self.failed.remove(id);
        self.failed_order.retain(|cached| &**cached != id);
    }

    /// Drops every cached thumbnail; the images go through the eviction queue
    /// so the UI thread still releases their GPU state.
    fn clear(&mut self) {
        let images: Vec<Arc<Image>> = self.images.drain().map(|(_, image)| image).collect();
        for image in images {
            self.push_evicted(image);
        }
        self.order.clear();
        self.failed.clear();
        self.failed_order.clear();
    }

    fn clear_failed(&mut self) {
        self.failed.clear();
        self.failed_order.clear();
    }
}

fn thumbnails() -> &'static Mutex<Thumbnails> {
    static CACHE: OnceLock<Mutex<Thumbnails>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Thumbnails::default()))
}

/// Returns the cached thumbnail for `item`, scheduling a bounded background
/// decode on the first miss.
///
/// Only images and videos have thumbnails; other kinds return `None`
/// immediately. The render thread performs a hash lookup and a short lock;
/// the decode runs on a worker (Java `GpuiMediaLibrary.thumbnail` writes a
/// JPEG into the app cache on Android, the `image` crate downscales the file
/// on desktop, `ffmpeg` extracts the first video frame). Returns `None` until
/// the worker finishes; the idle poll sees [`thumbnail_revision`] move and
/// repaints.
pub fn thumbnail(item: &MediaItem) -> Option<Arc<Image>> {
    if !item.kind.is_visual() {
        return None;
    }
    let mut cache = thumbnails().lock().ok()?;
    if let Some(image) = cache.get(&item.id) {
        return Some(image);
    }
    let key: Arc<str> = Arc::from(item.id.as_str());
    if cache.failed.contains(&key)
        || cache.in_flight.len() >= thumbnail_decode_limit()
        || !cache.in_flight.insert(Arc::clone(&key))
    {
        return None;
    }
    drop(cache);

    let worker_item = item.clone();
    let file_key = thumb_key(&item.id);
    let cleanup = Arc::clone(&key);
    THUMBNAIL_DECODING.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name("tamuco-media-thumb".to_string())
        .spawn(move || {
            // Bumped when the worker leaves, so a panic cannot leave the pool
            // looking busy forever.
            struct Done;
            impl Drop for Done {
                fn drop(&mut self) {
                    THUMBNAIL_DECODING.fetch_sub(1, Ordering::Relaxed);
                    THUMBNAIL_REVISION.fetch_add(1, Ordering::Relaxed);
                }
            }
            let _done = Done;
            let decoded = platform::thumbnail(&worker_item, &file_key);
            if let Ok(mut cache) = thumbnails().lock() {
                cache.in_flight.remove(&*key);
                match decoded {
                    Some(image) => cache.insert(&key, image),
                    None => cache.fail(&key),
                }
            }
        });
    if spawned.is_err() {
        if let Ok(mut cache) = thumbnails().lock() {
            cache.in_flight.remove(&*cleanup);
        }
        THUMBNAIL_DECODING.fetch_sub(1, Ordering::Relaxed);
        THUMBNAIL_REVISION.fetch_add(1, Ordering::Relaxed);
    }
    None
}

/// True while `item` is not cached yet and may still arrive: the decode is
/// queued/running or the caller should retry next frame. Non-visual kinds and
/// ids that already failed report `false`.
pub fn thumbnail_pending(item: &MediaItem) -> bool {
    if !item.kind.is_visual() {
        return false;
    }
    thumbnails().lock().is_ok_and(|cache| {
        !cache.images.contains_key(item.id.as_str()) && !cache.failed.contains(item.id.as_str())
    })
}

/// Drops the cached state of one id (tests and callers that know the file
/// changed). A cached image goes through the eviction queue, so
/// [`release_evicted_thumbnails`] still frees its GPU state.
pub fn clear_thumbnail(id: &str) {
    if let Ok(mut cache) = thumbnails().lock() {
        cache.forget(id);
    }
}

/// Drops every cached thumbnail. Evicted images still need
/// [`release_evicted_thumbnails`] to free their GPU state.
pub fn clear_thumbnails() {
    if let Ok(mut cache) = thumbnails().lock() {
        cache.clear();
    }
}

fn clear_failed_thumbnails() {
    if let Ok(mut cache) = thumbnails().lock() {
        cache.clear_failed();
    }
}

/// Releases the GPU and asset-cache state of thumbnails the LRU evicted or
/// [`clear_thumbnails`] dropped. Call once per frame on the UI thread, next to
/// `thumbnail::release_evicted_chat_images`.
pub fn release_evicted_thumbnails(window: &mut Window, cx: &mut App) {
    let evicted = thumbnails()
        .lock()
        .map(|mut cache| cache.take_evicted())
        .unwrap_or_default();
    for image in evicted {
        if let Some(render) = Arc::clone(&image).get_render_image(window, cx) {
            let _ = window.drop_image(render);
        }
        image.remove_asset(cx);
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("tamuco-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn item(id: &str) -> MediaItem {
        MediaItem {
            id: id.to_string(),
            name: format!("{id}.jpg"),
            size: 10,
            kind: MediaKind::Image,
            duration_ms: None,
            date_ms: Some(1),
            source: MediaSource::ContentUri(format!("content://media/external/images/media/{id}")),
        }
    }

    #[test]
    fn extensions_map_to_kinds_and_tabs() {
        assert_eq!(classify_extension("JPG"), MediaKind::Image);
        assert_eq!(classify_extension("heic"), MediaKind::Image);
        assert_eq!(classify_extension("mp4"), MediaKind::Video);
        assert_eq!(classify_extension("mkv"), MediaKind::Video);
        assert_eq!(classify_extension("flac"), MediaKind::Audio);
        assert_eq!(classify_extension("pdf"), MediaKind::Other);
        assert_eq!(classify_extension(""), MediaKind::Other);

        assert_eq!(MediaKind::Image.tab(), MediaTab::Media);
        assert_eq!(MediaKind::Video.tab(), MediaTab::Media);
        assert_eq!(MediaKind::Audio.tab(), MediaTab::Music);
        assert_eq!(MediaKind::Other.tab(), MediaTab::Files);
        assert!(MediaKind::Video.is_visual());
        assert!(!MediaKind::Audio.is_visual());
        assert!(MediaKind::Audio.is_playable());
    }

    #[test]
    fn android_rows_parse_into_items() {
        let row = "content://media/external/images/media/7\tphoto.jpg\t2048\timage/jpeg\t-1\t1700000000000";
        let parsed = parse_android_row(row).expect("row should parse");
        assert_eq!(parsed.id, "content://media/external/images/media/7");
        assert_eq!(parsed.name, "photo.jpg");
        assert_eq!(parsed.size, 2048);
        assert_eq!(parsed.kind, MediaKind::Image);
        assert_eq!(parsed.duration_ms, None, "images have no duration");
        assert_eq!(parsed.date_ms, Some(1_700_000_000_000));
        assert_eq!(
            parsed.source,
            MediaSource::ContentUri("content://media/external/images/media/7".to_string())
        );

        let video =
            "content://media/external/file/9\tclip.mp4\t4096\tvideo/mp4\t5400\t1700000001000";
        let parsed = parse_android_row(video).expect("video row should parse");
        assert_eq!(parsed.kind, MediaKind::Video);
        assert_eq!(parsed.duration_ms, Some(5400));

        let document = "content://media/external/file/3\treport.pdf\t100\tapplication/pdf\t-1\t-1";
        let parsed = parse_android_row(document).expect("document row should parse");
        assert_eq!(parsed.kind, MediaKind::Other);
        assert_eq!(parsed.date_ms, None);

        // Empty MIME falls back to the extension.
        let audio = "content://media/external/audio/media/5\tsong.m4a\t10\t\t-1\t0";
        assert_eq!(parse_android_row(audio).unwrap().kind, MediaKind::Audio);

        assert!(parse_android_row("").is_none());
        assert!(parse_android_row("\tname").is_none());
    }

    #[test]
    fn permission_state_mapping_distinguishes_requestable_and_denied() {
        assert_eq!(permission_state_from(true, false), PermissionState::Granted);
        assert_eq!(permission_state_from(true, true), PermissionState::Granted);
        assert_eq!(
            permission_state_from(false, false),
            PermissionState::Requestable
        );
        assert_eq!(permission_state_from(false, true), PermissionState::Denied);
    }

    #[test]
    fn keys_are_stable_hex() {
        let first = thumb_key("content://media/external/images/media/7");
        let second = thumb_key("content://media/external/images/media/7");
        assert_eq!(first, second);
        assert_eq!(first.len(), 16);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_ne!(first, thumb_key("content://media/external/images/media/8"));
        assert_ne!(fnv1a64(b"a"), fnv1a64(b"b"));
    }

    #[test]
    fn open_tab_loads_once_and_snapshots_are_cached() {
        let mut state = LibraryState::new();
        let request = state.open_tab(MediaTab::Media).expect("first open loads");
        assert_eq!((request.0, request.2), (MediaTab::Media, 0));
        let generation = request.1;

        // Re-opening while loading does not start a second worker.
        assert!(state.open_tab(MediaTab::Media).is_none());

        let before = state.snapshot(MediaTab::Media);
        assert_eq!(before.status, LibraryStatus::Loading);
        assert!(before.items.is_empty());

        state.apply_load_result(
            MediaTab::Media,
            generation,
            0,
            LoadResult::Page {
                items: vec![item("1"), item("2")],
                has_more: true,
                consumed: 2,
            },
        );
        let after = state.snapshot(MediaTab::Media);
        assert_eq!(after.status, LibraryStatus::Ready);
        assert_eq!(after.items.len(), 2);
        assert!(after.has_more);
        assert!(after.revision > before.revision);
        assert!(Arc::ptr_eq(&after, &state.snapshot(MediaTab::Media)));
        assert!(state.open_tab(MediaTab::Media).is_none());
    }

    #[test]
    fn load_more_pages_android_and_deduplicates() {
        let mut state = LibraryState::new();
        let (_, generation, _) = state.open_tab(MediaTab::Media).unwrap();
        state.apply_load_result(
            MediaTab::Media,
            generation,
            0,
            LoadResult::Page {
                items: vec![item("1"), item("2")],
                has_more: true,
                consumed: 2,
            },
        );
        let more = state.load_more().expect("next page requested");
        assert_eq!((more.0, more.1, more.2), (MediaTab::Media, generation, 2));
        assert!(state.snapshot(MediaTab::Media).loading_more);
        // A second load_more while the page is in flight is ignored.
        assert!(state.load_more().is_none());

        // The overlap of page boundaries (a new file shifted the offsets) is
        // deduplicated, and the offset follows the consumed rows.
        state.apply_load_result(
            MediaTab::Media,
            generation,
            2,
            LoadResult::Page {
                items: vec![item("2"), item("3")],
                has_more: false,
                consumed: 2,
            },
        );
        let snapshot = state.snapshot(MediaTab::Media);
        let ids: Vec<&str> = snapshot
            .items
            .iter()
            .map(|entry| entry.id.as_str())
            .collect();
        assert_eq!(ids, ["1", "2", "3"]);
        assert!(!snapshot.has_more);
        assert!(!snapshot.loading_more);
        assert!(state.load_more().is_none());
    }

    #[test]
    fn desktop_complete_list_is_split_into_pages() {
        let mut state = LibraryState::new();
        assert_eq!(
            state.tabs[MediaTab::Media.index()].permission,
            PermissionState::Granted,
            "desktop never asks for a library permission"
        );
        let (_, generation, _) = state.open_tab(MediaTab::Media).unwrap();
        let items: Vec<MediaItem> = (0..130).map(|index| item(&index.to_string())).collect();
        state.apply_load_result(
            MediaTab::Media,
            generation,
            0,
            LoadResult::CompleteList(items),
        );

        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.items.len(), PAGE_SIZE);
        assert!(snapshot.has_more);
        assert_eq!(snapshot.status, LibraryStatus::Ready);

        assert!(
            state.load_more().is_none(),
            "desktop pages come from the buffer"
        );
        assert_eq!(state.snapshot(MediaTab::Media).items.len(), 2 * PAGE_SIZE);
        assert!(state.snapshot(MediaTab::Media).has_more);

        assert!(state.load_more().is_none());
        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.items.len(), 130);
        assert!(!snapshot.has_more);
        assert!(state.load_more().is_none());
    }

    #[test]
    fn stale_generation_is_ignored_after_refresh() {
        let mut state = LibraryState::new();
        let (_, old_generation, _) = state.open_tab(MediaTab::Media).unwrap();
        let (_, new_generation, _) = state.refresh();
        assert_ne!(old_generation, new_generation);

        state.apply_load_result(
            MediaTab::Media,
            old_generation,
            0,
            LoadResult::Page {
                items: vec![item("stale")],
                has_more: false,
                consumed: 1,
            },
        );
        let snapshot = state.snapshot(MediaTab::Media);
        assert!(snapshot.items.is_empty(), "stale worker result dropped");
        assert_eq!(snapshot.status, LibraryStatus::Loading);

        state.apply_load_result(
            MediaTab::Media,
            new_generation,
            0,
            LoadResult::Page {
                items: vec![item("fresh")],
                has_more: false,
                consumed: 1,
            },
        );
        assert_eq!(state.snapshot(MediaTab::Media).items[0].id, "fresh");
    }

    #[test]
    fn failed_page_keeps_existing_items_and_reports_the_error() {
        let mut state = LibraryState::new();
        let (_, generation, _) = state.open_tab(MediaTab::Music).unwrap();
        state.apply_load_result(
            MediaTab::Music,
            generation,
            0,
            LoadResult::Failed("диск недоступен".to_string()),
        );
        let snapshot = state.snapshot(MediaTab::Music);
        assert_eq!(snapshot.status, LibraryStatus::Failed);
        assert_eq!(snapshot.error.as_deref(), Some("диск недоступен"));

        // Re-opening a failed tab retries instead of caching the failure.
        let retry = state.open_tab(MediaTab::Music).expect("failed tab reloads");
        state.apply_load_result(
            MediaTab::Music,
            retry.1,
            0,
            LoadResult::Page {
                items: vec![item("1")],
                has_more: true,
                consumed: 1,
            },
        );
        let more = state.load_more().expect("second page requested");
        state.apply_load_result(
            MediaTab::Music,
            more.1,
            more.2,
            LoadResult::Failed("таймаут".to_string()),
        );
        let snapshot = state.snapshot(MediaTab::Music);
        assert_eq!(snapshot.status, LibraryStatus::Ready);
        assert_eq!(snapshot.items.len(), 1);
        assert_eq!(snapshot.error.as_deref(), Some("таймаут"));
    }

    #[test]
    fn permission_flow_tracks_requestable_denied_and_reloads_when_granted() {
        let mut state = LibraryState::new();
        let (_, generation, _) = state.open_tab(MediaTab::Media).unwrap();
        state.apply_load_result(MediaTab::Media, generation, 0, LoadResult::NeedsPermission);
        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.status, LibraryStatus::NeedsPermission);
        assert_eq!(snapshot.permission, PermissionState::Requestable);
        assert!(snapshot.items.is_empty());

        assert!(state.begin_permission_request(MediaTab::Media));
        assert!(
            !state.begin_permission_request(MediaTab::Media),
            "a second request while the dialog is open is refused"
        );
        let reload = state.apply_permission_result(MediaTab::Media, false);
        assert!(reload.is_none(), "denied keeps the tab blocked");
        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.permission, PermissionState::Denied);
        assert_eq!(snapshot.status, LibraryStatus::NeedsPermission);
        assert!(state.begin_permission_request(MediaTab::Media));

        let reload = state
            .apply_permission_result(MediaTab::Media, true)
            .expect("grant reloads the current tab");
        assert_eq!((reload.0, reload.2), (MediaTab::Media, 0));
        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.permission, PermissionState::Granted);
        assert_eq!(snapshot.status, LibraryStatus::Loading);

        // Re-opening a tab whose permission is missing re-checks it.
        let (_, generation, _) = state.open_tab(MediaTab::Music).unwrap();
        state.apply_load_result(MediaTab::Music, generation, 0, LoadResult::NeedsPermission);
        assert!(state.open_tab(MediaTab::Music).is_some());
    }

    #[test]
    fn permission_grant_for_a_background_tab_does_not_steal_the_current_tab() {
        let mut state = LibraryState::new();
        let (_, generation, _) = state.open_tab(MediaTab::Media).unwrap();
        state.apply_load_result(MediaTab::Media, generation, 0, LoadResult::NeedsPermission);
        let (_, generation, _) = state.open_tab(MediaTab::Music).unwrap();
        state.apply_load_result(MediaTab::Music, generation, 0, LoadResult::NeedsPermission);

        // Media is no longer current: the grant only updates the state; the
        // next open_tab reloads it.
        assert!(state.begin_permission_request(MediaTab::Media));
        let reload = state.apply_permission_result(MediaTab::Media, true);
        assert!(reload.is_none());
        assert_eq!(
            state.snapshot(MediaTab::Media).permission,
            PermissionState::Granted
        );
        let reload = state
            .open_tab(MediaTab::Media)
            .expect("granted tab loads on next open");
        assert_eq!((reload.0, reload.2), (MediaTab::Media, 0));
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn desktop_scan_classifies_filters_and_skips_hidden_and_junk() {
        let root = temp_root("media-scan");
        let pictures = root.join("Pictures");
        let nested = pictures.join("2024").join("summer");
        let music = root.join("Music");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&music).unwrap();
        std::fs::write(pictures.join("photo.jpg"), [1u8; 4]).unwrap();
        std::fs::write(nested.join("clip.mp4"), [1u8; 8]).unwrap();
        std::fs::write(pictures.join(".hidden.jpg"), [1u8; 4]).unwrap();
        std::fs::write(pictures.join("partial.tmp"), [1u8; 4]).unwrap();
        std::fs::write(pictures.join("empty.png"), []).unwrap();
        std::fs::write(music.join("song.flac"), [1u8; 6]).unwrap();
        std::fs::write(music.join("notes.pdf"), [1u8; 5]).unwrap();
        std::fs::write(root.join("archive.zip"), [1u8; 3]).unwrap();

        let media = desktop::scan_tab_in(&[root.clone()], MediaTab::Media);
        assert_eq!(media.len(), 2, "images and videos only");
        assert!(media.iter().all(|entry| entry.kind.is_visual()));
        assert!(media.iter().any(|entry| entry.name == "photo.jpg"));
        assert!(media.iter().any(|entry| entry.name == "clip.mp4"));
        assert!(media.iter().all(|entry| entry.duration_ms.is_none()));
        assert!(media.iter().all(|entry| entry.date_ms.is_some()));

        let audio = desktop::scan_tab_in(&[root.clone()], MediaTab::Music);
        assert_eq!(audio.len(), 1);
        assert_eq!(audio[0].name, "song.flac");
        assert_eq!(audio[0].kind, MediaKind::Audio);

        let documents = desktop::scan_tab_in(&[root.clone()], MediaTab::Files);
        let names: Vec<&str> = documents.iter().map(|entry| entry.name.as_str()).collect();
        assert!(names.contains(&"notes.pdf"));
        assert!(names.contains(&"archive.zip"));
        assert!(!names.contains(&"partial.tmp"), "download junk is skipped");
        assert!(
            !names.contains(&"empty.png"),
            "empty files cannot be attached"
        );

        // Ids are stable across scans and derived from the path.
        let again = desktop::scan_tab_in(&[root.clone()], MediaTab::Media);
        let first_ids: std::collections::HashSet<&str> =
            media.iter().map(|entry| entry.id.as_str()).collect();
        let second_ids: std::collections::HashSet<&str> =
            again.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(first_ids, second_ids);
        assert!(media.iter().all(|entry| entry.id.len() == 16));

        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn desktop_import_returns_the_original_path() {
        let root = temp_root("media-import");
        let path = root.join("photo.jpg");
        std::fs::write(&path, [1u8; 5]).unwrap();
        let mut entry = item("desktop");
        entry.kind = MediaKind::Image;
        entry.size = 5;
        entry.source = MediaSource::LocalPath(path.clone());
        assert_eq!(entry.local_path(), Some(path.as_path()));
        assert_eq!(import_to_cache(&entry), Ok(path.clone()));

        entry.source = MediaSource::LocalPath(root.join("missing.jpg"));
        assert!(import_to_cache(&entry).is_err(), "missing file reported");

        entry.size = crate::protocol::MAX_FILE_SIZE + 1;
        entry.source = MediaSource::LocalPath(path.clone());
        assert!(
            import_to_cache(&entry).is_err(),
            "oversized entry rejected before reading"
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn desktop_thumbnail_is_decoded_on_a_worker_and_reported_by_revision() {
        let root = temp_root("media-thumb");
        let path = root.join("picture.png");
        image::RgbaImage::from_pixel(800, 400, image::Rgba([20, 40, 60, 255]))
            .save(&path)
            .unwrap();
        let id = format!("test-media-{}", Uuid::new_v4());
        let entry = MediaItem {
            id: id.clone(),
            name: "picture.png".to_string(),
            size: 1,
            kind: MediaKind::Image,
            duration_ms: None,
            date_ms: None,
            source: MediaSource::LocalPath(path),
        };

        assert!(thumbnail(&entry).is_none(), "first call schedules a decode");
        assert!(thumbnail_pending(&entry));

        let revision = thumbnail_revision();
        let mut decoded = None;
        for _ in 0..500 {
            if let Some(image) = thumbnail(&entry) {
                decoded = Some(image);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let image = decoded.expect("thumbnail should be generated");
        assert!(thumbnail_revision() > revision);
        assert!(
            image.bytes.starts_with(&[0xff, 0xd8, 0xff]),
            "downscaled thumbnails are JPEG encoded"
        );
        let decoded = image::load_from_memory(&image.bytes).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (256, 128));
        assert!(!thumbnail_pending(&entry));
        assert!(thumbnail(&entry).is_some(), "ready image comes from cache");

        // Non-visual entries never schedule a decode.
        let mut audio = entry.clone();
        audio.kind = MediaKind::Audio;
        assert!(thumbnail(&audio).is_none());
        assert!(!thumbnail_pending(&audio));

        clear_thumbnail(&id);
        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn decode_pool_stays_within_bounds() {
        let limit = thumbnail_decode_limit();
        assert!((THUMBNAIL_DECODE_MIN..=THUMBNAIL_DECODE_MAX).contains(&limit));
        assert_eq!(limit, thumbnail_decode_limit());
    }

    #[test]
    fn discard_imported_removes_only_cache_import_directories() {
        let root = temp_root("media-discard");
        let cache = root.join("cache");
        std::fs::create_dir_all(&cache).unwrap();

        // A real import directory goes away whether the file or the directory
        // path is passed.
        let first = cache.join("gpui-import-1111");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::write(first.join("photo.jpg"), [1u8; 4]).unwrap();
        discard_imported_in(&cache, &first.join("photo.jpg"));
        assert!(
            !first.exists(),
            "import directory removed via its file path"
        );

        let second = cache.join("gpui-import-2222");
        std::fs::create_dir_all(&second).unwrap();
        discard_imported_in(&cache, &second);
        assert!(
            !second.exists(),
            "import directory removed via its directory path"
        );

        // Everything else is left alone.
        let other = cache.join("media-thumbs");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("abc.jpg"), [1u8; 4]).unwrap();
        discard_imported_in(&cache, &other.join("abc.jpg"));
        assert!(other.exists(), "non-import cache directories are kept");

        let outside = root.join("gpui-import-outside");
        std::fs::create_dir_all(&outside).unwrap();
        discard_imported_in(&cache, &outside.join("photo.jpg"));
        assert!(outside.exists(), "directories outside the cache are kept");

        let traversal_root = cache.join("gpui-import-3333");
        std::fs::create_dir_all(&traversal_root).unwrap();
        let traversal = traversal_root.join("..").join("media-thumbs");
        discard_imported_in(&cache, &traversal);
        assert!(other.exists(), "traversal resolves to a kept directory");

        let direct = cache.join("gpui-import-file-not-a-dir.txt");
        std::fs::write(&direct, [1u8; 4]).unwrap();
        discard_imported_in(&cache, &direct);
        assert!(direct.exists(), "files directly in the cache are kept");

        discard_imported_in(&cache, &cache.join("gpui-import-missing").join("photo.jpg"));
        assert!(cache.is_dir(), "missing import is a no-op");

        #[cfg(not(target_os = "android"))]
        {
            // Desktop imports keep the original path, so the public helper
            // never deletes anything.
            let original = root.join("gpui-import-original");
            std::fs::create_dir_all(&original).unwrap();
            discard_imported(&original);
            assert!(original.exists(), "desktop discard is a no-op");
        }

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn abort_permission_request_clears_the_requesting_guard() {
        let mut state = LibraryState::new();
        assert!(state.begin_permission_request(MediaTab::Media));
        assert!(
            !state.begin_permission_request(MediaTab::Media),
            "overlapping request is rejected"
        );
        state.abort_permission_request(MediaTab::Media);
        let data = &state.tabs[MediaTab::Media.index()];
        assert!(!data.requesting, "guard cleared on abort");
        assert_eq!(data.permission, PermissionState::Denied);
        assert!(
            state.begin_permission_request(MediaTab::Media),
            "request button is usable again"
        );
        // The abort is a no-op when no request is pending.
        let mut fresh = LibraryState::new();
        fresh.abort_permission_request(MediaTab::Music);
        assert!(!fresh.tabs[MediaTab::Music.index()].requesting);
        assert!(!fresh.tabs[MediaTab::Music.index()].requested);
    }

    #[test]
    fn security_revocation_maps_to_needs_permission_not_ready() {
        let mut state = LibraryState::new();
        let (_, generation, _) = state.open_tab(MediaTab::Media).unwrap();

        // First load without a grant: the prompt stays reachable.
        state.apply_load_result(MediaTab::Media, generation, 0, LoadResult::NeedsPermission);
        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.status, LibraryStatus::NeedsPermission);
        assert_eq!(snapshot.permission, PermissionState::Requestable);

        // A genuinely empty library with a grant is Ready/Granted.
        let (_, generation, _) = state.refresh();
        state.apply_load_result(
            MediaTab::Media,
            generation,
            0,
            LoadResult::Page {
                items: Vec::new(),
                has_more: false,
                consumed: 0,
            },
        );
        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.status, LibraryStatus::Ready);
        assert_eq!(snapshot.permission, PermissionState::Granted);
        assert!(snapshot.items.is_empty());

        // The grant is revoked between the check and the query: the page is
        // reported as NeedsPermission, never as an empty Ready/Granted list.
        let (_, generation, _) = state.refresh();
        state.apply_load_result(MediaTab::Media, generation, 0, LoadResult::NeedsPermission);
        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.status, LibraryStatus::NeedsPermission);
        assert_eq!(snapshot.permission, PermissionState::Requestable);
        assert!(snapshot.items.is_empty());

        // A failed query (Java `queryTab` returned null) never upgrades the
        // permission to Granted.
        let (_, generation, _) = state.refresh();
        state.apply_load_result(
            MediaTab::Media,
            generation,
            0,
            LoadResult::Failed("MediaStore query failed".to_string()),
        );
        let snapshot = state.snapshot(MediaTab::Media);
        assert_eq!(snapshot.status, LibraryStatus::Failed);
        assert_ne!(snapshot.permission, PermissionState::Granted);
        assert_eq!(snapshot.error.as_deref(), Some("MediaStore query failed"));
    }

    #[test]
    fn forgetting_a_thumbnail_hands_it_to_the_eviction_queue() {
        let mut cache = Thumbnails::default();
        let image = Arc::new(Image::from_bytes(
            gpui::ImageFormat::Jpeg,
            vec![0xff, 0xd8, 0xff],
        ));
        cache.insert("forget-me", Arc::clone(&image));
        assert!(cache.get("forget-me").is_some());
        cache.forget("forget-me");
        assert!(cache.get("forget-me").is_none());
        assert!(cache.order.is_empty(), "forgotten key leaves the LRU order");
        let evicted = cache.take_evicted();
        assert_eq!(
            evicted.len(),
            1,
            "forgotten image goes to the eviction queue"
        );
        assert!(cache.take_evicted().is_empty(), "queue is drained once");
    }

    #[test]
    fn eviction_queue_is_bounded() {
        let mut cache = Thumbnails::default();
        for index in 0..(THUMBNAIL_EVICTED_LIMIT + 10) {
            let image = Arc::new(Image::from_bytes(
                gpui::ImageFormat::Jpeg,
                vec![0xff, 0xd8, index as u8],
            ));
            let id = format!("evict-{index}");
            cache.insert(&id, image);
            cache.forget(&id);
        }
        assert!(cache.order.is_empty());
        assert!(
            cache.evicted.len() <= THUMBNAIL_EVICTED_LIMIT,
            "eviction queue never grows past its cap"
        );
        assert_eq!(cache.evicted.len(), THUMBNAIL_EVICTED_LIMIT);
    }

    #[test]
    fn imported_file_validation_checks_size_and_kind() {
        let root = temp_root("media-validate");
        let file = root.join("file.bin");
        std::fs::write(&file, [1u8; 4]).unwrap();
        assert!(validate_imported(&file, 4).is_ok());
        assert!(
            validate_imported(&file, 3).is_err(),
            "over the limit rejected"
        );
        assert!(validate_imported(&root.join("missing"), 4).is_err());
        assert!(validate_imported(&root, 4).is_err(), "directories rejected");
        let empty = root.join("empty.bin");
        std::fs::write(&empty, []).unwrap();
        assert!(validate_imported(&empty, 4).is_err(), "empty file rejected");
        let _ = std::fs::remove_dir_all(root);
    }
}
