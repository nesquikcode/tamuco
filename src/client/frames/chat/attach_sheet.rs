//! Attachment bottom sheet: the device media picker opened by the chat
//! composer's attach button.
//!
//! The sheet is a real docked panel, not a centered modal: it slides up from
//! the bottom edge over a dimmed scrim, takes [`SHEET_HEIGHT_RATIO`] of the
//! available content height, keeps its top corners rounded and leaves its
//! bottom edge flush with the screen bottom (the panel overhangs the root by
//! [`SHEET_OVERHANG`] pixels and is clipped by the root wrapper, so rounding can
//! never leave a gap). On the mobile shell it spans the full width; on desktop
//! it is centered between [`DESKTOP_SIDE_MARGIN`] margins and capped at
//! [`DESKTOP_MAX_WIDTH`].
//!
//! Structure, top to bottom:
//! 1. a flexible scrollable grid of device files (square tiles, selection
//!    number overlay, size/duration badge, loading/permission/error/empty
//!    states, manual "Показать ещё" fallback plus auto-load at scroll end),
//! 2. the file-type tab bar («Медиа», «Музыка», «Файлы») with the «Обзор…»
//!    system picker button,
//! 3. the caption field and the Send button (a separate input from the hidden
//!    composer).
//!
//! Backend work lives in [`crate::client::media_library`]: this module only
//! reads snapshots on the render thread, asks for thumbnails (bounded decode
//! pool in the backend) and hands selection, tab and gesture results back to
//! `MainView`. The sheet is mounted at the root above the chat and composer,
//! like the chat-info panel and the media viewer; only its `top` offset and the
//! scrim alpha animate, the panel height never changes so the grid is not
//! re-laid out on animation frames.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, ClickEvent, Context, DispatchPhase, Div, ElementId, IntoElement, MouseButton,
    ObjectFit, ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, SharedString, Stateful,
    WeakEntity, Window, canvas, div, img, prelude::*, px,
};

use crate::client::animation::{AnimationSpec, Easing};
use crate::client::audio;
use crate::client::display::format_size;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag, field_long_press,
};
use crate::client::layout::Layout;
use crate::client::media_library::{
    self, LibrarySnapshot, LibraryStatus, MediaItem, MediaKind, MediaSource, MediaTab,
    PermissionState,
};
use crate::client::theme::{Theme, fade, readable_on};
use crate::client::thumbnail;
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{
    Button, ButtonSize, ButtonVariant, IconButton, KitStyle, SegmentedControl, Spinner,
    change_handler,
};
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::{ContentTypes, TextField};
use crate::protocol::{MAX_FILE_SIZE, MAX_MESSAGE_ATTACHMENTS};

use super::PendingAttachment;

/// Share of the available content height (`content_height`, which already
/// excludes the software keyboard) the docked sheet takes.
pub(crate) const SHEET_HEIGHT_RATIO: f32 = 0.55;
/// Side margins of the sheet on the desktop shell.
const DESKTOP_SIDE_MARGIN: f32 = 24.0;
/// Widest the sheet grows on a wide desktop window.
const DESKTOP_MAX_WIDTH: f32 = 720.0;
/// Extra pixels the panel extends below the window bottom so rounding can
/// never leave a one-pixel gap above the screen edge.
const SHEET_OVERHANG: f32 = 2.0;
/// Edge length of one square grid tile.
const TILE: f32 = 104.0;
/// Gap between grid tiles.
const TILE_GAP: f32 = 6.0;
/// Distance from the bottom of the scroll range at which the next page is
/// requested automatically.
const AUTO_LOAD_MARGIN: f32 = 96.0;
/// Caption length limit (characters), matching typical messenger captions.
pub(crate) const CAPTION_LIMIT: usize = 1024;
/// Digits painted in the selection overlay; the selection is capped at
/// [`MAX_MESSAGE_ATTACHMENTS`].
const SELECTION_NUMBERS: [&str; MAX_MESSAGE_ATTACHMENTS] = ["1", "2", "3", "4", "5", "6", "7", "8"];
/// `"N / 8"` labels for the selected counter next to the Send button.
const SELECTION_COUNTS: [&str; MAX_MESSAGE_ATTACHMENTS + 1] = [
    "0 / 8", "1 / 8", "2 / 8", "3 / 8", "4 / 8", "5 / 8", "6 / 8", "7 / 8", "8 / 8",
];

/// Slide-up animation of the sheet (the backdrop fades with the same progress).
pub(crate) const SHEET_OPEN: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(220), Easing::EaseOutCubic);
/// Slide-down animation when the sheet closes.
pub(crate) const SHEET_CLOSE: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(190), Easing::EaseInOutCubic);
/// Spec of the release settle after a drag (ease-out so the release never
/// starts with a dead frame).
pub(crate) const SHEET_SETTLE: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(200), Easing::EaseOutCubic);

/// Finger travel before a downward pan on the sheet starts dragging it.
const SWIPE_SLOP: f32 = 8.0;
/// A pan drags the sheet once its vertical travel dominates the horizontal one.
const SWIPE_AXIS_RATIO: f32 = 1.0;
/// How far the release motion is projected into the future, in seconds.
const FLING_SECONDS: f32 = 0.2;
/// Vertical release speed (pixels per second) above which the pan counts as a
/// downward flick and settles in the flick's direction.
const FLING_VELOCITY: f32 = 700.0;
/// Projected progress at or above which a released sheet settles open.
const FLING_SETTLE: f32 = 0.5;
/// Release velocity only considers samples younger than this, so a pause
/// before lifting the finger kills the fling.
const VELOCITY_WINDOW: Duration = Duration::from_millis(100);
/// Number of recent pan samples kept to estimate release velocity.
const VELOCITY_SAMPLES: usize = 4;

/// Upper bound of the per-tile label cache; a long scroll through a big folder
/// clears it instead of growing without bound.
const LABEL_CACHE_CAPACITY: usize = 512;

// ── Geometry (pure) ─────────────────────────────────────────────────────────

/// Docked height of the sheet for the available content height.
pub(crate) fn sheet_height(content_height: f32) -> f32 {
    let content_height = content_height.max(0.0);
    (content_height * SHEET_HEIGHT_RATIO).min(content_height)
}

/// Width of the sheet: full width on the mobile shell, centered and capped
/// between desktop margins otherwise.
pub(crate) fn sheet_width(viewport_width: f32, mobile: bool) -> f32 {
    let viewport_width = viewport_width.max(0.0);
    if mobile {
        viewport_width
    } else {
        ((viewport_width - 2.0 * DESKTOP_SIDE_MARGIN).max(0.0)).min(DESKTOP_MAX_WIDTH)
    }
}

/// Left edge of the sheet in root coordinates.
pub(crate) fn sheet_left(viewport_width: f32, mobile: bool) -> f32 {
    if mobile {
        0.0
    } else {
        ((viewport_width - sheet_width(viewport_width, mobile)) * 0.5).max(0.0)
    }
}

/// Top edge of the sheet in root coordinates for `progress` (`0` = fully
/// hidden below the bottom edge, `1` = docked). The sheet height stays
/// constant; only this offset moves.
pub(crate) fn sheet_top(content_height: f32, progress: f32) -> f32 {
    let height = sheet_height(content_height);
    content_height - height + (1.0 - progress.clamp(0.0, 1.0)) * height
}

// ── Swipe-to-close math (pure) ──────────────────────────────────────────────

/// Whether a downward pan that has travelled `(dx, dy)` should drag the sheet.
/// Only a predominantly vertical downward pan claims the touch: upward pans and
/// horizontal pans keep scrolling/clicking inside the grid.
pub(crate) fn sheet_swipe_claim(dx: f32, dy: f32) -> bool {
    if !dx.is_finite() || !dy.is_finite() || dy < SWIPE_SLOP {
        return false;
    }
    dy > dx.abs() * SWIPE_AXIS_RATIO
}

