//! Android video backend: playback through the `MediaPlayer` platform view.

use std::sync::Arc;
use std::time::Duration;

use gpui::Image;
use gpui_mobile::packages::video_player::VideoPlayer;
use gpui_mobile::platform_view::PlatformViewHandle;

use super::Source;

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
    pub fn open(source: Source, _width: u16, _height: u16) -> (Self, Option<Duration>) {
        let mut backend = Self {
            player: None,
            surface: None,
            applied: None,
            error: None,
        };
        let mut duration = None;
        match VideoPlayer::new() {
            Ok(player) => {
                let opened = match source {
                    Source::File(path) => player.set_file_path(&path.to_string_lossy()),
                    // A loopback URL while the file downloads; MediaPlayer
                    // blocks on the socket until the requested bytes exist.
                    Source::Url(url) => player.set_url(url),
                };
                match opened {
                    Ok(info) => {
                        if info.duration_ms > 0 {
                            duration = Some(Duration::from_millis(info.duration_ms));
                        }
                        backend.player = Some(player);
                    }
                    Err(err) => backend.error = Some(err),
                }
            }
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

    /// Stops playback, detaches the native surface and releases the
    /// `MediaPlayer`. Dropping the player alone releases it, but this runs
    /// `pause`/`stop`/`release` deterministically: closing the viewer while a
    /// video is playing used to leave its audio running until the process was
    /// killed.
    pub fn stop(&mut self) {
        if let Some(mut player) = self.player.take() {
            let _ = player.pause();
            // `dispose` hides the platform surface through the player's own
            // handle and releases the `MediaPlayer`. Our cached handle is the
            // same `Arc`, so only drop it: calling `dispose` on it as well
            // would hit the view twice.
            let _ = player.dispose();
        }
        self.surface = None;
        self.applied = None;
    }

    pub fn ensure_surface(&mut self, bounds: (f32, f32, f32, f32)) {
        let Some(player) = self.player.as_mut() else {
            return;
        };
        let (x, y, width, height) = bounds;
        // The viewer knows the rectangle only after its first paint, so the
        // bounds are empty until then. Creating the platform view would place
        // it in the corner for a frame, so wait for real bounds.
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
        self.stop();
    }
}
