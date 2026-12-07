//! Fullscreen photo and video viewer for the active chat.
//!
//! Photos reuse the chat's 512 px thumbnail cache and fall back to the preview
//! embedded in the message, so opening the viewer never decodes a multi-megapixel
//! original on the UI thread. Videos play through a platform backend: Android
//! uses the existing `MediaPlayer` platform view, desktop streams decoded frames
//! from `ffmpeg` (with `ffplay` for audio) so no external player window is
//! opened.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Bounds, ClickEvent, Context, Image, ObjectFit, PathBuilder, Pixels, Rgba, StyledImage, Window,
    canvas, div, fill, img, point, prelude::*, px, size,
};

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::audio;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::net::{NetState, PendingMessage};
use crate::client::theme::Theme;
use crate::client::thumbnail;
use crate::protocol::chat::{Attachments, ClientMessage};

/// One photo or video collected from a chat message.
#[derive(Clone)]
pub struct MediaItem {
    pub sha256: String,
    pub server_index: usize,
    pub name: String,
    pub size: Option<u64>,
    pub width: u16,
    pub height: u16,
    pub duration_ms: u64,
    pub video: bool,
    /// JPEG preview embedded in the message, already decoded.
    pub preview: Option<Arc<Image>>,
}

/// Collects photos and videos in message order. Pending (outbox) messages are
/// appended after the confirmed ones, which is the order they will reach the
/// server in.
pub fn collect_media(
    messages: &[ClientMessage],
    pending: &[PendingMessage],
    server_index: usize,
) -> Vec<MediaItem> {
    let mut items = Vec::new();
    for message in messages {
        for attachment in message.attachments.iter() {
            push_attachment(&mut items, attachment, server_index);
        }
    }
    for message in pending {
        for attachment in message.attachments.iter() {
            push_attachment(&mut items, attachment, server_index);
        }
    }
    items
}