/// Sheet progress after `finger_travel` pixels (positive = downward) past the
/// claim point. The result stays inside `0..=1`.
pub(crate) fn sheet_swipe_progress(from: f32, finger_travel: f32, height: f32) -> f32 {
    let from = from.clamp(0.0, 1.0);
    if height <= 0.0 {
        return from;
    }
    (from - finger_travel / height).clamp(0.0, 1.0)
}

/// Progress projected forward from a release at `velocity` pixels per second
/// (positive = downward), so a fast flick counts as if the finger kept going.
pub(crate) fn sheet_swipe_projection(progress: f32, velocity: f32, height: f32) -> f32 {
    if height <= 0.0 {
        return progress;
    }
    progress - velocity * FLING_SECONDS / height
}

/// Vertical finger velocity (pixels per second, positive = downward) over the
/// recent samples. Samples older than `window` are ignored, so a pause before
/// lifting the finger yields `0` and kills the fling.
pub(crate) fn sheet_swipe_velocity(
    samples: &[(Instant, f32)],
    now: Instant,
    window: Duration,
) -> f32 {
    let mut oldest: Option<(Instant, f32)> = None;
    let mut newest: Option<(Instant, f32)> = None;
    for &(at, travel) in samples {
        if now.checked_duration_since(at).unwrap_or_default() > window {
            continue;
        }
        if oldest.map_or(true, |(seen, _)| at < seen) {
            oldest = Some((at, travel));
        }
        if newest.map_or(true, |(seen, _)| at > seen) {
            newest = Some((at, travel));
        }
    }
    let (Some((first_at, first_y)), Some((last_at, last_y))) = (oldest, newest) else {
        return 0.0;
    };
    let elapsed = last_at
        .checked_duration_since(first_at)
        .unwrap_or_default()
        .as_secs_f32();
    if elapsed <= f32::EPSILON {
        return 0.0;
    }
    (last_y - first_y) / elapsed
}

/// Where a released sheet settles: a fast downward flick closes (an upward
/// flick keeps it open), otherwise the projected progress decides.
pub(crate) fn sheet_swipe_settles_open(progress: f32, velocity: f32, height: f32) -> bool {
    let progress = progress.clamp(0.0, 1.0);
    if velocity.abs() >= FLING_VELOCITY {
        return velocity < 0.0;
    }
    sheet_swipe_projection(progress, velocity, height) >= FLING_SETTLE
}

/// A touch pan over the sheet that is dragging it down to close.
///
/// Touch pans are followed through the axis-locked [`ScrollEvent`] stream they
/// produce (like the settings drawer swipe), not through [`gpui::TouchDragEvent`]:
/// this GPUI version offers the touch drag only at the contact's first sample,
/// and claiming it there would turn every tap and grid scroll into a drag.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SheetDrag {
    /// Whether a pan is being tracked (including inside the slop).
    active: bool,
    travel_x: f32,
    travel_y: f32,
    /// Sheet progress when the pan started, in `0..=1`.
    from: f32,
    /// Finger travel at the moment the sheet started following. `None` while
    /// the pan is inside the slop or was rejected by the axis test.
    claimed_at: Option<f32>,
    /// Recent `(time, travel_y)` samples for release velocity.
    samples: [Option<(Instant, f32)>; VELOCITY_SAMPLES],
    sample_next: usize,
}

impl SheetDrag {
    /// Starts tracking a pan that began with the sheet at `from`.
    pub(crate) fn start(from: f32, dx: f32, dy: f32, now: Instant) -> Self {
        let mut drag = Self {
            active: true,
            travel_x: dx,
            travel_y: dy,
            from: from.clamp(0.0, 1.0),
            claimed_at: None,
            samples: [None; VELOCITY_SAMPLES],
            sample_next: 0,
        };
        drag.record_sample(now);
        drag
    }

    /// True while the pan is being tracked (even before the slop is cleared).
    pub(crate) fn is_active(&self) -> bool {
        self.active
    }

    /// True while the finger is actually moving the sheet. The render loop
    /// uses this to keep painting while the drag runs.
    pub(crate) fn is_dragging(&self) -> bool {
        self.claimed_at.is_some()
    }

    pub(crate) fn travel_x(&self) -> f32 {
        self.travel_x
    }

    pub(crate) fn travel_y(&self) -> f32 {
        self.travel_y
    }

    /// Sheet progress when the pan started.
    pub(crate) fn from(&self) -> f32 {
        self.from
    }

    pub(crate) fn claimed_at(&self) -> Option<f32> {
        self.claimed_at
    }

    /// Marks the sheet as following the finger from the current travel on.
    pub(crate) fn claim(&mut self) {
        self.claimed_at = Some(self.travel_y);
    }

    /// Adds one pan step and records it for the release velocity.
    pub(crate) fn follow(&mut self, dx: f32, dy: f32, now: Instant) {
        self.travel_x += dx;
        self.travel_y += dy;
        self.record_sample(now);
    }

    /// Release velocity in pixels per second (positive = downward).
    pub(crate) fn velocity(&self, now: Instant) -> f32 {
        let samples: Vec<(Instant, f32)> = self.samples.iter().flatten().copied().collect();
        sheet_swipe_velocity(&samples, now, VELOCITY_WINDOW)
    }

    fn record_sample(&mut self, now: Instant) {
        self.samples[self.sample_next] = Some((now, self.travel_y));
        self.sample_next = (self.sample_next + 1) % VELOCITY_SAMPLES;
    }
}

/// Rectangle of the docked sheet in window pixels; touch pans that start
/// inside it may drag the sheet down to close it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SheetRect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl SheetRect {
    fn contains(self, x: f32, y: f32) -> bool {
        x >= self.left
            && x <= self.left + self.width
            && y >= self.top
            && y <= self.top + self.height
    }
}

/// Registers the window listener that turns a downward touch pan over the
/// sheet into a drag-to-close gesture. Registered from a canvas child of the
/// panel, so the listener only exists while the sheet is mounted. `rect` is
/// the at-rest sheet rectangle: the scroll event position is where the pan
/// started, so the moving panel never leaves the hit area mid-gesture.
pub(crate) fn register_attach_sheet_gesture(
    window: &mut Window,
    view: &WeakEntity<MainView>,
    rect: SheetRect,
) {
    let view = view.clone();
    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
        // Capture runs before the grid's own bubble handler, so a claimed pan
        // can stop the tiles from scrolling.
        if phase != DispatchPhase::Capture || event.source != ScrollSource::Touch {
            return;
        }
        let (dx, dy) = match event.delta {
            ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
            // Touch pans are always pixel deltas; lines come from wheels.
            ScrollDelta::Lines(_) => return,
        };
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        if !rect.contains(x, y) {
            return;
        }
        let _ = view.update(cx, |view, cx| {
            view.handle_attach_sheet_pan(event.touch_phase, dx, dy, rect.height, window, cx);
        });
    });
}

// ── Selection (pure) ────────────────────────────────────────────────────────

/// One selected entry of the sheet: a device-library item or an external path
/// picked through «Обзор…».
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SheetSelection {
    Library(MediaItem),
    External(PathBuf),
}

impl SheetSelection {
    fn same_entry(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Library(left), Self::Library(right)) => left.id == right.id,
            (Self::External(left), Self::External(right)) => left == right,
            // A device-library entry and a file picked through «Обзор…» can be
            // the same file (the desktop library lists real paths). Compare
            // normalized paths so the file cannot be attached twice; a
            // `content://` library entry has no filesystem path to compare and
            // stays distinct from every external path.
            (Self::Library(item), Self::External(path))
            | (Self::External(path), Self::Library(item)) => match &item.source {
                MediaSource::LocalPath(local) => comparable_path(local) == comparable_path(path),
                MediaSource::ContentUri(_) => false,
            },
        }
    }
}

/// Normalized form of `path` for comparing a library file with an external
/// «Обзор…» pick: canonicalized when the file exists (resolves symlinks and
/// Windows path case), lexically cleaned up otherwise. Only runs on selection
/// toggles, never on the render path.
fn comparable_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| lexical_path(path))
}

