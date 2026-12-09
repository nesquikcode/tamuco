//! Fullscreen media viewer and inline audio player actions.
use gpui::{Context, KeyDownEvent, PinchEvent, ScrollEvent, Window};
use std::time::{Duration, Instant};

use crate::client::audio::AudioPlayer;
use crate::client::frames::media_viewer;
use crate::client::net::{NetGlobal, NetState};

use super::*;

impl MainView {
    /// Opens the fullscreen viewer on the media attachment `sha256` of the
    /// active chat. The viewer walks every photo and video of that chat in
    /// message order.
    pub fn open_media_viewer(
        &mut self,
        server_index: Option<usize>,
        sha256: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(server_index) = server_index else {
            return;
        };
        let Some(chat) = self.selected_chat else {
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();
        let messages = net.messages(server_index, chat);
        let pending: Vec<_> = net
            .pending_messages(server_index)
            .into_iter()
            .filter(|message| message.chat == chat)
            .collect();
        let items = media_viewer::collect_media(messages.as_slice(), &pending, server_index);
        let Some(index) = items.iter().position(|item| item.sha256 == sha256) else {
            return;
        };

        // The chat audio player and video audio cannot share the process-wide
        // backend.
        self.stop_audio();
        self.context_menu = None;
        self.media_viewer = Some(media_viewer::MediaViewer::new(
            items,
            index,
            OVERLAY_DURATION,
        ));
        self.media_viewer_focus = false;
        self.ensure_current_media_download(cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Shows the previous photo or video.
    pub fn media_prev(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.step_media(-1, cx);
    }

    /// Shows the next photo or video.
    pub fn media_next(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.step_media(1, cx);
    }

    /// Starts or pauses the current video.
    pub fn media_toggle_playback(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        if let Some(video) = self
            .media_viewer
            .as_mut()
            .and_then(|viewer| viewer.video_mut())
        {
            video.toggle(now);
            cx.notify();
        }
    }

    /// Mutes or unmutes the current video.
    pub fn media_toggle_mute(&mut self, cx: &mut Context<Self>) {
        if let Some(video) = self
            .media_viewer
            .as_mut()
            .and_then(|viewer| viewer.video_mut())
        {
            video.set_muted(!video.is_muted());
            cx.notify();
        }
    }

    /// Seeks the current video to a fraction of its duration.
    pub fn media_seek_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let now = Instant::now();
        if let Some(video) = self
            .media_viewer
            .as_mut()
            .and_then(|viewer| viewer.video_mut())
        {
            video.seek_fraction(fraction, now);
            cx.notify();
        }
    }

    /// Starts the closing fade and stops any video process immediately.
    pub fn close_media_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        if let Some(viewer) = self.media_viewer.as_mut() {
            viewer.close(now);
        }
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub(crate) fn step_media(&mut self, delta: isize, cx: &mut Context<Self>) {
        let changed = self
            .media_viewer
            .as_mut()
            .is_some_and(|viewer| viewer.step(delta));
        if !changed {
            return;
        }
        self.ensure_current_media_download(cx);
        cx.notify();
    }

    fn ensure_current_media_download(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self
            .media_viewer
            .as_ref()
            .and_then(|viewer| viewer.current())
            .cloned()
        else {
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();
        if net.cached_file(&item.sha256).is_none()
            && !net.is_downloading(item.server_index, &item.sha256)
        {
            net.queue_download_sized(item.server_index, &item.sha256, item.size);
        }
        // A video that is still downloading is served over a loopback socket
        // so the player can start on the bytes that already exist.
        if let Some(viewer) = self.media_viewer.as_mut() {
            viewer.ensure_stream(&net);
        }
    }

    /// Mutable access to the viewer for the paint pass and its gestures.
    pub(crate) fn media_viewer_mut(&mut self) -> Option<&mut media_viewer::MediaViewer> {
        self.media_viewer.as_mut()
    }

    /// Rotates the current photo by whole clockwise quarter turns.
    pub fn media_rotate(&mut self, delta: isize, cx: &mut Context<Self>) {
        let rotated = self.media_viewer.as_mut().is_some_and(|viewer| {
            if viewer.current().is_some_and(|item| item.video) {
                return false;
            }
            viewer.rotate_by(delta);
            true
        });
        if rotated {
            cx.notify();
        }
    }

    /// Wheel over the viewer: ctrl zooms a photo, a plain wheel steps pages.
    pub fn media_scroll(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let steps = media_viewer::scroll_steps(&event.delta);
        if event.modifiers.control || event.modifiers.platform {
            let zoomed = self.media_viewer.as_mut().is_some_and(|viewer| {
                if viewer.current().is_some_and(|item| item.video) {
                    return false;
                }
                viewer.zoom_by((steps * 0.15).exp());
                true
            });
            if zoomed {
                cx.stop_propagation();
                cx.notify();
            }
            return;
        }
        let page = self
            .media_viewer
            .as_mut()
            .and_then(|viewer| viewer.consume_scroll(steps));
        if let Some(page) = page {
            cx.stop_propagation();
            self.step_media(page, cx);
        }
    }

    /// Two-finger gesture over a photo: pinching zooms, twisting rotates.
    pub fn media_pinch(&mut self, event: &PinchEvent, cx: &mut Context<Self>) {
        let action = media_viewer::pinch_action(event);
        let changed = self.media_viewer.as_mut().is_some_and(|viewer| {
            if viewer.current().is_some_and(|item| item.video) {
                return false;
            }
            match action {
                media_viewer::PinchAction::Zoom(delta) if delta != 0.0 => {
                    viewer.zoom_by((1.0 + delta).clamp(0.1, 4.0));
                    true
                }
                media_viewer::PinchAction::Zoom(_) => false,
                media_viewer::PinchAction::Rotate(turns) => {
                    viewer.twist_by(turns);
                    true
                }
                media_viewer::PinchAction::RotateEnd => {
                    viewer.settle_rotation();
                    true
                }
            }
        });
        if changed {
            cx.stop_propagation();
            cx.notify();
        }
    }

    pub(super) fn sync_media_viewer(&mut self, net: &NetState, now: Instant) {
        if self.selected_chat.is_none()
            || self
                .media_viewer
                .as_ref()
                .is_some_and(|viewer| viewer.finished(now))
        {
            self.media_viewer = None;
            return;
        }
        if let Some(viewer) = self.media_viewer.as_mut() {
            viewer.sync(net, now);
        }
    }

    /// Arrow keys, Escape, Space and M while the viewer is open.
    pub(super) fn media_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
            || event.keystroke.modifiers.platform
            || event.keystroke.modifiers.function
        {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.close_media_viewer(window, cx),
            "left" => self.step_media(-1, cx),
            "right" => self.step_media(1, cx),
            "space" => self.media_toggle_playback(cx),
            "m" => self.media_toggle_mute(cx),
            _ => {}
        }
    }

    /// Starts, pauses, or opens a chat audio attachment.
    pub fn play_audio(
        &mut self,
        server_index: Option<usize>,
        sha256: &str,
        name: &str,
        duration_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(server_index) = server_index else {
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();
        let Some(path) = net.cached_file(sha256) else {
            if !net.is_downloading(server_index, sha256) {
                net.queue_download_sized(server_index, sha256, None);
            }
            self.message_error = net.download_error(server_index, sha256);
            cx.notify();
            return;
        };

        let same = self
            .audio_key
            .as_ref()
            .is_some_and(|(server, digest)| *server == server_index && digest == sha256);
        if same {
            if let Some(player) = self.audio_player.as_mut() {
                if let Err(err) = player.toggle() {
                    self.message_error = Some(format!("аудио: {err}"));
                }
            }
            cx.notify();
            return;
        }

        self.stop_audio();
        let mut player = match AudioPlayer::open(&path, name) {
            Ok(player) => player,
            Err(err) => {
                self.message_error = Some(format!("аудио: {err}"));
                cx.notify();
                return;
            }
        };
        player.set_fallback_duration(Duration::from_millis(duration_ms));
        if let Err(err) = player.play() {
            self.message_error = Some(format!("аудио: {err}"));
            cx.notify();
            return;
        }

        self.message_error = None;
        self.audio_player = Some(player);
        self.audio_key = Some((server_index, sha256.to_string()));
        cx.notify();
    }

    /// Seeks the active player to a fraction of its duration.
    pub fn seek_audio(
        &mut self,
        server_index: Option<usize>,
        fraction: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(server_index) = server_index else {
            return;
        };
        let active = self
            .audio_key
            .as_ref()
            .is_some_and(|(server, _)| *server == server_index);
        if !active {
            return;
        }
        let Some(player) = self.audio_player.as_mut() else {
            return;
        };
        let duration = player.duration().as_secs_f32();
        if duration <= 0.0 {
            return;
        }
        let target = Duration::from_secs_f32(duration * fraction.clamp(0.0, 1.0));
        if let Err(err) = player.seek(target) {
            self.message_error = Some(format!("аудио: {err}"));
        }
        cx.notify();
    }

    pub(super) fn stop_audio(&mut self) {
        self.audio_player = None;
        self.audio_key = None;
    }
}