fn push_attachment(items: &mut Vec<MediaItem>, attachment: &Attachments, server_index: usize) {
    match attachment {
        Attachments::Photo {
            photo_sha256,
            width,
            height,
            preview,
            preview_width,
            preview_height,
        } => items.push(MediaItem {
            sha256: photo_sha256.clone(),
            server_index,
            name: "Фотография".to_string(),
            size: None,
            width: *width,
            height: *height,
            duration_ms: 0,
            video: false,
            preview: thumbnail::raw_preview(
                photo_sha256,
                &preview[..],
                *preview_width,
                *preview_height,
            ),
        }),
        Attachments::PhotoFile {
            file_sha256,
            name,
            size,
            width,
            height,
            preview,
            ..
        } => items.push(MediaItem {
            sha256: file_sha256.clone(),
            server_index,
            name: name.clone(),
            size: Some(*size),
            width: *width,
            height: *height,
            duration_ms: 0,
            video: false,
            preview: thumbnail::jpeg_preview(file_sha256, preview),
        }),
        Attachments::Video {
            file_sha256,
            name,
            size,
            width,
            height,
            duration_ms,
            preview,
            ..
        } => items.push(MediaItem {
            sha256: file_sha256.clone(),
            server_index,
            name: name.clone(),
            size: Some(*size),
            width: *width,
            height: *height,
            duration_ms: *duration_ms,
            video: true,
            preview: thumbnail::jpeg_preview(file_sha256, preview),
        }),
        // Audio, generic files and URL-only photos do not belong in the viewer.
        Attachments::Audio { .. } | Attachments::File { .. } | Attachments::PhotoUrl { .. } => {}
    }
}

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
        self.anim.is_animating(now)
            || self
                .video
                .as_ref()
                .is_some_and(|video| video.is_playing())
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
        self.video = None;
        true
    }

    pub fn close(&mut self, now: Instant) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.video = None;
        self.anim.animate_to_with(0.0, now, self.spec);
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
            self.video = None;
            return;
        }
        let Some(item) = self.items.get(self.index) else {
            self.video = None;
            return;
        };
        if !item.video {
            self.video = None;
            return;
        }

        let Some(path) = net.cached_file(&item.sha256) else {
            // The embedded preview stays visible until the download finishes.
            self.video = None;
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
        let target = Duration::from_secs_f32(
            self.duration.as_secs_f32() * fraction.clamp(0.0, 1.0),
        );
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
        self.backend
            .set_muted(muted, self.position, self.playing);
    }

    pub fn sync(&mut self, now: Instant) {
        if self.playing {
            if let Some(last) = self.last_tick {
                self.position = self.position.saturating_add(now.saturating_duration_since(last));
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

#[cfg(not(target_os = "android"))]
mod video_backend {
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;

    use gpui::{Image, ImageFormat};

    pub struct Backend {
        path: PathBuf,
        width: u32,
        height: u32,
        frame: Arc<Mutex<Option<Arc<Image>>>>,
        stop: Option<Arc<AtomicBool>>,
        child: Option<Arc<Mutex<Option<Child>>>>,
        thread: Option<JoinHandle<()>>,
        ended: Arc<AtomicBool>,
        audio: Option<Child>,
        muted: bool,
        error: Option<String>,
    }

    impl Backend {
        pub fn open(path: &Path, width: u16, height: u16) -> (Self, Option<Duration>) {
            let (width, height) = target_size(width, height);
            (
                Self {
                    path: path.to_path_buf(),
                    width,
                    height,
                    frame: Arc::new(Mutex::new(None)),
                    stop: None,
                    child: None,
                    thread: None,
                    ended: Arc::new(AtomicBool::new(false)),
                    audio: None,
                    muted: false,
                    error: None,
                },
                None,
            )
        }

        pub fn error(&self) -> Option<String> {
            self.error.clone()
        }

        pub fn frame(&self) -> Option<Arc<Image>> {
            self.frame.lock().ok().and_then(|slot| slot.clone())
        }

        pub fn ended(&self) -> bool {
            self.ended.load(Ordering::Relaxed)
        }

        pub fn play(&mut self, position: Duration) -> Result<(), String> {
            self.stop_frames();
            self.start_frames(position)?;
            self.start_audio(position);
            Ok(())
        }

        pub fn pause(&mut self) {
            self.stop_frames();
            self.stop_audio();
        }

        pub fn seek(&mut self, position: Duration, playing: bool) -> Result<(), String> {
            if playing {
                self.play(position)
            } else {
                self.stop_frames();
                self.stop_audio();
                Ok(())
            }
        }

        pub fn set_muted(&mut self, muted: bool, position: Duration, playing: bool) {
            if self.muted == muted {
                return;
            }
            self.muted = muted;
            if playing {
                self.stop_audio();
                self.start_audio(position);
            }
        }

        pub fn sync(&mut self) {}

        fn start_frames(&mut self, position: Duration) -> Result<(), String> {
            let mut command = Command::new("ffmpeg");
            command
                .arg("-v")
                .arg("error")
                .arg("-nostdin")
                .arg("-re")
                .arg("-ss")
                .arg(format!("{:.3}", position.as_secs_f64()))
                .arg("-i")
                .arg(&self.path)
                .arg("-an")
                .arg("-sn")
                .arg("-vf")
                .arg(format!("scale={}:{}", self.width, self.height))
                .arg("-r")
                .arg("12")
                .arg("-f")
                .arg("rawvideo")
                .arg("-pix_fmt")
                .arg("rgba")
                .arg("-")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            hide_console(&mut command);

            let mut child = command
                .spawn()
                .map_err(|err| format!("ffmpeg недоступен: {err}"))?;
            let Some(stdout) = child.stdout.take() else {
                let _ = child.kill();
                let _ = child.wait();
                return Err("ffmpeg: нет видеопотока".to_string());
            };

            let stop = Arc::new(AtomicBool::new(false));
            let ended = Arc::clone(&self.ended);
            ended.store(false, Ordering::Relaxed);
            let slot = Arc::clone(&self.frame);
            let stop_thread = Arc::clone(&stop);
            let width = self.width;
            let height = self.height;
            *slot.lock().unwrap_or_else(|err| err.into_inner()) = None;

            let thread = std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stdout);
                let frame_len = (width as usize) * (height as usize) * 4;
                while !stop_thread.load(Ordering::Relaxed) {
                    let mut buffer = vec![0u8; frame_len];
                    if reader.read_exact(&mut buffer).is_err() {
                        break;
                    }
                    if let Some(image) = rgba_to_image(buffer, width, height)
                        && let Ok(mut slot) = slot.lock()
                    {
                        *slot = Some(Arc::new(image));
                    }
                }
                ended.store(true, Ordering::Relaxed);
            });

            self.error = None;
            self.stop = Some(stop);
            self.child = Some(Arc::new(Mutex::new(Some(child))));
            self.thread = Some(thread);
            Ok(())
        }

        fn stop_frames(&mut self) {
            if let Some(stop) = self.stop.take() {
                stop.store(true, Ordering::Relaxed);
            }
            if let Some(child) = self.child.take() {
                let mut guard = child.lock().unwrap_or_else(|err| err.into_inner());
                if let Some(mut child) = guard.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }

        fn start_audio(&mut self, position: Duration) {
            self.stop_audio();
            let volume = if self.muted {
                "0".to_string()
            } else {
                "100".to_string()
            };
            let mut command = Command::new("ffplay");
            command
                .arg("-nodisp")
                .arg("-autoexit")
                .arg("-loglevel")
                .arg("error")
                .arg("-vn")
                .arg("-ss")
                .arg(format!("{:.3}", position.as_secs_f64()))
                .arg("-volume")
                .arg(volume)
                .arg("-i")
                .arg(&self.path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            hide_console(&mut command);
            self.audio = command.spawn().ok();
        }

        fn stop_audio(&mut self) {
            if let Some(mut child) = self.audio.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    impl Drop for Backend {
        fn drop(&mut self) {
            self.stop_frames();
            self.stop_audio();
        }
    }

    fn rgba_to_image(buffer: Vec<u8>, width: u32, height: u32) -> Option<Image> {
        let rgba = image::RgbaImage::from_raw(width, height, buffer)?;
        let dynamic = image::DynamicImage::ImageRgba8(rgba);
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82);
        encoder.encode_image(&dynamic).ok()?;
        Some(Image::from_bytes(ImageFormat::Jpeg, jpeg))
    }

    /// Longest decoded side. The viewer does not need more than a few hundred
    /// pixels; keeping the pipe small keeps the background encoder cheap.
    fn target_size(width: u16, height: u16) -> (u32, u32) {
        const MAX_SIDE: f32 = 640.0;
        let source_width = f32::from(width.max(1));
        let source_height = f32::from(height.max(1));
        let scale = (MAX_SIDE / source_width)
            .min(MAX_SIDE / source_height)
            .min(1.0);
        let width = ((source_width * scale).round() as u32).max(2);
        let height = ((source_height * scale).round() as u32).max(2);
        (width - width % 2, height - height % 2)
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
}

#[cfg(target_os = "android")]
mod video_backend {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use gpui::Image;
    use gpui_mobile::packages::video_player::VideoPlayer;
    use gpui_mobile::platform_view::PlatformViewHandle;

    pub struct Backend {
        player: Option<VideoPlayer>,
        surface: Option<Arc<PlatformViewHandle>>,
        /// Rectangle last pushed to the platform view, in logical px. The video
        /// surface is a native view that the compositor re-positions; calling
        /// `show_surface` on every frame makes it chase the GPUI layer and the
        /// two flicker against each other, so only real moves are forwarded.
        applied: Option<(f32, f32, f32, f32)>,
        error: Option<String>,
    }

    impl Backend {
        pub fn open(path: &Path, _width: u16, _height: u16) -> (Self, Option<Duration>) {
            let mut backend = Self {
                player: None,
                surface: None,
                applied: None,
                error: None,
            };
            let mut duration = None;
            match VideoPlayer::new() {
                Ok(player) => match player.set_file_path(&path.to_string_lossy()) {
                    Ok(info) => {
                        if info.duration_ms > 0 {
                            duration = Some(Duration::from_millis(info.duration_ms));
                        }
                        backend.player = Some(player);
                    }
                    Err(err) => backend.error = Some(err),
                },
                Err(err) => backend.error = Some(err),
            }
            (backend, duration)
        }

        pub fn error(&self) -> Option<String> {
            self.error.clone()
        }

        pub fn frame(&self) -> Option<Arc<Image>> {
            None
        }

        pub fn ended(&self) -> bool {
            false
        }

        pub fn play(&mut self, _position: Duration) -> Result<(), String> {
            match self.player.as_ref() {
                Some(player) => player.play(),
                None => Err(self
                    .error
                    .clone()
                    .unwrap_or_else(|| "video player is not available".to_string())),
            }
        }

        pub fn pause(&mut self) {
            if let Some(player) = self.player.as_ref() {
                let _ = player.pause();
            }
        }

        pub fn seek(&mut self, position: Duration, _playing: bool) -> Result<(), String> {
            match self.player.as_ref() {
                Some(player) => player.seek(position.as_millis() as u64),
                None => Err(self
                    .error
                    .clone()
                    .unwrap_or_else(|| "video player is not available".to_string())),
            }
        }

        pub fn set_muted(&mut self, muted: bool, _position: Duration, _playing: bool) {
            if let Some(player) = self.player.as_ref() {
                let _ = player.set_volume(if muted { 0.0 } else { 1.0 });
            }
        }

        pub fn sync(&mut self) {}

        pub fn ensure_surface(&mut self, bounds: (f32, f32, f32, f32)) {
            let Some(player) = self.player.as_mut() else {
                return;
            };
            let (x, y, width, height) = bounds;
            // The viewer starts with an off-screen sentinel rectangle that is
            // replaced during the first paint. Creating the platform view there
            // would place it off-screen for a frame, so wait for real bounds.
            let visible = width > 1.0 && height > 1.0;
            let moved = self.applied.is_none_or(|(ax, ay, aw, ah)| {
                (ax - x).abs() > 0.5
                    || (ay - y).abs() > 0.5
                    || (aw - width).abs() > 0.5
                    || (ah - height).abs() > 0.5
            });
            if visible && moved {
                match player.show_surface(x, y, width, height) {
                    Ok(()) => self.applied = Some(bounds),
                    Err(err) => self.error = Some(err),
                }
            }
            // The handle may only exist now that `show_surface` ran, so always
            // refresh it instead of caching the first `None`.
            self.surface = player.platform_view_handle();
        }

        pub fn surface(&self) -> Option<Arc<PlatformViewHandle>> {
            self.surface.clone()
        }
    }

    impl Drop for Backend {
        fn drop(&mut self) {
            // Dropping the player releases the MediaPlayer; its own `Drop`
            // calls `dispose()`, so calling it here too would double-dispose.
            self.player = None;
            self.surface = None;
        }
    }
}

/// Paints the fullscreen viewer over the whole application root.
pub fn render(
    viewer: &MediaViewer,
    theme: &Theme,
    layout: Layout,
    now: Instant,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let appear = viewer.anim_value(now);
    let Some(item) = viewer.current().cloned() else {
        return div().into_any_element();
    };

    let width = layout.width.max(1.0);
    let height = layout.height.max(1.0);
    let margin = theme.metrics.spacing.max(12.0);
    let arrow = if width < 520.0 { 38.0 } else { 46.0 };
    let side = arrow + margin;
    let top_reserved = theme.metrics.small_font_size * 3.0 + margin;
    let bottom_reserved = if item.video { 92.0 } else { margin };
    let available_width = (width - side * 2.0).max(80.0);
    let available_height = (height - top_reserved - bottom_reserved).max(80.0);

    let aspect_width = f32::from(item.width.max(1));
    let aspect_height = f32::from(item.height.max(1));
    let scale = (available_width / aspect_width).min(available_height / aspect_height);
    let media_width = (aspect_width * scale).max(1.0);
    let media_height = (aspect_height * scale).max(1.0);
    let media_left = (width - media_width) * 0.5;
    let media_top = top_reserved + (available_height - media_height) * 0.5;

    #[cfg(target_os = "android")]
    viewer
        .video_bounds
        .set((media_left, media_top, media_width, media_height));

    let cached = net.cached_file(&item.sha256);
    let video = viewer.video();
    let video_ready = item.video && cached.is_some() && video.is_some();
    let video_error = video.and_then(|video| video.error());
    let controls_enabled = video_ready && video_error.is_none();

    // The Android player renders into its own native view above this layer.
    // Once that view exists it owns the whole rectangle, so the GPUI layer must
    // stay a plain black backdrop: drawing the thumbnail underneath and the
    // surface on top makes the two flicker against each other, and the
    // extension label can leak out from under the playing first frame.
    #[cfg(target_os = "android")]
    let native_surface = video.and_then(|video| video.surface());
    #[cfg(target_os = "android")]
    let surface_owned = native_surface.is_some();
    #[cfg(not(target_os = "android"))]
    let surface_owned = false;

    // Only the thumbnail cache or the embedded preview: never the original.
    // Videos decode their first frame, photos are decoded as stills.
    let image = if surface_owned {
        None
    } else if item.video {
        video
            .and_then(|video| video.frame())
            .or_else(|| {
                cached
                    .as_deref()
                    .and_then(|path| thumbnail::video_chat_image(&item.sha256, path))
            })
            .or_else(|| item.preview.clone())
    } else {
        cached
            .as_deref()
            .and_then(|path| thumbnail::chat_image(&item.sha256, path))
            .or_else(|| item.preview.clone())
    };

    let mut media = div()
        .id("media-viewer-media")
        .absolute()
        .left(px(media_left))
        .top(px(media_top))
        .w(px(media_width))
        .h(px(media_height))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme.metrics.corner_radius))
        .overflow_hidden()
        .bg(gpui::black())
        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.stop_propagation()));

    if let Some(image) = image {
        media = media.child(img(image).object_fit(ObjectFit::Contain).size_full());
    } else if !surface_owned {
        media = media
            .text_size(px(theme.metrics.title_font_size))
            .text_color(theme.colors.text_secondary.rgba())
            .child(thumbnail::extension_label(&item.name));
    }

    #[cfg(target_os = "android")]
    if let Some(handle) = native_surface {
        media = media.child(platform_view_element(handle).size_full());
    }

    // The overlay disappears as soon as the file is cached and the backend has
    // a video for it (on Android the native surface is created by then too).
    let download_label = if item.video && !video_ready {
        let progress = net
            .download_progress(item.server_index, &item.sha256)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        Some(if progress > 0.0 {
            format!("Загрузка видео… {}%", (progress * 100.0).round() as u32)
        } else {
            "Загрузка видео…".to_string()
        })
    } else if let Some(error) = video_error.clone() {
        Some(format!("Видео недоступно: {error}"))
    } else {
        None
    };
    if let Some(label) = download_label {
        media = media.child(
            div()
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .px(px(theme.metrics.small_spacing))
                .py(px(theme.metrics.small_spacing))
                .bg(with_alpha(gpui::black().into(), 0.6))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(label),
        );
    }

    let mut backdrop = div()
        .id("media-viewer-backdrop")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .occlude()
        .bg(Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.90 * appear,
        })
        .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
            view.close_media_viewer(window, cx);
        }))
        .child(media);

    if viewer.index() > 0 {
        backdrop = backdrop.child(arrow_button(
            theme,
            true,
            media_top,
            media_height,
            margin,
            arrow,
            cx,
        ));
    }
    if viewer.index() + 1 < viewer.len() {
        backdrop = backdrop.child(arrow_button(
            theme,
            false,
            media_top,
            media_height,
            margin,
            arrow,
            cx,
        ));
    }

    backdrop = backdrop.child(counter_chip(theme, viewer.index() + 1, viewer.len()));
    backdrop = backdrop.child(close_button(theme, margin, cx));

    if item.video {
        let controls_width = available_width.min(560.0).max(media_width);
        let controls_left = (width - controls_width) * 0.5;
        let controls_top = media_top + media_height + theme.metrics.small_spacing;
        backdrop = backdrop.child(video_controls(
            theme,
            viewer,
            controls_enabled,
            controls_left,
            controls_top,
            controls_width,
            cx,
        ));
    }

    backdrop.into_any_element()
}