/// Removes `.` segments and folds `..` without touching the filesystem.
fn lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                // Keep a leading `..` (relative path that cannot be folded).
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Outcome of tapping one grid tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToggleOutcome {
    Selected,
    Removed,
    LimitReached,
}

/// Toggles `entry` in the selection, keeping the selection order (the numbers
/// painted on the tiles and the send order). The total is capped at
/// [`MAX_MESSAGE_ATTACHMENTS`].
pub(crate) fn toggle_selection(
    selection: &mut Vec<SheetSelection>,
    entry: SheetSelection,
) -> ToggleOutcome {
    if let Some(index) = selection
        .iter()
        .position(|selected| selected.same_entry(&entry))
    {
        selection.remove(index);
        return ToggleOutcome::Removed;
    }
    if selection.len() >= MAX_MESSAGE_ATTACHMENTS {
        return ToggleOutcome::LimitReached;
    }
    selection.push(entry);
    ToggleOutcome::Selected
}

/// Adds paths returned by the system picker to the selection. Returns `true`
/// when at least one path was skipped because the selection was full; paths
/// that are already selected are ignored.
pub(crate) fn add_external_paths(
    selection: &mut Vec<SheetSelection>,
    paths: impl IntoIterator<Item = PathBuf>,
) -> bool {
    let mut limited = false;
    for path in paths {
        let entry = SheetSelection::External(path);
        if selection.iter().any(|selected| selected.same_entry(&entry)) {
            continue;
        }
        if selection.len() >= MAX_MESSAGE_ATTACHMENTS {
            limited = true;
            break;
        }
        selection.push(entry);
    }
    limited
}

/// Position of `item` in the selection, used for the number overlay on the
/// tile (`0`-based; the badge shows `index + 1`).
fn selection_index(selection: &[SheetSelection], item: &MediaItem) -> Option<usize> {
    selection.iter().position(|entry| match entry {
        SheetSelection::Library(selected) => selected.id == item.id,
        SheetSelection::External(_) => false,
    })
}

/// Whether the send action is enabled: at least one selected entry, no import
/// in flight and a live chat/server session.
pub(crate) fn send_enabled(selected: usize, importing: bool, session_ready: bool) -> bool {
    selected > 0 && !importing && session_ready
}

/// Russian label of a sheet tab.
pub(crate) fn tab_label(tab: MediaTab) -> &'static str {
    match tab {
        MediaTab::Media => "Медиа",
        MediaTab::Music => "Музыка",
        MediaTab::Files => "Файлы",
    }
}

/// Title and hint of the permission prompt (`requestable` or `denied`) for a
/// tab, as `(title, hint)`.
///
/// The Android helper requests a different runtime permission per tab
/// (`GpuiMediaLibrary.permissionsForTab`): photo/video on the Media tab, audio
/// on the Music tab, storage read only on Android 12 and older for the Files
/// tab (Android 13+ needs no runtime permission for documents). The copy names
/// only the tab's own files, so it never claims access the system dialog does
/// not ask for.
pub(crate) fn permission_text(
    tab: MediaTab,
    permission: PermissionState,
) -> (&'static str, &'static str) {
    match (tab, permission == PermissionState::Denied) {
        (MediaTab::Media, false) => (
            "Нужен доступ к фото и видео",
            "Разрешите доступ к фото и видео на устройстве.",
        ),
        (MediaTab::Media, true) => (
            "Доступ к фото и видео запрещён",
            "Разрешите доступ к фото и видео в настройках приложения.",
        ),
        (MediaTab::Music, false) => (
            "Нужен доступ к аудио",
            "Разрешите доступ к аудиофайлам на устройстве.",
        ),
        (MediaTab::Music, true) => (
            "Доступ к аудио запрещён",
            "Разрешите доступ к аудиофайлам в настройках приложения.",
        ),
        (MediaTab::Files, false) => (
            "Нужен доступ к файлам",
            "Разрешите доступ к файлам на устройстве.",
        ),
        (MediaTab::Files, true) => (
            "Доступ к файлам запрещён",
            "Разрешите доступ к файлам в настройках приложения.",
        ),
    }
}

// ── Draft state ─────────────────────────────────────────────────────────────

/// State of the open attachment sheet. Lives on `MainView`; the selection and
/// caption survive tab switches and page reloads, and are dropped when the
/// sheet closes.
pub(crate) struct AttachSheetDraft {
    pub tab: MediaTab,
    pub selection: Vec<SheetSelection>,
    pub caption: String,
    pub caption_cursor: TextCursor,
    pub caption_focused: bool,
    pub grid_scroll: ScrollHandle,
    pub error: Option<String>,
    /// True while the background import worker prepares the selected files.
    pub importing: bool,
    /// Serial of the sheet instance; background import results carry it and
    /// are dropped when the sheet was closed or reopened meanwhile.
    pub generation: u64,
}

impl AttachSheetDraft {
    pub(crate) fn new(generation: u64) -> Self {
        Self {
            tab: MediaTab::Media,
            selection: Vec::new(),
            caption: String::new(),
            caption_cursor: TextCursor::default(),
            caption_focused: false,
            grid_scroll: ScrollHandle::new(),
            error: None,
            importing: false,
            generation,
        }
    }
}

// ── Import worker ───────────────────────────────────────────────────────────

/// Result of [`import_selection`]: the composer attachments plus the cache
/// copies the batch made. The copies must be discarded (`discard_unused_imports`)
/// whenever the attachments never reach the composer or the upload queue.
pub(crate) struct ImportedSelection {
    pub attachments: Vec<PendingAttachment>,
    /// Paths returned by `media_library::import_to_cache` in this batch. On
    /// desktop that call returns the original path, which `discard_imported`
    /// ignores (only `cache/gpui-import-*` copies are ever removed).
    pub imported: Vec<PathBuf>,
}

/// Deletes cache copies made by [`import_selection`] that are not listed in
/// `keep`. External «Обзор…» files are never removed: only paths returned by
/// `import_to_cache` are in the `imported` list, and
/// `media_library::discard_imported` itself refuses paths outside the import
/// cache.
pub(crate) fn discard_unused_imports(imported: &[PathBuf], keep: &[PathBuf]) {
    for path in imported {
        if !keep.contains(path) {
            media_library::discard_imported(path);
        }
    }
}

/// Fails the batch and deletes the cache copies made so far.
fn fail_import(imported: &[PathBuf], message: String) -> Result<ImportedSelection, String> {
    discard_unused_imports(imported, &[]);
    Err(message)
}

/// Imports the selected entries and builds the composer attachments. Blocking:
/// call from `Context::background_spawn`, never from the render thread. Library
/// entries are copied into the app cache first (`media_library::import_to_cache`
/// — the original path on desktop, a content URI copy on Android); external
/// paths from «Обзор…» are used in place. The whole batch fails on the first
/// error so a half-prepared selection never reaches the composer; the cache
/// copies of the already processed entries are removed before returning.
pub(crate) fn import_selection(
    selection: Vec<SheetSelection>,
) -> Result<ImportedSelection, String> {
    let mut attachments = Vec::with_capacity(selection.len());
    let mut imported = Vec::new();
    for entry in selection {
        let path = match entry {
            SheetSelection::Library(item) => match media_library::import_to_cache(&item) {
                Ok(path) => {
                    imported.push(path.clone());
                    path
                }
                Err(message) => return fail_import(&imported, message),
            },
            SheetSelection::External(path) => path,
        };
        let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if size > MAX_FILE_SIZE {
            return fail_import(&imported, format!("файл больше {} МБ", MAX_FILE_SIZE >> 20));
        }
        if size == 0 {
            return fail_import(&imported, "файл пуст".to_string());
        }
        match super::pending_attachment(&path) {
            Ok(attachment) => attachments.push(attachment),
            Err(message) => return fail_import(&imported, message),
        }
    }
    Ok(ImportedSelection {
        attachments,
        imported,
    })
}

// ── Caption merge (pure) ────────────────────────────────────────────────────

