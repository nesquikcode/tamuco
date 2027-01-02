//! Fullscreen photo and video viewer for the active chat.
//!
//! Photos reuse the chat's 512 px thumbnail cache and fall back to the preview
//! embedded in the message, so opening the viewer never decodes a multi-megapixel
//! original on the UI thread. Videos play through a platform backend: Android
//! uses the existing `MediaPlayer` platform view, desktop streams decoded frames
//! from `ffmpeg` (with `ffplay` for audio) so no external player window is
//! opened.
//!
//! The child modules hold the collector, the platform backend, the controls and
//! the paint pass; this root owns the viewer state.

mod collect;
mod controls;
mod render;
mod transform;
mod video_backend;

pub use collect::{MediaItem, collect_media};
pub use render::render;
pub use transform::{PinchAction, pinch_action, scroll_steps};

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Image, Pixels, Point, Rgba};

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::net::stream::{self, PROBE_BYTES};
use crate::client::net::{NetState, StreamSession};
use crate::client::theme::{Theme, readable_on};

/// Bytes that have to be downloaded before the player is started. A
/// faststart MP4 keeps its index at the front, so this covers `ftyp` + `moov`
/// and `prepare()` returns without a visible stall.
const STREAM_START_BYTES: u64 = 256 * 1024;

/// Re-probe the head only after this many more bytes arrived; a truncated
/// `moov` needs more data and the viewer must not re-read the file every frame.
const PROBE_RETRY_BYTES: u64 = 64 * 1024;

/// Ease applied when a twist (or a button press) settles on a quarter turn.
const SNAP_DURATION: Duration = Duration::from_millis(180);

/// Page navigation stays suppressed for this long after the last transform
/// gesture. A touch that ends over an invisible edge strip can still produce a
/// synthetic click; the window absorbs it without delaying a deliberate tap.
const NAV_SUPPRESS: Duration = Duration::from_millis(400);

/// How long the video controls stay on screen after the last pointer activity.
pub const VIDEO_CONTROLS_IDLE: Duration = Duration::from_millis(2800);

/// Fade of the video control bar when it is revealed or auto-hides.
const CONTROLS_FADE: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(140), Easing::EaseOutCubic);

/// Header probe result for the current video item.
struct StreamProbe {
    sha256: String,
    prefix: u64,
    streamable: Option<bool>,
}

/// Eased rotation from the angle a twist (or button press) ended at to the
/// nearest quarter turn. `from`/`to` are absolute clockwise radians.
struct RotationSnap {
    tween: Tween,
    from: f32,
    to: f32,
}

/// State of the fullscreen viewer while it is mounted.
pub struct MediaViewer {
    items: Vec<MediaItem>,
    index: usize,
    anim: Tween,
    spec: AnimationSpec,
    closing: bool,
    video: Option<MediaVideo>,
    /// Zoom relative to the fitted picture; `1.0` fits it to the pane.
    zoom: f32,
    /// Pan offset in logical px, clamped to the picture overhang by
    /// [`Self::pan_by`].
    pan: (f32, f32),
    /// Clockwise quarter turns applied to photos.
    turns: u8,
    /// Angle of an active two-finger twist in radians, relative to `turns`.
    twist: f32,
    /// A twist sample arrived, so the release settles on a quarter turn.
    twisting: bool,
    /// Eased rotation after a twist or a button press.
    snap: Option<RotationSnap>,
    /// Small source bitmap used for fractional-rotation rasters, keyed by the
    /// source digest so a page step discards it.
    preview_source: Option<(String, Arc<image::RgbaImage>)>,
    /// Fractional-rotation raster keyed by `(sha256, quantized angle)`.
    preview_image: Option<(transform::PreviewKey, Arc<Image>)>,
    /// Settled quarter-turn raster keyed by `(sha256, turns)`.
    rotated: Option<(transform::QuarterKey, Arc<Image>)>,
    /// Token of the background rotation job in flight, if any.
    rotation_job: Option<u64>,
    /// Monotonic source of rotation job tokens.
    rotation_token: u64,
    /// Deadline after which the video controls hide again; `None` keeps them
    /// hidden until the next pointer activity.
    video_controls_until: Option<Instant>,
    /// Paint opacity of the video control bar: `1` while it should be on
    /// screen, `0` when hidden. The bar fades instead of popping when pointer
    /// activity reveals it or the idle deadline hides it.
    controls_anim: Tween,
    /// Page taps are ignored before this instant, covering the synthetic click
    /// a touch synthesizes when it lifts at the end of a gesture.
    nav_suppressed_until: Instant,
    /// Picture rectangle drawn last frame `(x, y, width, height)`, used to
    /// clamp panning and to place the Android platform view.
    media_rect: Rc<Cell<(f32, f32, f32, f32)>>,
    /// Picture size drawn last frame, used to clamp panning.
    media_size: Rc<Cell<(f32, f32)>>,
    /// Screen area the zoomed picture may cover `(width, height)`, set by the
    /// paint pass. Panning stops when a picture edge reaches this frame.
    viewport_size: Rc<Cell<(f32, f32)>>,
    /// Pointer position of an active pan drag, in window coordinates.
    pan_anchor: Option<(f32, f32)>,
    /// Result of the container probe for the selected video.
    stream_probe: Option<StreamProbe>,
    /// Loopback server feeding the player while the video downloads.
    stream: Option<StreamSession>,
    /// Wheel delta accumulated towards one page step.
    scroll: f32,
    /// Timeline geometry captured during paint and read by its click handler.
    timeline_bounds: Rc<Cell<(f32, f32)>>,
}