fn arrow_button(
    theme: &Theme,
    left: bool,
    media_top: f32,
    media_height: f32,
    margin: f32,
    size_px: f32,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let color = theme.colors.text_primary.rgba();
    let id = if left { "media-prev" } else { "media-next" };
    let top = media_top + (media_height - size_px) * 0.5;
    let base = div()
        .id(id)
        .absolute()
        .top(px(top))
        .w(px(size_px))
        .h(px(size_px))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(with_alpha(gpui::black().into(), 0.55))
        .cursor_pointer()
        .hover(|style| style.bg(with_alpha(gpui::black().into(), 0.75)))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint_chevron(bounds, left, color, window),
            )
            .size(px(size_px * 0.45)),
        );
    // The two navigation handlers have different closure types, so the branch
    // has to pick the whole element rather than an `if` expression argument.
    let button = if left {
        base.left(px(margin))
            .on_click(cx.listener(MainView::media_prev))
    } else {
        base.right(px(margin))
            .on_click(cx.listener(MainView::media_next))
    };
    button.into_any_element()
}

fn counter_chip(theme: &Theme, index: usize, len: usize) -> gpui::AnyElement {
    div()
        .absolute()
        .top(px(theme.metrics.spacing))
        .left(px(0.0))
        .w_full()
        .flex()
        .justify_center()
        .child(
            div()
                .px(px(theme.metrics.small_spacing + 2.0))
                .py(px(3.0))
                .rounded_full()
                .bg(with_alpha(gpui::black().into(), 0.55))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(format!("{index} / {len}")),
        )
        .into_any_element()
}