/// Byte budget of the composed message, matching the composer's
/// `TextLimit::bytes(MAX_CHATMESSAGE_SIZE)`.
pub(crate) const MESSAGE_BYTE_LIMIT: usize = crate::protocol::MAX_CHATMESSAGE_SIZE;

/// Outcome of appending the sheet caption to the composer draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CaptionMerge {
    /// Draft text after appending the caption. `truncated` reports that the
    /// caption had to be cut to fit [`MESSAGE_BYTE_LIMIT`].
    Merged { text: String, truncated: bool },
    /// The existing draft leaves no room for the separator newline plus one
    /// caption character; the sheet rejects the send and stays open.
    Rejected,
}

/// Longest prefix of `text` that fits in `max_bytes` without splitting a UTF-8
/// character. The flag reports whether anything was cut.
pub(crate) fn truncate_utf8(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    (&text[..cut], true)
}

/// Merges `caption` into the composer draft within the single-message byte
/// limit.
///
/// An empty draft takes the caption as is. A non-empty draft keeps its existing
/// bytes — and therefore the byte offsets of its formatting spans — and gets
/// `'\n'` plus the caption appended. When the caption does not fit it is cut
/// at a UTF-8 character boundary; when not even the newline plus one character
/// fits, the merge is [`CaptionMerge::Rejected`] and the caller keeps the sheet
/// open instead of silently dropping the caption.
pub(crate) fn merge_caption(draft: &str, caption: &str) -> CaptionMerge {
    if caption.is_empty() {
        return CaptionMerge::Merged {
            text: draft.to_string(),
            truncated: false,
        };
    }
    if draft.is_empty() {
        let (cut, truncated) = truncate_utf8(caption, MESSAGE_BYTE_LIMIT);
        return CaptionMerge::Merged {
            text: cut.to_string(),
            truncated,
        };
    }
    if draft.len() >= MESSAGE_BYTE_LIMIT {
        return CaptionMerge::Rejected;
    }
    // One byte for the separator newline, the rest for the caption.
    let available = MESSAGE_BYTE_LIMIT - draft.len() - 1;
    let (cut, truncated) = truncate_utf8(caption, available);
    if cut.is_empty() {
        return CaptionMerge::Rejected;
    }
    let mut text = String::with_capacity(draft.len() + 1 + cut.len());
    text.push_str(draft);
    text.push('\n');
    text.push_str(cut);
    CaptionMerge::Merged { text, truncated }
}

// ── Per-tile label memoization ──────────────────────────────────────────────

/// Memoized strings of one grid tile. The names are stable per library item
/// id, so the hot render path does not format sizes, durations or element ids
/// on every frame.
#[derive(Clone)]
struct TileLabels {
    id: String,
    size: u64,
    duration: Option<u64>,
    kind: MediaKind,
    /// Source file name the extension label was derived from; part of the
    /// cache key check because the label follows the name, not the id.
    name: String,
    badge: SharedString,
    extension: SharedString,
    element_id: SharedString,
}

fn tile_labels(item: &MediaItem) -> TileLabels {
    thread_local! {
        /// Keyed by the full item id string; lookup is borrowed so a cache hit
        /// allocates nothing, and the map clears instead of growing past
        /// [`LABEL_CACHE_CAPACITY`].
        static LABELS: RefCell<HashMap<String, TileLabels>> = RefCell::new(HashMap::new());
    }
    LABELS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(entry) = cache.get(item.id.as_str())
            && entry.size == item.size
            && entry.duration == item.duration_ms
            && entry.kind == item.kind
            && entry.name == item.name
        {
            return entry.clone();
        }
        if cache.len() >= LABEL_CACHE_CAPACITY {
            cache.clear();
        }
        let badge: SharedString = match (item.kind.is_playable(), item.duration_ms) {
            (true, Some(duration_ms)) => {
                audio::format_time(Duration::from_millis(duration_ms)).into()
            }
            _ if item.size > 0 => format_size(item.size).into(),
            _ => SharedString::from(""),
        };
        let entry = TileLabels {
            id: item.id.clone(),
            size: item.size,
            duration: item.duration_ms,
            kind: item.kind,
            name: item.name.clone(),
            badge,
            extension: thumbnail::extension_label(&item.name).into(),
            element_id: format!("attach-tile-{}", item.id).into(),
        };
        cache.insert(entry.id.clone(), entry.clone());
        entry
    })
}

fn external_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

// ── Render ──────────────────────────────────────────────────────────────────

/// Full-root attachment sheet. `progress` is the open/close tween (`0` hidden,
/// `1` docked); only the panel's `top` offset and the backdrop alpha follow it.
pub(crate) fn render(
    theme: &Theme,
    layout: Layout,
    content_height: f32,
    mobile: bool,
    draft: &AttachSheetDraft,
    progress: f32,
    session_ready: bool,
    cx: &mut Context<MainView>,
) -> AnyElement {
    let kit = KitStyle::from_theme(theme);
    let appear = progress.clamp(0.0, 1.0);
    let height = sheet_height(content_height);
    let width = sheet_width(layout.width, mobile);
    let left = sheet_left(layout.width, mobile);
    let top = sheet_top(content_height, appear);

    let snapshot = media_library::snapshot(draft.tab);
    // Auto-load the next page once the grid is scrolled near its end. The
    // `max_offset > 0` check waits for a real layout measurement, so opening a
    // short first page does not cascade loads.
    if snapshot.status == LibraryStatus::Ready && snapshot.has_more && !snapshot.loading_more {
        let offset = f32::from(draft.grid_scroll.offset().y);
        let max_offset = f32::from(draft.grid_scroll.max_offset().y);
        if max_offset > 0.0 && max_offset - offset <= AUTO_LOAD_MARGIN {
            media_library::load_more();
            cx.notify();
        }
    }

    let backdrop = fade(kit.overlay, appear);

    let mut content = div()
        .flex()
        .flex_col()
        .gap(px(kit.small_spacing))
        .p(px(kit.spacing));

    // External files picked through «Обзор…» are not part of the device grid;
    // show them as removable chips above the tiles. They stay visible on every
    // tab, matching the selection persisting across tab switches.
    if draft
        .selection
        .iter()
        .any(|entry| matches!(entry, SheetSelection::External(_)))
    {
        let mut chips = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(kit.small_spacing));
        for (index, entry) in draft.selection.iter().enumerate() {
            let SheetSelection::External(path) = entry else {
                continue;
            };
            chips = chips.child(external_chip(kit, index, path, cx));
        }
        content = content.child(chips);
    }

    content = content.child(snapshot_body(theme, kit, &snapshot, draft, height, cx));

    let grid = div()
        .id("attach-sheet-grid")
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(&draft.grid_scroll)
        .child(content);

    let mut tabs = SegmentedControl::with_kit("attach-sheet-tabs", kit, draft.tab);
    for tab in MediaTab::ALL {
        tabs = tabs.option(tab, tab_label(tab));
    }
    let tabs = tabs.on_select(change_handler(cx, |view, tab: MediaTab, window, cx| {
        view.attach_sheet_select_tab(tab, window, cx);
    }));

    let bar = div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(kit.small_spacing))
        .px(px(kit.spacing))
        .py(px(kit.small_spacing))
        .child(div().flex_1().min_w(px(0.0)).child(tabs))
        .child(
            Button::from_kit_variant(
                "attach-sheet-browse",
                kit,
                "Обзор…",
                ButtonVariant::Secondary,
            )
            .size(ButtonSize::Sm)
            .on_click(cx.listener(MainView::attach_sheet_browse)),
        );

    let field_height = kit.control_height.max(28.0);
    let field_padding = (field_height * 0.30).round().max(10.0);
    let caption = TextField::new(
        "attach-sheet-caption",
        theme,
        draft.caption.clone(),
        "Подпись…",
    )
    .focused(draft.caption_focused && !draft.importing)
    .editing(draft.caption_cursor)
    .content_types(ContentTypes::TEXT)
    .grow()
    .height(field_height)
    .padding(field_padding)
    .radius(field_height / 2.0)
    .on_activate(field_activate(cx, EditTarget::AttachCaption))
    .on_drag(field_drag(cx, EditTarget::AttachCaption))
    .on_context(field_context(cx, EditTarget::AttachCaption))
    .on_long_press(field_long_press(cx, EditTarget::AttachCaption));

    let can_send = send_enabled(draft.selection.len(), draft.importing, session_ready);
    let selected_count = draft.selection.len().min(MAX_MESSAGE_ATTACHMENTS);
    let send_button = Button::from_kit_variant(
        "attach-sheet-send",
        kit,
        "Отправить",
        ButtonVariant::Primary,
    )
    .disabled(!can_send)
    .on_click(cx.listener(MainView::attach_sheet_send));

    let mut bottom = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap(px(kit.small_spacing))
        .px(px(kit.spacing))
        .pt(px(kit.small_spacing))
        .pb(px(kit.spacing))
        .border_t_1()
        .border_color(kit.divider);

    if let Some(error) = draft.error.as_deref() {
        bottom = bottom.child(error_line(kit, error));
    }
    if draft.importing {
        bottom = bottom.child(
            div()
                .flex()
                .items_center()
                .gap(px(kit.small_spacing))
                .child(Spinner::new(theme, 16.0))
                .child(state_text(kit.text_secondary, "Подготовка файлов…")),
        );
    }
    bottom = bottom.child(
        div()
            .flex()
            .items_center()
            .gap(px(kit.small_spacing))
            .child(caption)
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_muted)
                    .child(SELECTION_COUNTS[selected_count]),
            )
            .child(send_button),
    );

    let drag_handle = div()
        .flex()
        .justify_center()
        .flex_shrink_0()
        .pt(px(8.0))
        .pb(px(2.0))
        .child(div().w(px(40.0)).h(px(4.0)).rounded_full().bg(kit.border));

    let at_rest_top = (content_height - height).max(0.0);
    let view = cx.weak_entity();
    let gesture = canvas(
        |_, _, _| (),
        move |_bounds, _, window, _| {
            register_attach_sheet_gesture(
                window,
                &view,
                SheetRect {
                    left,
                    top: at_rest_top,
                    width,
                    height,
                },
            );
        },
    )
    .absolute()
    .top(px(0.0))
    .left(px(0.0))
    .size_full();

    let panel = div()
        .id("attach-sheet")
        .absolute()
        .top(px(top))
        .left(px(left))
        .w(px(width))
        .h(px(height + SHEET_OVERHANG))
        .flex()
        .flex_col()
        .bg(kit.panel)
        .border_t_1()
        .border_color(kit.border)
        .rounded_tl(px(kit.radius))
        .rounded_tr(px(kit.radius))
        // Occluding keeps clicks and hovers on the panel from reaching the
        // chat/composer mounted below the sheet.
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(drag_handle)
        .child(grid)
        .child(bar)
        .child(bottom)
        .child(gesture);

    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .w_full()
        .h(px(content_height))
        .overflow_hidden()
        .occlude()
        .on_mouse_down(MouseButton::Left, cx.listener(MainView::dismiss_text_input))
        .child(
            div()
                .id("attach-sheet-backdrop")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .bg(backdrop)
                .on_click(cx.listener(MainView::close_attach_sheet)),
        )
        .child(panel)
        .into_any_element()
}