impl MediaViewer {
    pub fn new(items: Vec<MediaItem>, index: usize, duration: Duration) -> Self {
        let spec = AnimationSpec::new(duration, Easing::EaseInOutCubic);
        let mut anim = Tween::new(0.0);
        anim.animate_to_with(1.0, Instant::now(), spec);
        Self {
            index: index.min(items.len().saturating_sub(1)),
            items,
            anim,
            spec,
            closing: false,
            video: None,
            zoom: transform::MIN_ZOOM,
            pan: (0.0, 0.0),
            turns: 0,
            twist: 0.0,
            twisting: false,
            snap: None,
            preview_source: None,
            preview_image: None,
            rotated: None,
            rotation_job: None,
            rotation_token: 0,
            video_controls_until: None,
            controls_anim: Tween::new(0.0),
            nav_suppressed_until: Instant::now(),
            media_rect: Rc::new(Cell::new((0.0, 0.0, 0.0, 0.0))),
            media_size: Rc::new(Cell::new((0.0, 0.0))),
            viewport_size: Rc::new(Cell::new((0.0, 0.0))),
            pan_anchor: None,
            stream_probe: None,
            stream: None,
            scroll: 0.0,
            timeline_bounds: Rc::new(Cell::new((0.0, 0.0))),
        }
    }