fn close_button(theme: &Theme, margin: f32, cx: &mut Context<MainView>) -> gpui::AnyElement {
    let color = theme.colors.text_primary.rgba();
    div()
        .id("media-close")
        .absolute()
        .top(px(margin))
        .right(px(margin))
        .size(px(34.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(with_alpha(gpui::black().into(), 0.55))
        .cursor_pointer()
        .hover(|style| style.bg(with_alpha(gpui::black().into(), 0.75)))
        .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            view.close_media_viewer(window, cx);
        }))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint_close(bounds, color, window),
            )
            .size(px(15.0)),
        )
        .into_any_element()
}

fn video_controls(
    theme: &Theme,
    viewer: &MediaViewer,
    enabled: bool,
    left: f32,
    top: f32,
    width: f32,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let video = viewer.video();
    let playing = video.is_some_and(MediaVideo::is_playing);
    let muted = video.is_some_and(MediaVideo::is_muted);
    let duration = video.map(MediaVideo::duration).unwrap_or_default();
    let position = video.map(MediaVideo::position).unwrap_or_default();
    let fraction = if duration.is_zero() {
        0.0
    } else {
        (position.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
    };

    let timeline = timeline_slider(
        theme,
        fraction,
        enabled,
        Rc::clone(&viewer.timeline_bounds),
        cx,
    );
    let time_label = div()
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .child(format!(
            "{} / {}",
            audio::format_time(position),
            audio::format_time(duration)
        ));
    let mut play = icon_button(theme, "media-play", enabled, move |bounds, color, window| {
        paint_play_pause(bounds, playing, color, window)
    });
    let mut mute = icon_button(theme, "media-mute", enabled, move |bounds, color, window| {
        paint_speaker(bounds, muted, color, window)
    });
    if enabled {
        play = play.on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            view.media_toggle_playback(cx);
        }));
        mute = mute.on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            view.media_toggle_mute(cx);
        }));
    }

    div()
        .id("media-controls")
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.stop_propagation()))
        .child(timeline)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .child(play)
                .child(time_label)
                .child(div().flex_1())
                .child(mute),
        )
        .into_any_element()
}