/// Body of the scroll area: tiles or the current status placeholder.
fn snapshot_body(
    theme: &Theme,
    kit: KitStyle,
    snapshot: &Arc<LibrarySnapshot>,
    draft: &AttachSheetDraft,
    height: f32,
    cx: &mut Context<MainView>,
) -> AnyElement {
    match snapshot.status {
        LibraryStatus::Idle | LibraryStatus::Loading => state_box(
            kit,
            height,
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(kit.small_spacing))
                .child(Spinner::new(theme, 24.0))
                .child(state_text(kit.text_secondary, "Загрузка…")),
        )
        .into_any_element(),
        LibraryStatus::NeedsPermission => permission_state(kit, snapshot, height, cx),
        LibraryStatus::Failed => {
            let message = snapshot
                .error
                .clone()
                .unwrap_or_else(|| "Не удалось загрузить файлы".to_string());
            state_box(
                kit,
                height,
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(kit.small_spacing))
                    .child(state_text(kit.danger, message))
                    .child(
                        Button::from_kit_variant(
                            "attach-sheet-retry",
                            kit,
                            "Повторить",
                            ButtonVariant::Secondary,
                        )
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(
                            |view, _: &ClickEvent, _window, cx| {
                                view.attach_sheet_retry(cx);
                            },
                        )),
                    ),
            )
            .into_any_element()
        }
        LibraryStatus::Ready => {
            if snapshot.items.is_empty() {
                let mut column = div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(kit.small_spacing))
                    .child(state_text(kit.text_secondary, "Файлы не найдены"));
                if snapshot.tab == MediaTab::Files {
                    column = column.child(state_text(
                        kit.text_muted,
                        "Не все документы видны в медиатеке — добавьте их через «Обзор…»",
                    ));
                }
                return state_box(kit, height, column).into_any_element();
            }

            let mut grid = div().flex().flex_wrap().gap(px(TILE_GAP));
            for (index, item) in snapshot.items.iter().enumerate() {
                grid = grid.child(tile(kit, snapshot, index, item, draft, cx));
            }
            let mut column = div()
                .flex()
                .flex_col()
                .gap(px(kit.small_spacing))
                .child(grid);

            if let Some(error) = snapshot.error.as_deref() {
                let has_more = snapshot.has_more;
                column = column.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(kit.small_spacing))
                        .child(error_line(kit, error))
                        .child(
                            Button::from_kit_variant(
                                "attach-sheet-page-retry",
                                kit,
                                "Повторить",
                                ButtonVariant::Secondary,
                            )
                            .size(ButtonSize::Sm)
                            .on_click(cx.listener(
                                move |view, _: &ClickEvent, _window, cx| {
                                    if has_more {
                                        view.attach_sheet_load_more(cx);
                                    } else {
                                        view.attach_sheet_retry(cx);
                                    }
                                },
                            )),
                        ),
                );
            }

            if snapshot.has_more {
                if snapshot.loading_more {
                    column = column.child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(kit.small_spacing))
                            .py(px(kit.small_spacing))
                            .child(Spinner::new(theme, 16.0))
                            .child(state_text(kit.text_secondary, "Загрузка…")),
                    );
                } else {
                    column = column.child(
                        div()
                            .flex()
                            .justify_center()
                            .pt(px(kit.small_spacing))
                            .child(
                                Button::from_kit_variant(
                                    "attach-sheet-load-more",
                                    kit,
                                    "Показать ещё",
                                    ButtonVariant::Secondary,
                                )
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(
                                    |view, _: &ClickEvent, _window, cx| {
                                        view.attach_sheet_load_more(cx);
                                    },
                                )),
                            ),
                    );
                }
            }
            column.into_any_element()
        }
    }
}

/// Permission prompt of the Android library (desktop never reaches this
/// state): requestable shows the system dialog button, denied points to the
/// app settings page. The copy follows the tab's own permission request (see
/// [`permission_text`]).
fn permission_state(
    kit: KitStyle,
    snapshot: &LibrarySnapshot,
    height: f32,
    cx: &mut Context<MainView>,
) -> AnyElement {
    let tab = snapshot.tab;
    let (title, hint) = permission_text(tab, snapshot.permission);
    let column = if snapshot.permission == PermissionState::Denied {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(kit.small_spacing))
            .child(state_text(kit.text_primary, title))
            .child(state_text(kit.text_secondary, hint))
            .child(
                Button::from_kit_variant(
                    "attach-sheet-open-settings",
                    kit,
                    "Открыть настройки",
                    ButtonVariant::Primary,
                )
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|view, _: &ClickEvent, _window, cx| {
                    view.attach_sheet_open_settings(cx);
                })),
            )
    } else {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(kit.small_spacing))
            .child(state_text(kit.text_primary, title))
            .child(state_text(kit.text_secondary, hint))
            .child(
                Button::from_kit_variant(
                    "attach-sheet-request-permission",
                    kit,
                    "Разрешить доступ",
                    ButtonVariant::Primary,
                )
                .size(ButtonSize::Sm)
                .on_click(cx.listener(move |view, _: &ClickEvent, _window, cx| {
                    view.attach_sheet_request_permission(tab, cx);
                })),
            )
    };
    state_box(kit, height, column).into_any_element()
}