    pub fn current(&self) -> Option<&MediaItem> {
        self.items.get(self.index)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn pan(&self) -> (f32, f32) {
        self.pan
    }

    pub fn turns(&self) -> u8 {
        self.turns
    }

    /// Multiplies the zoom by `factor` and keeps the pan inside the new
    /// picture overhang. Zooming back to 1 cancels every offset.
    pub fn zoom_by(&mut self, factor: f32) {
        self.note_gesture(Instant::now());
        self.zoom = (self.zoom * factor).clamp(transform::MIN_ZOOM, transform::MAX_ZOOM);
        if self.zoom <= transform::MIN_ZOOM {
            self.pan = (0.0, 0.0);
        } else {
            self.clamp_pan();
        }
    }

    /// Turns the photo by whole clockwise quarter turns with a short ease, so
    /// the button feels the same as a gesture that snaps.
    pub fn rotate_by(&mut self, delta: isize) {
        let now = Instant::now();
        self.note_gesture(now);
        let from = self.rotation_angle(now);
        let to = (f32::from(self.turns) + delta as f32) * std::f32::consts::FRAC_PI_2;
        self.twisting = false;
        self.twist = 0.0;
        self.pan = (0.0, 0.0);
        self.start_snap(from, to, now);
    }

    /// Follows the fingers during a twist. `quarters` is the angle change in
    /// quarter turns, so `0.5` turns the photo 45° clockwise. The photo tracks
    /// the gesture with a cheap raster; [`Self::settle_rotation`] eases it onto
    /// the nearest step.
    pub fn twist_by(&mut self, quarters: f32) {
        if quarters == 0.0 {
            return;
        }
        let now = Instant::now();
        self.note_gesture(now);
        // A new twist during a settle picks up from the angle on screen.
        if self.snap.is_some() {
            let angle = self.rotation_angle(now);
            self.snap = None;
            self.turns = 0;
            self.twist = angle;
        }
        self.twisting = true;
        self.twist += quarters * std::f32::consts::FRAC_PI_2;
        self.pan = (0.0, 0.0);
    }

    /// Ends a twist: the photo eases onto the nearest quarter turn. Does
    /// nothing when the pair was only pinching.
    pub fn settle_rotation(&mut self) {
        if !self.twisting {
            return;
        }
        let now = Instant::now();
        self.note_gesture(now);
        self.twisting = false;
        let from = self.rotation_angle(now);
        self.twist = 0.0;
        self.start_snap(from, transform::snap_quarter(from), now);
    }

    /// Absolute clockwise angle painted this frame, in radians.
    pub fn rotation_angle(&self, now: Instant) -> f32 {
        if let Some(snap) = self.snap.as_ref() {
            let progress = snap.tween.value(now).clamp(0.0, 1.0);
            snap.from + (snap.to - snap.from) * progress
        } else {
            f32::from(self.turns) * std::f32::consts::FRAC_PI_2 + self.twist
        }
    }

    /// True while the photo is between quarter turns.
    pub fn is_rotating(&self) -> bool {
        self.twisting || self.snap.is_some()
    }

    /// Marks the start or end of a transform gesture. Page navigation stays
    /// suppressed for [`NAV_SUPPRESS`] afterwards, so a click synthesized when
    /// the last finger lifts over an edge strip cannot switch the item.
    pub fn note_gesture(&mut self, now: Instant) {
        self.nav_suppressed_until = now + NAV_SUPPRESS;
    }

    /// Whether an edge tap may switch items right now. A zoomed or panned photo
    /// owns the screen, and a transform gesture (or the click it synthesizes)
    /// keeps navigation off until its suppression window expires.
    pub fn can_navigate(&self, now: Instant) -> bool {
        self.zoom <= transform::MIN_ZOOM
            && self.pan == (0.0, 0.0)
            && !self.is_rotating()
            && !self.is_panning()
            && now >= self.nav_suppressed_until
    }

    /// Shows the video controls and pushes their auto-hide deadline out.
    /// Returns `true` when they were hidden, so the caller only repaints on the
    /// transition instead of on every pointer move.
    pub fn poke_video_controls(&mut self, now: Instant) -> bool {
        let was_visible = self.video_controls_visible(now);
        self.video_controls_until = Some(now + VIDEO_CONTROLS_IDLE);
        !was_visible
    }

    /// Whether the video controls are currently on screen.
    pub fn video_controls_visible(&self, now: Instant) -> bool {
        self.video_controls_until.is_some_and(|until| now < until)
    }

    /// Target opacity of the video control bar: `1` while the controls should
    /// be on screen. Desktop hides them after the idle window; Android keeps
    /// them pinned because its native surface sits above the GPUI layer and
    /// swallows the taps that would wake them.
    fn controls_target(&self, now: Instant) -> f32 {
        let ready = self.current().is_some_and(|item| item.video)
            && self
                .video
                .as_ref()
                .is_some_and(|video| video.error().is_none());
        let shown = ready && (cfg!(target_os = "android") || self.video_controls_visible(now));
        if shown { 1.0 } else { 0.0 }
    }

    /// Retargets the control bar fade. Called once per frame from the viewer
    /// sync, so the auto-hide deadline is picked up without a new input event.
    pub fn sync_controls_anim(&mut self, now: Instant) {
        let target = self.controls_target(now);
        self.controls_anim
            .animate_to_with(target, now, CONTROLS_FADE);
    }

    /// Current paint opacity of the video control bar (`0..=1`).
    pub fn controls_anim_value(&self, now: Instant) -> f32 {
        self.controls_anim.value(now).clamp(0.0, 1.0)
    }

    /// The fractional-rotation raster, filtered to the current item.
    pub fn rotation_preview(&self) -> Option<Arc<Image>> {
        let item = self.items.get(self.index)?;
        self.preview_image
            .as_ref()
            .filter(|(key, _)| key.sha256 == item.sha256)
            .map(|(_, image)| Arc::clone(image))
    }

    fn start_snap(&mut self, from: f32, to: f32, now: Instant) {
        if (to - from).abs() < 0.001 {
            self.commit_rotation(to);
            return;
        }
        let mut tween = Tween::new(0.0);
        tween.animate_to_with(
            1.0,
            now,
            AnimationSpec::new(SNAP_DURATION, Easing::EaseOutCubic),
        );
        self.snap = Some(RotationSnap { tween, from, to });
    }

    /// Stores the settled quarter turn. The last gesture raster stays on screen
    /// until the background job delivers the settled quarter-turn image.
    fn commit_rotation(&mut self, angle: f32) {
        let quarters = (angle / std::f32::consts::FRAC_PI_2).round();
        self.turns = quarters.rem_euclid(4.0) as u8;
        self.twist = 0.0;
        self.twisting = false;
        self.snap = None;
        if self.turns == 0 {
            // Back at the source orientation: the cached thumbnail is the
            // sharp raster, so drop the gesture preview instead of upscaling it.
            self.preview_image = None;
            self.rotated = None;
        }
        self.pan = (0.0, 0.0);
    }

    fn finish_rotation_snap(&mut self, now: Instant) {
        let done = self
            .snap
            .as_ref()
            .is_some_and(|snap| !snap.tween.is_animating(now));
        if !done {
            return;
        }
        if let Some(snap) = self.snap.take() {
            self.commit_rotation(snap.to);
        }
    }

    /// Moves a zoomed picture inside its frame. The clamp keeps a picture edge
    /// on the frame edge instead of dragging the backdrop into view.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        if self.zoom <= transform::MIN_ZOOM {
            return;
        }
        self.pan.0 += dx;
        self.pan.1 += dy;
        self.clamp_pan();
    }

    /// Starts a drag if the picture is zoomed in. Returns `true` when the
    /// gesture is now ours; a fitted picture has nothing to drag.
    pub fn begin_pan(&mut self, position: Point<Pixels>) -> bool {
        if self.zoom <= transform::MIN_ZOOM {
            return false;
        }
        self.note_gesture(Instant::now());
        self.pan_anchor = Some((f32::from(position.x), f32::from(position.y)));
        true
    }

    /// Continues an active drag. Each sample moves the picture by the delta
    /// since the previous one, so the content follows the finger.
    pub fn pan_to(&mut self, position: Point<Pixels>) {
        let Some((last_x, last_y)) = self.pan_anchor else {
            return;
        };
        self.note_gesture(Instant::now());
        let x = f32::from(position.x);
        let y = f32::from(position.y);
        self.pan_anchor = Some((x, y));
        self.pan_by(x - last_x, y - last_y);
    }

    pub fn end_pan(&mut self) {
        if self.pan_anchor.is_none() {
            return;
        }
        self.note_gesture(Instant::now());
        self.pan_anchor = None;
    }

    /// True while a drag owns the pointer.
    pub fn is_panning(&self) -> bool {
        self.pan_anchor.is_some()
    }

    fn clamp_pan(&mut self) {
        let (width, height) = self.media_size.get();
        let (frame_width, frame_height) = self.viewport_size.get();
        self.pan = transform::clamp_pan(
            self.pan,
            width * self.zoom,
            height * self.zoom,
            frame_width,
            frame_height,
        );
    }

    /// Stores the picture rectangle painted this frame.
    pub fn set_media_rect(&self, left: f32, top: f32, width: f32, height: f32) {
        self.media_rect.set((left, top, width, height));
        self.media_size.set((width, height));
    }

    /// Stores the screen area the zoomed picture may cover. Panning clamps
    /// against this frame, so an image edge stops at the screen edge instead of
    /// at the smaller fitted rectangle.
    pub fn set_viewport(&self, width: f32, height: f32) {
        self.viewport_size.set((width, height));
    }

    /// The photo rotated to the current quarter turns, when that raster exists.
    pub fn rotated_image(&self) -> Option<Arc<Image>> {
        let item = self.items.get(self.index)?;
        self.rotated
            .as_ref()
            .filter(|(key, _)| key.sha256 == item.sha256 && key.turns == self.turns)
            .map(|(_, image)| Arc::clone(image))
    }

    /// True while a rotation raster is being generated. The worker polls at
    /// frame rate while this holds so the settled image replaces the gesture
    /// preview promptly, and idles otherwise.
    pub fn rotation_busy(&self) -> bool {
        self.is_rotating() || self.rotation_job.is_some()
    }

    /// Header probe of the selected video: `Some(true)` when the container can
    /// play while downloading, `Some(false)` when it has to wait, `None`
    /// before enough bytes exist.
    pub fn streamable(&self) -> Option<bool> {
        let item = self.items.get(self.index)?;
        self.stream_probe
            .as_ref()
            .filter(|probe| probe.sha256 == item.sha256)
            .and_then(|probe| probe.streamable)
    }

    /// Adds wheel notches to the page accumulator. Returns the signed page
    /// step once a whole notch is due. A negative delta scrolls down, so the
    /// wheel follows the usual reading order: down is the next item.
    pub fn consume_scroll(&mut self, steps: f32) -> Option<isize> {
        if steps.abs() < 0.001 {
            return None;
        }
        self.scroll += steps;
        if self.scroll.abs() < 1.0 {
            return None;
        }
        let direction = if self.scroll < 0.0 { 1 } else { -1 };
        self.scroll = 0.0;
        Some(direction)
    }

    pub fn anim_value(&self, now: Instant) -> f32 {
        self.anim.value(now).clamp(0.0, 1.0)
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        self.anim.is_animating(now)
            || self
                .snap
                .as_ref()
                .is_some_and(|snap| snap.tween.is_animating(now))
            || self.video.as_ref().is_some_and(|video| video.is_playing())
            || self.video_controls_visible(now)
            || self.controls_anim.is_animating(now)
    }

    pub fn finished(&self, now: Instant) -> bool {
        self.closing && !self.anim.is_animating(now)
    }

    /// Moves to another item. Returns `true` when the selection changed. Any
    /// running video process belongs to the old item and is dropped here.
    pub fn step(&mut self, delta: isize) -> bool {
        if self.closing || self.items.is_empty() {
            return false;
        }
        let next = if delta < 0 {
            self.index.saturating_sub(delta.unsigned_abs())
        } else {
            self.index
                .saturating_add(delta as usize)
                .min(self.items.len() - 1)
        };
        if next == self.index {
            return false;
        }
        self.index = next;
        self.stop_video();
        self.stream = None;
        self.stream_probe = None;
        self.zoom = transform::MIN_ZOOM;
        self.pan = (0.0, 0.0);
        self.turns = 0;
        self.twist = 0.0;
        self.twisting = false;
        self.snap = None;
        self.preview_source = None;
        self.preview_image = None;
        self.rotated = None;
        // A job for the old item is dropped when its result comes back.
        self.rotation_job = None;
        self.video_controls_until = None;
        self.scroll = 0.0;
        true
    }

    pub fn close(&mut self, now: Instant) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.stop_video();
        self.stream = None;
        self.rotation_job = None;
        self.anim.animate_to_with(0.0, now, self.spec);
    }

    /// Stops and releases the current video. Closing, switching items and the
    /// viewer itself all funnel through here so no backend survives its viewer.
    fn stop_video(&mut self) {
        if let Some(mut video) = self.video.take() {
            video.stop();
        }
    }

    pub fn video(&self) -> Option<&MediaVideo> {
        self.video.as_ref()
    }

    pub fn video_mut(&mut self) -> Option<&mut MediaVideo> {
        self.video.as_mut()
    }

    /// Starts or refreshes the video backend for the selected item and
    /// advances its playback clock. Called once per frame before painting.
    pub fn sync(&mut self, net: &NetState, now: Instant) {
        if self.closing {
            self.stop_video();
            return;
        }
        let Some(item) = self.items.get(self.index).cloned() else {
            self.stop_video();
            return;
        };
        if !item.video {
            self.stop_video();
            self.finish_rotation_snap(now);
            return;
        }

        self.refresh_stream_probe(net);
        let cached = net.cached_file(&item.sha256);
        let stream_url = if cached.is_none() && self.streamable() == Some(true) {
            self.stream
                .as_ref()
                .filter(|stream| stream.sha256() == item.sha256)
                .filter(|_| stream_prefix_ready(net, &item))
                .map(|stream| stream.url().to_string())
        } else {
            None
        };

        let source = match (cached.as_deref(), stream_url.as_deref()) {
            (Some(path), _) => Some(video_backend::Source::File(path)),
            (None, Some(url)) => Some(video_backend::Source::Url(url)),
            // The embedded preview stays visible until the stream can start
            // or the download completes.
            (None, None) => None,
        };
        let Some(source) = source else {
            self.stop_video();
            return;
        };

        let replace = self.video.as_ref().is_none_or(|video| {
            // A streamed player is replaced by the cached file so seeking no
            // longer depends on the loopback server.
            video.sha256 != item.sha256 || (video.streamed && cached.is_some())
        });
        if replace {
            // Keep the clock when the download completes under a playing
            // stream; restarting from zero would look like a glitch.
            let carry = self
                .video
                .as_ref()
                .filter(|video| video.streamed && cached.is_some())
                .map(|video| (video.position, video.playing, video.muted));
            self.stop_video();
            let mut video = MediaVideo::new(&item, source);
            if let Some((position, playing, muted)) = carry {
                video.position = position;
                video.muted = muted;
                if muted {
                    video.backend.set_muted(true, position, false);
                }
                if playing {
                    video.play(now);
                }
            }
            self.video = Some(video);
            // A fresh player starts with its controls on screen; the auto-hide
            // deadline takes over from the first pointer activity.
            self.video_controls_until = Some(now + VIDEO_CONTROLS_IDLE);
        }
        if let Some(video) = self.video.as_mut() {
            video.sync(now);
            #[cfg(target_os = "android")]
            video.ensure_surface(self.media_rect.get());
        }
    }

    /// Ensures a loopback stream exists for a video that is still
    /// downloading. Called when the viewer opens and after every page step;
    /// the download itself keeps running.
    pub fn ensure_stream(&mut self, net: &Arc<NetState>) {
        let Some(item) = self.current().cloned() else {
            return;
        };
        if !item.video || net.cached_file(&item.sha256).is_some() {
            self.stream = None;
            return;
        }
        if self
            .stream
            .as_ref()
            .is_some_and(|stream| stream.sha256() == item.sha256)
        {
            return;
        }
        self.stream = None;
        let Some(total) = item.size else {
            return;
        };
        self.stream = StreamSession::open(
            net.clone(),
            item.server_index,
            &item.sha256,
            total,
            &item.name,
        );
    }

    /// Probes the container head once enough bytes arrived. `Some(false)`
    /// tells the user the video cannot play until it is fully downloaded.
    fn refresh_stream_probe(&mut self, net: &NetState) {
        let Some(item) = self.items.get(self.index) else {
            return;
        };
        if net.cached_file(&item.sha256).is_some() {
            self.stream_probe = None;
            return;
        }
        let Some(status) = net.stream_status(item.server_index, &item.sha256) else {
            return;
        };
        if let Some(probe) = self.stream_probe.as_ref()
            && probe.sha256 == item.sha256
            && (probe.streamable.is_some() || status.prefix < probe.prefix + PROBE_RETRY_BYTES)
        {
            return;
        }
        if status.prefix < 8 {
            return;
        }
        let limit = status.prefix.min(PROBE_BYTES);
        let Some(head) = stream::read_head(&status.path, limit) else {
            return;
        };
        // The probe never reads past `PROBE_BYTES`. If the index is still not
        // found there, it sits behind the media data or is unusually large;
        // either way the file cannot start until it is complete.
        let streamable = match stream::streamable_head(&head) {
            Some(value) => Some(value),
            None if status.prefix >= PROBE_BYTES => Some(false),
            None => None,
        };
        self.stream_probe = Some(StreamProbe {
            sha256: item.sha256.clone(),
            prefix: status.prefix,
            streamable,
        });
    }

    /// Picks the raster the cache is missing, if any. Pure: it never decodes,
    /// reads files or blocks, so it is cheap to call from a gesture or a tick.
    pub fn plan_rotation(&self, now: Instant) -> Option<transform::RotationTarget> {
        let item = self.items.get(self.index)?;
        if item.video {
            return None;
        }
        let sha256 = &item.sha256;

        // A twist paints the fractional raster; a settled turn paints the
        // re-encoded quarter-turn image. The twist wins so the gesture stays
        // smooth, and the settled raster is encoded right after the fingers
        // stop.
        let rotating = self.is_rotating();
        let preview_key =
            rotating.then(|| transform::PreviewKey::new(sha256, self.rotation_angle(now)));
        let preview_cached = preview_key.as_ref().is_some_and(|key| {
            self.preview_image
                .as_ref()
                .is_some_and(|(cached, _)| cached.matches(key))
        });
        if let Some(key) = preview_key.filter(|_| !preview_cached) {
            return Some(transform::RotationTarget::Preview(key));
        }

        let quarter_key = (self.turns != 0).then(|| transform::QuarterKey::new(sha256, self.turns));
        let quarter_cached = quarter_key.as_ref().is_some_and(|key| {
            self.rotated
                .as_ref()
                .is_some_and(|(cached, _)| cached.matches(key))
        });
        quarter_key
            .filter(|_| !quarter_cached)
            .map(transform::RotationTarget::Quarter)
    }

    /// Builds the next background rotation job when the raster cache cannot
    /// paint the current state. The caller runs it on the background executor
    /// and hands the result back through [`Self::apply_rotation_result`]; while
    /// the job runs the last good raster stays on screen, so neither the twist
    /// nor the settle ever blocks the UI thread.
    pub fn prepare_rotation_job(
        &mut self,
        net: &NetState,
        now: Instant,
    ) -> Option<transform::RotationJob> {
        if self.rotation_job.is_some() {
            return None;
        }
        let target = self.plan_rotation(now)?;
        let item = self.items.get(self.index)?;
        let sha256 = item.sha256.clone();
        let image = transform::photo_image(net, item)?;
        let source = self
            .preview_source
            .as_ref()
            .filter(|(sha, _)| sha == &sha256)
            .map(|(_, source)| Arc::clone(source));
        self.rotation_token += 1;
        let token = self.rotation_token;
        self.rotation_job = Some(token);
        Some(transform::RotationJob {
            token,
            target,
            image,
            source,
        })
    }

    /// Applies a finished background job. Results of a job that a page step or
    /// a newer request replaced are dropped.
    pub fn apply_rotation_result(&mut self, result: transform::RotationResult) {
        if self.rotation_job != Some(result.token) {
            return;
        }
        self.rotation_job = None;
        let Some(item) = self.items.get(self.index) else {
            return;
        };
        match result.target {
            transform::RotationTarget::Preview(key) => {
                if key.sha256 != item.sha256 {
                    return;
                }
                if let Some(source) = result.source {
                    self.preview_source = Some((key.sha256.clone(), source));
                }
                if let Some(image) = result.image {
                    self.preview_image = Some((key, image));
                }
            }
            transform::RotationTarget::Quarter(key) => {
                if key.sha256 != item.sha256 || key.turns != self.turns {
                    return;
                }
                if let Some(image) = result.image {
                    self.rotated = Some((key, image));
                    // The settled raster is sharper than the gesture preview.
                    self.preview_image = None;
                }
            }
        }
    }
}