fn icon_button(
    theme: &Theme,
    id: &'static str,
    enabled: bool,
    paint: impl Fn(Bounds<Pixels>, Rgba, &mut Window) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let color = if enabled {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };
    let mut button = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(32.0))
        .rounded_full()
        .bg(if enabled {
            theme.colors.selected.rgba()
        } else {
            with_alpha(theme.colors.selected.rgba(), 0.4)
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint(bounds, color, window),
            )
            .size(px(16.0)),
        );
    if enabled {
        button = button.cursor_pointer();
    }
    button
}

fn timeline_slider(
    theme: &Theme,
    fraction: f32,
    enabled: bool,
    bounds: Rc<Cell<(f32, f32)>>,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let track = with_alpha(theme.colors.text_primary.rgba(), if enabled { 0.3 } else { 0.14 });
    let fill_color = if enabled {
        theme.colors.accent.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };
    let paint_bounds = Rc::clone(&bounds);
    let mut slider = div()
        .id("media-timeline")
        .h(px(20.0))
        .w_full()
        .child(
            canvas(
                |_, _, _| (),
                move |element_bounds, _, window, _| {
                    paint_bounds
                        .set((f32::from(element_bounds.left()), f32::from(element_bounds.size.width)));
                    paint_slider(element_bounds, fraction, track, fill_color, window);
                },
            )
            .size_full(),
        );
    if enabled {
        slider = slider
            .cursor_pointer()
            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                cx.stop_propagation();
                let (left, width) = bounds.get();
                if width > 0.0 {
                    let fraction =
                        ((f32::from(event.position().x) - left) / width).clamp(0.0, 1.0);
                    view.media_seek_fraction(fraction, cx);
                }
            }));
    }
    slider.into_any_element()
}