fn state_box(kit: KitStyle, height: f32, content: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .h(px((height - 160.0).max(120.0)))
        .p(px(kit.spacing))
        .child(content)
}

fn state_text(color: gpui::Rgba, text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(14.0))
        .text_color(color)
        .child(text.into())
}

fn error_line(kit: KitStyle, message: &str) -> Div {
    div()
        .text_size(px(kit.small_font_size))
        .text_color(kit.danger)
        .child(message.to_string())
}

/// One selectable device-file tile: square thumbnail (or extension label as a
/// placeholder until the bounded decode worker delivers the image), selection
/// number overlay in the top-left corner and a size/duration badge in the
/// bottom-right corner.
fn tile(
    kit: KitStyle,
    snapshot: &Arc<LibrarySnapshot>,
    index: usize,
    item: &MediaItem,
    draft: &AttachSheetDraft,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
    let labels = tile_labels(item);
    let selected_number = selection_index(&draft.selection, item).map(|position| position + 1);
    let selected = selected_number.is_some();

    let mut tile = div()
        .id(ElementId::Name(labels.element_id.clone()))
        .relative()
        .size(px(TILE))
        .rounded(px(kit.radius))
        .border_2()
        .border_color(if selected {
            kit.accent
        } else {
            kit.transparent
        })
        .overflow_hidden()
        .cursor_pointer()
        .on_click(cx.listener({
            let snapshot = Arc::clone(snapshot);
            move |view, _: &ClickEvent, _window, cx| {
                view.attach_sheet_toggle(&snapshot, index, cx);
            }
        }));

    if item.kind.is_visual() {
        if let Some(image) = media_library::thumbnail(item) {
            // The opaque cached thumbnail covers the whole tile, so no plate
            // fill is painted underneath it.
            tile = tile.child(img(image).object_fit(ObjectFit::Cover).size_full());
        } else {
            // Pending decodes stay on the secondary ink; ids that already
            // failed fall back to the muted colour.
            let pending = media_library::thumbnail_pending(item);
            tile = tile.child(placeholder(
                kit,
                labels.extension.clone(),
                if pending {
                    kit.text_secondary
                } else {
                    kit.text_muted
                },
            ));
        }
    } else {
        tile = tile.child(placeholder(
            kit,
            labels.extension.clone(),
            kit.text_secondary,
        ));
    }

    tile = tile.child(
        div()
            .flex()
            .items_center()
            .justify_center()
            .absolute()
            .top(px(4.0))
            .left(px(4.0))
            .size(px(22.0))
            .rounded_full()
            .bg(if selected { kit.accent } else { kit.overlay })
            .border_1()
            .border_color(if selected {
                kit.accent
            } else {
                readable_on(kit.overlay)
            })
            .text_size(px(11.0))
            .text_color(if selected {
                kit.on_accent
            } else {
                readable_on(kit.overlay)
            })
            .child(match selected_number {
                Some(number) => {
                    SELECTION_NUMBERS[number.saturating_sub(1).min(MAX_MESSAGE_ATTACHMENTS - 1)]
                }
                None => "",
            }),
    );

    if !labels.badge.is_empty() {
        tile = tile.child(
            div()
                .absolute()
                .right(px(4.0))
                .bottom(px(4.0))
                .px(px(4.0))
                .py(px(1.0))
                .rounded(px(3.0))
                .bg(kit.overlay)
                .text_size(px(9.0))
                .text_color(readable_on(kit.overlay))
                .child(labels.badge.clone()),
        );
    }
    tile
}

fn placeholder(kit: KitStyle, label: SharedString, ink: gpui::Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .size_full()
        .bg(kit.surface_alt)
        .text_size(px(kit.small_font_size))
        .text_color(ink)
        .child(label)
}