/// True once enough of the file exists to start the player without a long
/// block inside `prepare()`.
fn stream_prefix_ready(net: &NetState, item: &MediaItem) -> bool {
    let Some(total) = item.size else {
        return false;
    };
    net.stream_status(item.server_index, &item.sha256)
        .is_some_and(|status| status.prefix >= total.min(STREAM_START_BYTES))
}

impl Drop for MediaViewer {
    fn drop(&mut self) {
        // Every close path eventually drops the viewer; stop the video here too
        // so no platform player can outlive it.
        self.stop_video();
    }
}

/// Plays one video. The clock is shared, the platform backend only produces
/// frames and sound.
pub struct MediaVideo {
    sha256: String,
    duration: Duration,
    position: Duration,
    playing: bool,
    muted: bool,
    last_tick: Option<Instant>,
    error: Option<String>,
    /// The backend reads the loopback stream rather than a finished file.
    streamed: bool,
    backend: video_backend::Backend,
}

impl MediaVideo {
    fn new(item: &MediaItem, source: video_backend::Source) -> Self {
        let (backend, backend_duration) =
            video_backend::Backend::open(source, item.width, item.height);
        let streamed = matches!(source, video_backend::Source::Url(_));
        let duration = if item.duration_ms > 0 {
            Duration::from_millis(item.duration_ms)
        } else {
            backend_duration.unwrap_or_default()
        };
        Self {
            sha256: item.sha256.clone(),
            duration,
            position: Duration::ZERO,
            playing: false,
            muted: false,
            last_tick: None,
            error: backend.error(),
            streamed,
            backend,
        }
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn position(&self) -> Duration {
        self.position
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn error(&self) -> Option<String> {
        self.error.clone().or_else(|| self.backend.error())
    }

    pub fn frame(&self) -> Option<Arc<Image>> {
        self.backend.frame()
    }

    pub fn play(&mut self, now: Instant) {
        if self.error().is_some() {
            return;
        }
        if !self.duration.is_zero() && self.position >= self.duration {
            self.position = Duration::ZERO;
        }
        match self.backend.play(self.position) {
            Ok(()) => {
                self.playing = true;
                self.last_tick = Some(now);
            }
            Err(err) => {
                self.playing = false;
                self.error = Some(err);
            }
        }
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.last_tick = None;
        self.backend.pause();
    }

    /// Fully stops the platform player. Unlike `pause`, this releases the
    /// decoder and its audio track, so a viewer that closes mid-playback cannot
    /// keep playing sound in the background.
    pub fn stop(&mut self) {
        self.playing = false;
        self.last_tick = None;
        self.backend.stop();
    }

    pub fn toggle(&mut self, now: Instant) {
        if self.playing {
            self.pause();
        } else {
            self.play(now);
        }
    }

    pub fn seek_fraction(&mut self, fraction: f32, now: Instant) {
        if self.duration.is_zero() {
            return;
        }
        let target =
            Duration::from_secs_f32(self.duration.as_secs_f32() * fraction.clamp(0.0, 1.0));
        self.position = target;
        if let Err(err) = self.backend.seek(target, self.playing) {
            self.playing = false;
            self.last_tick = None;
            self.error = Some(err);
        } else if self.playing {
            self.last_tick = Some(now);
        }
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.backend.set_muted(muted, self.position, self.playing);
    }

    pub fn sync(&mut self, now: Instant) {
        if self.playing {
            if let Some(last) = self.last_tick {
                self.position = self
                    .position
                    .saturating_add(now.saturating_duration_since(last));
            }
            self.last_tick = Some(now);

            let ended = self.backend.ended()
                || (!self.duration.is_zero() && self.position >= self.duration);
            if ended {
                if !self.duration.is_zero() {
                    self.position = self.duration;
                }
                self.playing = false;
                self.last_tick = None;
                self.backend.pause();
            }
        }
        self.backend.sync();
    }

    #[cfg(target_os = "android")]
    fn ensure_surface(&mut self, bounds: (f32, f32, f32, f32)) {
        self.backend.ensure_surface(bounds);
    }

    #[cfg(target_os = "android")]
    pub fn surface(&self) -> Option<Arc<gpui_mobile::platform_view::PlatformViewHandle>> {
        self.backend.surface()
    }
}

/// Scrim for viewer chrome floating over photos and video. The RGB comes from
/// the theme's `overlay_scrim` token; `alpha` sets this overlay's opacity.
pub(super) fn scrim(theme: &Theme, alpha: f32) -> Rgba {
    Rgba {
        a: alpha.clamp(0.0, 1.0),
        ..theme.colors.overlay_scrim.rgba()
    }
}

/// Ink that stays readable on [`scrim`].
pub(super) fn scrim_ink(theme: &Theme, alpha: f32) -> Rgba {
    readable_on(scrim(theme, alpha))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewer() -> MediaViewer {
        MediaViewer::new(Vec::new(), 0, Duration::from_millis(160))
    }

    #[test]
    fn wheel_down_advances_to_the_next_item() {
        let mut viewer = viewer();
        assert_eq!(viewer.consume_scroll(-1.0), Some(1));
        assert_eq!(viewer.consume_scroll(1.0), Some(-1));
    }

    #[test]
    fn partial_notches_accumulate() {
        let mut viewer = viewer();
        assert_eq!(viewer.consume_scroll(-0.4), None);
        assert_eq!(viewer.consume_scroll(-0.3), None);
        assert_eq!(viewer.consume_scroll(-0.4), Some(1));
        assert_eq!(viewer.consume_scroll(0.0), None);
    }

    #[test]
    fn navigation_is_suppressed_right_after_a_gesture() {
        let mut viewer = viewer();
        let now = Instant::now();
        viewer.note_gesture(now);
        assert!(!viewer.can_navigate(now), "gesture must block the edge tap");
        assert!(!viewer.can_navigate(now + NAV_SUPPRESS - Duration::from_millis(1)));
        assert!(viewer.can_navigate(now + NAV_SUPPRESS + Duration::from_millis(1)));
    }

    #[test]
    fn a_zoomed_picture_never_navigates() {
        let mut viewer = viewer();
        viewer.zoom_by(2.0);
        assert!(!viewer.can_navigate(Instant::now() + NAV_SUPPRESS * 2));
        viewer.zoom_by(0.5);
        assert_eq!(viewer.zoom(), transform::MIN_ZOOM);
        assert!(viewer.can_navigate(Instant::now() + NAV_SUPPRESS * 2));
    }

    #[test]
    fn video_controls_hide_after_inactivity_and_come_back() {
        let mut viewer = viewer();
        let now = Instant::now();
        assert!(!viewer.video_controls_visible(now));
        assert!(viewer.poke_video_controls(now), "first touch reveals them");
        assert!(viewer.video_controls_visible(now + Duration::from_millis(500)));
        loader_hidden_by_deadline(&viewer, now);

        // Pointer movement while they are visible only pushes the deadline.
        assert!(!viewer.poke_video_controls(now + Duration::from_millis(500)));
        assert!(viewer.video_controls_visible(now + VIDEO_CONTROLS_IDLE));
        loader_hidden_by_deadline(&viewer, now + Duration::from_millis(500));
    }

    fn loader_hidden_by_deadline(viewer: &MediaViewer, touched: Instant) {
        assert!(
            !viewer.video_controls_visible(touched + VIDEO_CONTROLS_IDLE),
            "controls must be gone once the idle window elapsed"
        );
    }

    #[test]
    fn a_result_from_a_replaced_rotation_job_is_dropped() {
        let mut viewer = viewer();
        viewer.rotation_token = 5;
        viewer.rotation_job = Some(5);
        viewer.apply_rotation_result(transform::RotationResult {
            token: 4,
            target: transform::RotationTarget::Preview(transform::PreviewKey::new("abc", 0.5)),
            image: None,
            source: None,
        });
        assert_eq!(
            viewer.rotation_job,
            Some(5),
            "an older job must not clear the request in flight"
        );
        viewer.apply_rotation_result(transform::RotationResult {
            token: 5,
            target: transform::RotationTarget::Preview(transform::PreviewKey::new("abc", 0.5)),
            image: None,
            source: None,
        });
        assert_eq!(viewer.rotation_job, None);
    }

    #[test]
    fn a_rotation_job_is_not_requested_twice() {
        let mut viewer = photo_viewer();
        viewer.twist_by(0.6);
        assert!(viewer.plan_rotation(Instant::now()).is_some());
        viewer.rotation_job = Some(1);
        assert!(
            viewer.plan_rotation(Instant::now()).is_some(),
            "plan still describes the missing raster"
        );
    }

    #[test]
    fn the_raster_cache_skips_a_job_that_is_already_painted() {
        let mut viewer = photo_viewer();
        let now = Instant::now();
        // A settled photo has nothing to render.
        assert_eq!(viewer.plan_rotation(now), None);

        // A twist asks for the fractional raster at its quantized angle.
        viewer.twist_by(0.6);
        let target = viewer.plan_rotation(now).expect("preview target");
        let transform::RotationTarget::Preview(key) = target.clone() else {
            panic!("a twist must request a preview");
        };
        // `prepare_rotation_job` sets the token; emulate it here.
        viewer.rotation_token = 1;
        viewer.rotation_job = Some(1);
        viewer.apply_rotation_result(transform::RotationResult {
            token: 1,
            target: target.clone(),
            image: Some(gradient(20, 20)),
            source: None,
        });
        assert_eq!(
            viewer.plan_rotation(now),
            None,
            "the same quantized angle must hit the cache"
        );

        // The whole angle step is one cache entry; a small nudge still hits.
        assert!(key.matches(&transform::PreviewKey::new("abc", key.angle + 0.01)));

        // Settling on the quarter turn asks for the re-encoded photo, and the
        // settled raster then satisfies the cache.
        viewer.settle_rotation();
        viewer.finish_rotation_snap(Instant::now() + SNAP_DURATION);
        assert_eq!(viewer.turns(), 1);
        let target = viewer.plan_rotation(now).expect("quarter target");
        let transform::RotationTarget::Quarter(key) = target.clone() else {
            panic!("a settled turn must request the quarter raster");
        };
        assert_eq!(key.turns, 1);
        viewer.rotation_token = 2;
        viewer.rotation_job = Some(2);
        viewer.apply_rotation_result(transform::RotationResult {
            token: 2,
            target,
            image: Some(gradient(20, 20)),
            source: None,
        });
        assert_eq!(viewer.plan_rotation(now), None);
    }

    fn photo_viewer() -> MediaViewer {
        let item = MediaItem {
            sha256: "abc".to_string(),
            server_index: 0,
            name: "Фотография".to_string(),
            size: None,
            width: 40,
            height: 20,
            duration_ms: 0,
            video: false,
            preview: None,
        };
        MediaViewer::new(vec![item], 0, Duration::from_millis(160))
    }

    fn gradient(width: u32, height: u32) -> Arc<Image> {
        let mut image = image::RgbaImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgba([(x % 255) as u8, (y % 255) as u8, 90, 255]);
        }
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        Arc::new(Image::from_bytes(gpui::ImageFormat::Png, bytes))
    }

    #[test]
    fn rotating_wraps_and_resets_the_pan() {
        let mut viewer = viewer();
        viewer.rotate_by(1);
        viewer.finish_rotation_snap(Instant::now() + SNAP_DURATION);
        assert_eq!(viewer.turns(), 1);
        viewer.rotate_by(-2);
        viewer.finish_rotation_snap(Instant::now() + SNAP_DURATION);
        assert_eq!(viewer.turns(), 3);
        viewer.rotate_by(1);
        viewer.finish_rotation_snap(Instant::now() + SNAP_DURATION);
        assert_eq!(viewer.turns(), 0);
        assert_eq!(viewer.pan(), (0.0, 0.0));
    }

    #[test]
    fn a_button_turn_eases_to_the_next_quarter() {
        let mut viewer = viewer();
        let start = Instant::now();
        viewer.rotate_by(1);
        assert!(viewer.is_rotating());
        // Mid-animation the photo is between the two quarter turns.
        let angle = viewer.rotation_angle(start);
        assert!(angle < std::f32::consts::FRAC_PI_2, "angle was {angle}");
        viewer.finish_rotation_snap(Instant::now() + SNAP_DURATION);
        assert_eq!(viewer.turns(), 1);
        assert!(!viewer.is_rotating());
    }

    #[test]
    fn a_twist_settles_on_the_nearest_quarter() {
        let mut viewer = viewer();
        // 54° clockwise snaps forwards, 22° would snap back.
        viewer.twist_by(0.6);
        assert!(viewer.is_rotating());
        viewer.settle_rotation();
        viewer.finish_rotation_snap(Instant::now() + SNAP_DURATION);
        assert_eq!(viewer.turns(), 1);
        assert!(!viewer.is_rotating());

        viewer.twist_by(0.25);
        viewer.settle_rotation();
        viewer.finish_rotation_snap(Instant::now() + SNAP_DURATION);
        assert_eq!(viewer.turns(), 1);
    }

    #[test]
    fn a_plain_pinch_does_not_settle_a_rotation() {
        let mut viewer = viewer();
        viewer.settle_rotation();
        assert!(!viewer.is_rotating());
    }

    #[test]
    fn zoom_is_bounded_and_fitted_pictures_cannot_move() {
        let mut viewer = viewer();
        // No picture has been painted yet, so the overhang is zero.
        viewer.zoom_by(10.0);
        assert_eq!(viewer.zoom(), transform::MAX_ZOOM);
        viewer.set_media_rect(0.0, 0.0, 200.0, 100.0);
        viewer.set_viewport(100.0, 100.0);
        viewer.pan_by(1000.0, 1000.0);
        let (x, y) = viewer.pan();
        assert!((x - 350.0).abs() < 0.01, "x was {x}");
        assert!((y - 150.0).abs() < 0.01, "y was {y}");
        viewer.zoom_by(0.001);
        assert_eq!(viewer.zoom(), transform::MIN_ZOOM);
        assert_eq!(viewer.pan(), (0.0, 0.0));
    }
}