fn paint_chevron(bounds: Bounds<Pixels>, left: bool, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left_px = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let thickness = px((width * 0.11).max(1.5));
    let (start_x, point_x) = if left {
        (left_px + width * 0.64, left_px + width * 0.34)
    } else {
        (left_px + width * 0.36, left_px + width * 0.66)
    };

    let mut path = PathBuilder::stroke(thickness);
    path.move_to(point(px(start_x), px(top + height * 0.22)));
    path.line_to(point(px(point_x), px(top + height * 0.5)));
    path.line_to(point(px(start_x), px(top + height * 0.78)));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint_close(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let thickness = px((width * 0.12).max(1.5));

    let mut path = PathBuilder::stroke(thickness);
    path.move_to(point(px(left + width * 0.2), px(top + height * 0.2)));
    path.line_to(point(px(left + width * 0.8), px(top + height * 0.8)));
    path.move_to(point(px(left + width * 0.8), px(top + height * 0.2)));
    path.line_to(point(px(left + width * 0.2), px(top + height * 0.8)));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint_play_pause(
    bounds: Bounds<Pixels>,
    playing: bool,
    color: Rgba,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());

    if playing {
        let bar_width = (width * 0.16).max(2.0);
        let bar_height = height * 0.56;
        let bar_top = top + height * 0.22;
        for x in [left + width * 0.30, left + width * 0.54] {
            window.paint_quad(
                fill(
                    Bounds::new(point(px(x), px(bar_top)), size(px(bar_width), px(bar_height))),
                    color,
                )
                .corner_radii(px(1.5)),
            );
        }
    } else {
        let mut path = PathBuilder::fill();
        path.move_to(point(px(left + width * 0.32), px(top + height * 0.20)));
        path.line_to(point(px(left + width * 0.76), px(top + height * 0.50)));
        path.line_to(point(px(left + width * 0.32), px(top + height * 0.80)));
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

fn paint_speaker(bounds: Bounds<Pixels>, muted: bool, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());

    window.paint_quad(fill(
        Bounds::new(
            point(px(left + width * 0.16), px(top + height * 0.40)),
            size(px(width * 0.14), px(height * 0.20)),
        ),
        color,
    ));

    let mut cone = PathBuilder::fill();
    cone.move_to(point(px(left + width * 0.30), px(top + height * 0.36)));
    cone.line_to(point(px(left + width * 0.54), px(top + height * 0.18)));
    cone.line_to(point(px(left + width * 0.54), px(top + height * 0.82)));
    cone.line_to(point(px(left + width * 0.30), px(top + height * 0.64)));
    cone.close();
    if let Ok(path) = cone.build() {
        window.paint_path(path, color);
    }

    let thickness = px((width * 0.09).max(1.4));
    if muted {
        let mut slash = PathBuilder::stroke(thickness);
        slash.move_to(point(px(left + width * 0.62), px(top + height * 0.30)));
        slash.line_to(point(px(left + width * 0.88), px(top + height * 0.70)));
        if let Ok(path) = slash.build() {
            window.paint_path(path, color);
        }
    } else {
        let mut wave = PathBuilder::stroke(thickness);
        wave.move_to(point(px(left + width * 0.64), px(top + height * 0.38)));
        wave.line_to(point(px(left + width * 0.72), px(top + height * 0.50)));
        wave.line_to(point(px(left + width * 0.64), px(top + height * 0.62)));
        wave.move_to(point(px(left + width * 0.76), px(top + height * 0.30)));
        wave.line_to(point(px(left + width * 0.86), px(top + height * 0.50)));
        wave.line_to(point(px(left + width * 0.76), px(top + height * 0.70)));
        if let Ok(path) = wave.build() {
            window.paint_path(path, color);
        }
    }
}

fn paint_slider(
    bounds: Bounds<Pixels>,
    fraction: f32,
    track: Rgba,
    fill_color: Rgba,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    if width <= 0.0 {
        return;
    }
    let y = f32::from(bounds.center().y);
    let height = 4.0;
    let track_bounds = Bounds::new(
        point(px(f32::from(bounds.left())), px(y - height / 2.0)),
        size(px(width), px(height)),
    );
    window.paint_quad(fill(track_bounds, track).corner_radii(px(height / 2.0)));

    let filled = (width * fraction.clamp(0.0, 1.0)).max(0.0);
    if filled > 0.0 {
        let filled_bounds = Bounds::new(
            point(px(f32::from(bounds.left())), px(y - height / 2.0)),
            size(px(filled), px(height)),
        );
        window.paint_quad(fill(filled_bounds, fill_color).corner_radii(px(height / 2.0)));
    }

    let knob = 10.0;
    let knob_x = f32::from(bounds.left()) + width * fraction.clamp(0.0, 1.0) - knob / 2.0;
    let knob_bounds = Bounds::new(
        point(px(knob_x), px(y - knob / 2.0)),
        size(px(knob), px(knob)),
    );
    window.paint_quad(fill(knob_bounds, fill_color).corner_radii(px(knob / 2.0)));
}

fn with_alpha(mut color: Rgba, alpha: f32) -> Rgba {
    color.a = alpha;
    color
}

#[cfg(target_os = "android")]
use gpui_mobile::components::platform_view_element::platform_view_element;
