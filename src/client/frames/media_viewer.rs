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
mod video_backend;

pub use collect::{MediaItem, collect_media};
pub use render::render;

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Image, Rgba};

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::net::NetState;

/// State of the fullscreen viewer while it is mounted.
pub struct MediaViewer {
    items: Vec<MediaItem>,
    index: usize,
    anim: Tween,
    spec: AnimationSpec,
    closing: bool,
    video: Option<MediaVideo>,
    /// Timeline geometry captured during paint and read by its click handler.
    timeline_bounds: Rc<Cell<(f32, f32)>>,
    /// Bounds of the video rectangle, written during paint and used by the
    /// Android platform view on the following frame.
    #[cfg(target_os = "android")]
    video_bounds: Rc<Cell<(f32, f32, f32, f32)>>,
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
            timeline_bounds: Rc::new(Cell::new((0.0, 0.0))),
            #[cfg(target_os = "android")]
            video_bounds: Rc::new(Cell::new((-10000.0, -10000.0, 1.0, 1.0))),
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

    pub fn anim_value(&self, now: Instant) -> f32 {
        self.anim.value(now).clamp(0.0, 1.0)
    }

    pub fn is_animating(&self, now: Instant) -> bool {
        self.anim.is_animating(now) || self.video.as_ref().is_some_and(|video| video.is_playing())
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
        true
    }

    pub fn close(&mut self, now: Instant) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.stop_video();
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

    /// Creates or refreshes the video backend for the selected item and
    /// advances its playback clock. Called once per frame before painting.
    pub fn sync(&mut self, net: &NetState, now: Instant) {
        if self.closing {
            self.stop_video();
            return;
        }
        let Some(item) = self.items.get(self.index) else {
            self.stop_video();
            return;
        };
        if !item.video {
            self.stop_video();
            return;
        }

        let Some(path) = net.cached_file(&item.sha256) else {
            // The embedded preview stays visible until the download finishes.
            self.stop_video();
            return;
        };

        let replace = self
            .video
            .as_ref()
            .is_none_or(|video| video.sha256 != item.sha256);
        if replace {
            self.video = Some(MediaVideo::new(item, &path));
        }
        if let Some(video) = self.video.as_mut() {
            video.sync(now);
            #[cfg(target_os = "android")]
            video.ensure_surface(self.video_bounds.get());
        }
    }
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
    backend: video_backend::Backend,
}

impl MediaVideo {
    fn new(item: &MediaItem, path: &Path) -> Self {
        let (backend, backend_duration) =
            video_backend::Backend::open(path, item.width, item.height);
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

fn with_alpha(mut color: Rgba, alpha: f32) -> Rgba {
    color.a = alpha;
    color
}