/// One removable chip for an external path added through «Обзор…».
fn external_chip(
    kit: KitStyle,
    index: usize,
    path: &Path,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
    let name = external_name(path);
    div()
        .id(ElementId::named_usize("attach-external", index))
        .flex()
        .items_center()
        .gap(px(4.0))
        .h(px(26.0))
        .pl(px(kit.small_spacing))
        .pr(px(2.0))
        .rounded(px(kit.control_radius))
        .bg(kit.surface_alt)
        .border_1()
        .border_color(kit.border)
        .text_size(px(kit.small_font_size))
        .text_color(kit.text_primary)
        .child(div().max_w(px(160.0)).truncate().child(name))
        .child(
            IconButton::with_kit(ElementId::named_usize("attach-external-remove", index), kit)
                .size(22.0)
                .on_click(cx.listener(move |view, _: &ClickEvent, _window, cx| {
                    view.attach_sheet_remove(index, cx);
                }))
                .child(icon(Icon::Close, kit.text_secondary, 12.0)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, kind: MediaKind, size: u64) -> MediaItem {
        MediaItem {
            id: id.to_string(),
            name: format!("{id}.jpg"),
            size,
            kind,
            duration_ms: None,
            date_ms: Some(1),
            source: MediaSource::ContentUri(format!("content://media/external/file/{id}")),
        }
    }

    #[test]
    fn sheet_takes_55_percent_of_the_content_height() {
        assert!((sheet_height(1000.0) - 550.0).abs() < 0.01);
        assert_eq!(sheet_height(0.0), 0.0);
        assert_eq!(sheet_height(-10.0), 0.0);
    }

    #[test]
    fn sheet_slides_from_below_the_bottom_edge() {
        let height = sheet_height(1000.0);
        // Hidden: top sits on the bottom edge (the overhang is clipped).
        assert_eq!(sheet_top(1000.0, 0.0), 1000.0);
        // Docked: the panel bottom is flush with the content bottom.
        let docked = sheet_top(1000.0, 1.0);
        assert!((docked - (1000.0 - height)).abs() < 0.01);
        assert!((docked + height + SHEET_OVERHANG - 1000.0 - SHEET_OVERHANG).abs() < 0.01);
        // Halfway: only the offset moved, the height is the same.
        assert!((sheet_top(1000.0, 0.5) - (docked + height * 0.5)).abs() < 0.01);
        // Out-of-range progress clamps.
        assert_eq!(sheet_top(1000.0, 1.5), docked);
        assert_eq!(sheet_top(1000.0, -0.5), 1000.0);
    }

    #[test]
    fn sheet_is_full_width_on_mobile_and_centered_on_desktop() {
        // Mobile: flush left/right, zero margins.
        assert_eq!(sheet_width(411.0, true), 411.0);
        assert_eq!(sheet_left(411.0, true), 0.0);

        // Desktop: side margins and centered once capped.
        let width = sheet_width(1280.0, false);
        assert_eq!(width, DESKTOP_MAX_WIDTH);
        assert!((sheet_left(1280.0, false) - (1280.0 - width) / 2.0).abs() < 0.01);

        // Narrow desktop window: the 24 px margins keep it inside.
        let width = sheet_width(500.0, false);
        assert!((width - (500.0 - 2.0 * DESKTOP_SIDE_MARGIN)).abs() < 0.01);
        assert!((sheet_left(500.0, false) - DESKTOP_SIDE_MARGIN).abs() < 0.01);
    }

    #[test]
    fn swipe_claims_only_vertical_downward_pans_past_the_slop() {
        assert!(!sheet_swipe_claim(0.0, 0.0));
        assert!(!sheet_swipe_claim(0.0, SWIPE_SLOP - 0.5));
        assert!(sheet_swipe_claim(0.0, SWIPE_SLOP + 10.0));
        // Upward pan scrolls the grid instead of closing the sheet.
        assert!(!sheet_swipe_claim(0.0, -60.0));
        // Horizontal pan is not a sheet drag.
        assert!(!sheet_swipe_claim(60.0, 20.0));
        assert!(!sheet_swipe_claim(f32::NAN, 40.0));
    }

    #[test]
    fn swipe_progress_follows_the_finger_and_stays_clamped() {
        let height = 500.0;
        assert_eq!(sheet_swipe_progress(1.0, 0.0, height), 1.0);
        assert!((sheet_swipe_progress(1.0, 250.0, height) - 0.5).abs() < 0.01);
        assert_eq!(sheet_swipe_progress(1.0, 900.0, height), 0.0);
        // Dragging up never pushes the sheet above docked.
        assert_eq!(sheet_swipe_progress(1.0, -100.0, height), 1.0);
        assert_eq!(sheet_swipe_progress(0.6, 50.0, 0.0), 0.6);
    }

    #[test]
    fn swipe_settles_by_flick_velocity_or_projection() {
        let height = 500.0;
        // A slow release close to the docked position stays open.
        assert!(sheet_swipe_settles_open(0.9, 0.0, height));
        // A slow release past halfway closes.
        assert!(!sheet_swipe_settles_open(0.4, 0.0, height));
        // A fast downward flick closes even from near the top.
        assert!(!sheet_swipe_settles_open(
            0.95,
            FLING_VELOCITY + 50.0,
            height
        ));
        // An upward flick keeps it open even from low progress.
        assert!(sheet_swipe_settles_open(
            0.2,
            -(FLING_VELOCITY + 50.0),
            height
        ));
        // A moderate downward velocity is carried forward by the projection,
        // but not far enough to close from this progress.
        let projected = sheet_swipe_projection(0.6, 150.0, height);
        assert!((projected - (0.6 - 150.0 * FLING_SECONDS / height)).abs() < 0.01);
        assert!(sheet_swipe_settles_open(0.6, 150.0, height));
        // At 400 px/s the projected progress drops below halfway.
        assert!(!sheet_swipe_settles_open(0.6, 400.0, height));
    }

    #[test]
    fn release_velocity_ignores_stale_samples() {
        let now = Instant::now();
        // Two samples 10 ms apart, moving down 20 px: 2000 px/s.
        let samples = vec![
            (now - Duration::from_millis(30), 100.0),
            (now - Duration::from_millis(20), 120.0),
            (now - Duration::from_millis(400), 0.0),
        ];
        let velocity = sheet_swipe_velocity(&samples, now, VELOCITY_WINDOW);
        assert!((velocity - 2000.0).abs() < 1.0, "velocity was {velocity}");

        // A pause before lifting the finger kills the fling.
        let stale = vec![
            (now - Duration::from_millis(500), 0.0),
            (now - Duration::from_millis(400), 50.0),
        ];
        assert_eq!(sheet_swipe_velocity(&stale, now, VELOCITY_WINDOW), 0.0);
    }

    #[test]
    fn drag_tracks_travel_and_release_velocity() {
        let start = Instant::now();
        let mut drag = SheetDrag::start(1.0, 0.0, 0.0, start);
        assert!(drag.is_active());
        assert!(!drag.is_dragging());
        // Inside the slop nothing is claimed yet.
        drag.follow(0.0, 4.0, start + Duration::from_millis(5));
        assert!(!drag.is_dragging());
        drag.follow(0.0, 80.0, start + Duration::from_millis(50));
        assert!(sheet_swipe_claim(drag.travel_x(), drag.travel_y()));
        drag.claim();
        assert!(drag.is_dragging());
        assert_eq!(drag.claimed_at(), Some(84.0));
        assert_eq!(drag.from(), 1.0);

        drag.follow(0.0, 20.0, start + Duration::from_millis(70));
        let velocity = drag.velocity(start + Duration::from_millis(70));
        assert!(velocity > 0.0, "downward velocity expected, got {velocity}");
    }

    #[test]
    fn selection_toggles_in_order_and_caps_at_eight() {
        let mut selection = Vec::new();
        let first = item("a", MediaKind::Image, 10);
        assert_eq!(
            toggle_selection(&mut selection, SheetSelection::Library(first.clone())),
            ToggleOutcome::Selected
        );
        assert_eq!(selection.len(), 1);
        // Tapping the same tile again deselects it.
        assert_eq!(
            toggle_selection(&mut selection, SheetSelection::Library(first.clone())),
            ToggleOutcome::Removed
        );
        assert!(selection.is_empty());

        for index in 0..MAX_MESSAGE_ATTACHMENTS {
            let item = item(&format!("item-{index}"), MediaKind::Image, 10);
            assert_eq!(
                toggle_selection(&mut selection, SheetSelection::Library(item)),
                ToggleOutcome::Selected
            );
        }
        assert_eq!(selection.len(), MAX_MESSAGE_ATTACHMENTS);
        // A ninth entry is refused and the selection stays intact.
        let ninth = item("ninth", MediaKind::Image, 10);
        assert_eq!(
            toggle_selection(&mut selection, SheetSelection::Library(ninth)),
            ToggleOutcome::LimitReached
        );
        assert_eq!(selection.len(), MAX_MESSAGE_ATTACHMENTS);

        // Removing an entry shifts the numbers of the entries after it.
        let marked = item("item-4", MediaKind::Image, 10);
        assert_eq!(selection_index(&selection, &marked), Some(4));
        assert_eq!(
            toggle_selection(&mut selection, SheetSelection::Library(marked.clone())),
            ToggleOutcome::Removed
        );
        assert_eq!(selection_index(&selection, &marked), None);
        assert_eq!(selection.len(), MAX_MESSAGE_ATTACHMENTS - 1);
    }

    #[test]
    fn external_paths_dedupe_and_respect_the_limit() {
        let mut selection = Vec::new();
        let first = PathBuf::from("/tmp/a.pdf");
        let second = PathBuf::from("/tmp/b.pdf");
        assert!(!add_external_paths(
            &mut selection,
            vec![first.clone(), second.clone(), first.clone()]
        ));
        assert_eq!(selection.len(), 2);
        assert_eq!(selection[0], SheetSelection::External(first.clone()));
        assert_eq!(selection[1], SheetSelection::External(second.clone()));

        // Library entries and external paths share the same cap.
        for index in 0..(MAX_MESSAGE_ATTACHMENTS - 2) {
            selection.push(SheetSelection::Library(item(
                &format!("lib-{index}"),
                MediaKind::Audio,
                5,
            )));
        }
        assert_eq!(selection.len(), MAX_MESSAGE_ATTACHMENTS);
        assert!(add_external_paths(
            &mut selection,
            vec![PathBuf::from("/tmp/overflow.pdf")]
        ));
        assert_eq!(selection.len(), MAX_MESSAGE_ATTACHMENTS);
        // Re-adding an already selected path while full is not a limit hit.
        assert!(!add_external_paths(&mut selection, vec![first]));
    }

    #[test]
    fn tab_labels_and_send_state_are_stable() {
        assert_eq!(tab_label(MediaTab::Media), "Медиа");
        assert_eq!(tab_label(MediaTab::Music), "Музыка");
        assert_eq!(tab_label(MediaTab::Files), "Файлы");

        assert!(!send_enabled(0, false, true));
        assert!(!send_enabled(3, true, true));
        assert!(!send_enabled(3, false, false));
        assert!(send_enabled(3, false, true));
    }

    #[test]
    fn tile_labels_are_memoized_and_follow_the_item() {
        let image = item("memo-1", MediaKind::Image, 2048);
        let first = tile_labels(&image);
        let second = tile_labels(&image);
        assert_eq!(first.element_id.as_str(), "attach-tile-memo-1");
        assert_eq!(first.badge, second.badge);
        assert_eq!(first.extension, second.extension);
        assert_eq!(first.element_id, second.element_id);
        assert_eq!(first.badge.as_str(), format_size(2048));

        // A changed size or a duration produces a fresh badge instead of a
        // stale cached one.
        let mut video = item("memo-2", MediaKind::Video, 4096);
        video.duration_ms = Some(65_000);
        let video_labels = tile_labels(&video);
        assert_eq!(
            video_labels.badge.as_str(),
            audio::format_time(Duration::from_secs(65))
        );
        assert_ne!(video_labels.element_id.as_str(), first.element_id.as_str());
    }

    #[test]
    fn selection_numbers_are_one_based_and_ignore_external_entries() {
        let mut selection = vec![SheetSelection::External(PathBuf::from("/tmp/a.pdf"))];
        selection.push(SheetSelection::Library(item("first", MediaKind::Image, 1)));
        selection.push(SheetSelection::Library(item("second", MediaKind::Image, 1)));
        assert_eq!(
            selection_index(&selection, &item("first", MediaKind::Image, 1)),
            Some(1)
        );
        assert_eq!(
            selection_index(&selection, &item("second", MediaKind::Image, 1)),
            Some(2)
        );
        assert_eq!(
            selection_index(&selection, &item("missing", MediaKind::Image, 1)),
            None
        );
    }

    #[test]
    fn import_rejects_missing_external_paths() {
        let selection = vec![SheetSelection::External(PathBuf::from(
            "/definitely/missing/attach-sheet-file.bin",
        ))];
        let result = import_selection(selection);
        assert!(result.is_err());
    }

    #[test]
    fn discarding_imports_keeps_source_files() {
        // Desktop imports return the original path and «Обзор…» entries are
        // user files: cleaning up failed batches must never delete them.
        let dir = std::env::temp_dir().join(format!("tamuco-attach-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.bin");
        std::fs::write(&path, b"keep").unwrap();
        discard_unused_imports(&[path.clone()], &[]);
        assert!(path.exists(), "source files must never be deleted");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn caption_merge_appends_and_keeps_existing_draft() {
        let merged = merge_caption("hello", "world");
        assert_eq!(
            merged,
            CaptionMerge::Merged {
                text: "hello\nworld".to_string(),
                truncated: false,
            }
        );
        let merged = merge_caption("", "only");
        assert_eq!(
            merged,
            CaptionMerge::Merged {
                text: "only".to_string(),
                truncated: false,
            }
        );
        // No caption: the draft is returned unchanged.
        assert_eq!(
            merge_caption("draft", ""),
            CaptionMerge::Merged {
                text: "draft".to_string(),
                truncated: false,
            }
        );
    }

    #[test]
    fn caption_merge_truncates_on_a_utf8_boundary() {
        // Two-byte Cyrillic characters: the caption "привет" is 12 bytes.
        let prefix = "a".repeat(MESSAGE_BYTE_LIMIT - 4);
        // Budget for the caption after "\n": 3 bytes, which holds "п" (2
        // bytes) but would split "р" if the cut were byte-based.
        let merge = merge_caption(&prefix, "привет");
        let CaptionMerge::Merged { text, truncated } = merge else {
            panic!("caption should be truncated, not rejected");
        };
        assert!(truncated);
        assert!(text.starts_with(&prefix));
        assert!(text.len() <= MESSAGE_BYTE_LIMIT);
        assert_eq!(text, format!("{prefix}\nп"));
        assert!(text.is_char_boundary(text.len()));
    }

    #[test]
    fn caption_merge_rejects_when_the_draft_leaves_no_room() {
        let full = "a".repeat(MESSAGE_BYTE_LIMIT);
        assert_eq!(merge_caption(&full, "x"), CaptionMerge::Rejected);
        // Only the separator newline fits, no caption character.
        let almost = "a".repeat(MESSAGE_BYTE_LIMIT - 1);
        assert_eq!(merge_caption(&almost, "x"), CaptionMerge::Rejected);
        // One character fits, so the caption is merged.
        let tight = "a".repeat(MESSAGE_BYTE_LIMIT - 2);
        assert_eq!(
            merge_caption(&tight, "x"),
            CaptionMerge::Merged {
                text: format!("{tight}\nx"),
                truncated: false,
            }
        );
        // A 3-byte character cannot be cut into a 2-byte budget at all.
        let narrow = "a".repeat(MESSAGE_BYTE_LIMIT - 3);
        assert_eq!(merge_caption(&narrow, "€€"), CaptionMerge::Rejected);
    }

    #[test]
    fn truncate_utf8_never_splits_a_character() {
        assert_eq!(truncate_utf8("abc", 5), ("abc", false));
        assert_eq!(truncate_utf8("abc", 3), ("abc", false));
        assert_eq!(truncate_utf8("abc", 2), ("ab", true));
        assert_eq!(truncate_utf8("аб", 3), ("а", true));
        assert_eq!(truncate_utf8("аб", 1), ("", true));
        assert_eq!(truncate_utf8("a€", 2), ("a", true));
        assert_eq!(truncate_utf8("a€", 0), ("", true));
    }

    #[test]
    fn tile_labels_follow_a_renamed_item() {
        // Same id and size, different name: the extension label is derived from
        // the name, so the cached entry must not be reused.
        let mut entry = item("renamed-1", MediaKind::Other, 512);
        entry.name = "report.txt".to_string();
        let first = tile_labels(&entry);
        assert_eq!(
            first.extension.as_str(),
            thumbnail::extension_label("report.txt")
        );
        entry.name = "archive.bin".to_string();
        let renamed = tile_labels(&entry);
        assert_eq!(
            renamed.extension.as_str(),
            thumbnail::extension_label("archive.bin")
        );
        assert_ne!(first.extension, renamed.extension);
    }

    #[test]
    fn library_and_browse_paths_for_the_same_file_dedupe() {
        // Desktop library entries carry real paths; «Обзор…» can pick the same
        // file again under a non-canonical path. Toggling must remove the
        // existing entry instead of selecting the file twice.
        let dir = std::env::temp_dir().join(format!("tamuco-same-entry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("photo.jpg");
        std::fs::write(&file, b"x").unwrap();

        let mut library = item("local-1", MediaKind::Image, 1);
        library.source = MediaSource::LocalPath(file.clone());
        let mut selection = Vec::new();
        assert_eq!(
            toggle_selection(&mut selection, SheetSelection::Library(library)),
            ToggleOutcome::Selected
        );
        let alias = dir.join(".").join("photo.jpg");
        assert_eq!(
            toggle_selection(&mut selection, SheetSelection::External(alias)),
            ToggleOutcome::Removed
        );
        assert!(selection.is_empty());

        // A content URI entry has no filesystem path to compare and stays
        // distinct from an external pick.
        let mut selection = vec![SheetSelection::Library(item("uri-1", MediaKind::Image, 1))];
        assert_eq!(
            toggle_selection(&mut selection, SheetSelection::External(file.clone())),
            ToggleOutcome::Selected
        );
        assert_eq!(selection.len(), 2);

        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn permission_copy_follows_the_tab_and_state() {
        let (title, hint) = permission_text(MediaTab::Media, PermissionState::Requestable);
        assert_eq!(title, "Нужен доступ к фото и видео");
        assert!(hint.contains("фото и видео"));
        let (title, hint) = permission_text(MediaTab::Music, PermissionState::Requestable);
        assert_eq!(title, "Нужен доступ к аудио");
        assert!(hint.contains("аудио"));
        let (title, hint) = permission_text(MediaTab::Files, PermissionState::Requestable);
        assert_eq!(title, "Нужен доступ к файлам");
        assert!(hint.contains("файлам"));

        // Denied copy points to the app settings instead of the system dialog.
        for tab in MediaTab::ALL {
            let (title, hint) = permission_text(tab, PermissionState::Denied);
            assert!(title.contains("запрещён"));
            assert!(hint.contains("настройках приложения"));
            // The old catch-all claim must not come back.
            assert!(!hint.contains("музыке и документам"));
        }
    }
}
