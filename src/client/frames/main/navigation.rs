//! Navigation: server and chat selection, returning to the chat list,
//! history loading/retry, attachment downloads and the settings-drawer swipe.
use gpui::{
    Context, DispatchPhase, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, WeakEntity, Window,
};
use std::time::Instant;
use uuid::Uuid;

use crate::client::config::ClientConfig;
use crate::client::net::NetGlobal;
use crate::client::platform;
use crate::client::widgets::text_edit::TextCursor;

use super::*;

/// Finger travel before a horizontal pan on the chat list starts moving the
/// settings drawer instead of reading as a scroll. Kept short so the drawer
/// follows the finger almost from the start of the gesture.
const DRAWER_SWIPE_SLOP: f32 = 8.0;
/// A pan moves the drawer once its horizontal travel is at least this long
/// relative to the vertical travel. `1.0` accepts diagonal-ish swipes while a
/// clearly vertical list scroll (vertical travel longer than horizontal) keeps
/// scrolling.
const DRAWER_SWIPE_AXIS_RATIO: f32 = 1.0;
/// Released drawer progress at or above which the drawer settles open. Below
/// half lets a short follow-through open the drawer instead of snapping it
/// back, which keeps the gesture feeling controllable.
const DRAWER_SWIPE_SETTLE: f32 = 0.4;

/// A touch pan over the mobile chat list that is driving the settings drawer.
///
/// Touch pans are followed through the axis-locked [`ScrollEvent`] stream they
/// produce, not through [`gpui::TouchDragEvent`]: this GPUI version offers the
/// touch drag only at the contact's first sample, and claiming it there turns
/// every tap and vertical list scroll on the chat list into a drag.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DrawerDrag {
    /// Whether a pan is being tracked, claimed or still inside the slop.
    active: bool,
    /// Finger travel since the pan started, in window pixels.
    travel_x: f32,
    travel_y: f32,
    /// Drawer progress when the pan started, in `0..=1`.
    from: f32,
    /// Finger travel at the moment the drawer started following. `None` while
    /// the pan is inside the slop or was rejected by the axis test.
    claimed_at: Option<f32>,
}

impl DrawerDrag {
    /// True while the finger is actually moving the drawer. The render loop
    /// uses this to keep painting while the drag runs.
    pub(crate) fn is_dragging(&self) -> bool {
        self.claimed_at.is_some()
    }
}

/// Width of the settings drawer panel at `window_width`. The drawer shell and
/// the swipe gesture share this function so finger travel maps onto exactly the
/// distance the panel moves.
pub(crate) fn drawer_width(window_width: f32) -> f32 {
    (window_width * 0.84)
        .clamp(260.0, 360.0)
        .min((window_width - 24.0).max(0.0))
        .max(200.0)
}

/// Whether a pan that has travelled `(dx, dy)` should move the drawer, and in
/// which direction (`true` opens to the right).
fn drawer_swipe_claim(dx: f32, dy: f32) -> Option<bool> {
    if !dx.is_finite() || dx.abs() < DRAWER_SWIPE_SLOP {
        return None;
    }
    if dx.abs() <= dy.abs() * DRAWER_SWIPE_AXIS_RATIO {
        return None;
    }
    Some(dx > 0.0)
}

/// Where a released drawer pan settles: past the tuned threshold the drawer
/// keeps the direction the finger was going, otherwise it returns to its edge.
fn drawer_swipe_settles_open(progress: f32) -> bool {
    progress >= DRAWER_SWIPE_SETTLE
}

/// Registers the window listener that turns a touch pan over `panel` into a
/// drawer drag. Registered from a canvas child of the chat list, so it only
/// exists while the mobile list is mounted. `panel` is `(left, top, width,
/// height)` in window pixels; it reaches the window top because the open
/// drawer also covers the top bar.
pub(crate) fn register_drawer_gesture(
    window: &mut Window,
    view: &WeakEntity<MainView>,
    panel: (f32, f32, f32, f32),
    panel_width: f32,
) {
    let view = view.clone();
    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
        // Capture runs before the list's own bubble handler, so a claimed pan
        // can stop the rows from scrolling.
        if phase != DispatchPhase::Capture || event.source != ScrollSource::Touch {
            return;
        }
        let (dx, dy) = match event.delta {
            ScrollDelta::Pixels(delta) => (f32::from(delta.x), f32::from(delta.y)),
            // Touch pans are always pixel deltas; lines come from wheels.
            ScrollDelta::Lines(_) => return,
        };
        // Every phase is dispatched at the contact's start, which is also where
        // it hit-tested: keep the gesture inside the panel.
        let (left, top, width, height) = panel;
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        if x < left || x > left + width || y < top || y > top + height {
            return;
        }
        let _ = view.update(cx, |view, cx| {
            view.handle_drawer_pan(event.touch_phase, dx, dy, panel_width, window, cx);
        });
    });
}

impl MainView {
    /// Marks a server as selected and returns to the chat list.
    pub fn select_server(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_server = Some(index);
        self.remember_server(cx);
        self.media_viewer = None;
        self.begin_server_settings_close();
        cx.notify();
    }

    /// Persists the active server's address so the next launch reopens it
    /// instead of the first entry. Selection changes are rare, so the config is
    /// written right away rather than relying on the quit hook (Android can kill
    /// the process without one).
    pub(super) fn remember_server(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.selected_server else {
            return;
        };
        let config = cx.global_mut::<ClientConfig>();
        let address = config.servers.get(index).map(|server| server.address());
        if config.last_server == address {
            return;
        }
        config.last_server = address;
        if let Err(err) = config.save() {
            eprintln!("tamuco: failed to save config: {err}");
        }
    }

    /// The server whose chats should be shown: the selected one, or the first
    /// configured server.
    pub fn active_server_index(&self, config: &ClientConfig) -> Option<usize> {
        self.selected_server
            .filter(|index| *index < config.servers.len())
            .or_else(|| (!config.servers.is_empty()).then_some(0))
    }

    /// Feeds one step of a touch pan over the chat list into the settings
    /// drawer: a rightward pan pulls the closed drawer in from the left, a
    /// leftward pan pushes the open drawer back out.
    pub(super) fn handle_drawer_pan(
        &mut self,
        phase: TouchPhase,
        dx: f32,
        dy: f32,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match phase {
            TouchPhase::Started => {
                // A dialog or the chat pane above the list owns this touch.
                if self.has_open_overlay() || self.selected_chat.is_some() {
                    self.drawer_drag = DrawerDrag::default();
                    return;
                }
                self.drawer_drag = DrawerDrag {
                    active: true,
                    travel_x: dx,
                    travel_y: dy,
                    from: self.menu_anim.value(Instant::now()).clamp(0.0, 1.0),
                    claimed_at: None,
                };
                self.advance_drawer_drag(panel_width, window, cx);
            }
            TouchPhase::Moved => {
                if !self.drawer_drag.active {
                    return;
                }
                self.drawer_drag.travel_x += dx;
                self.drawer_drag.travel_y += dy;
                self.advance_drawer_drag(panel_width, window, cx);
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                // A fast flick can cross the slop only on its release sample.
                if phase == TouchPhase::Ended && self.drawer_drag.active {
                    self.drawer_drag.travel_x += dx;
                    self.drawer_drag.travel_y += dy;
                    self.advance_drawer_drag(panel_width, window, cx);
                }
                let claimed = self.drawer_drag.is_dragging();
                self.drawer_drag = DrawerDrag::default();
                if claimed {
                    // Settle through the shared slide tween, so the tail of
                    // the motion matches the tap path exactly.
                    let open = drawer_swipe_settles_open(self.menu_anim.value(Instant::now()));
                    self.set_menu_open(open);
                    if open {
                        crate::client::update::recheck_if_installing();
                    }
                    cx.notify();
                }
            }
        }
    }

    /// Claims the pan once it clears the slop and moves the drawer with the
    /// finger. An unclaimed pan keeps scrolling the list as before.
    fn advance_drawer_drag(
        &mut self,
        panel_width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if panel_width <= 0.0 {
            self.drawer_drag = DrawerDrag::default();
            return;
        }
        if self.drawer_drag.claimed_at.is_none() {
            let Some(opening) =
                drawer_swipe_claim(self.drawer_drag.travel_x, self.drawer_drag.travel_y)
            else {
                return;
            };
            // Only a pan that can move the drawer claims the touch: leftward
            // on the closed drawer is a list scroll, not a close. Keep
            // following the pan instead of dropping it, so a finger that
            // reverses inside the same gesture can still move the drawer.
            let movable = if opening {
                self.drawer_drag.from < 1.0
            } else {
                self.drawer_drag.from > 0.0
            };
            if !movable {
                return;
            }
            self.drawer_drag.claimed_at = Some(self.drawer_drag.travel_x);
            // Claim the touch so the rows do not scroll under the drawer; the
            // listener runs in the capture phase, so this also skips the
            // list's bubble scroll handler for the rest of the gesture.
            window.prevent_default();
            cx.stop_propagation();
        }
        let claimed_at = self
            .drawer_drag
            .claimed_at
            .unwrap_or(self.drawer_drag.travel_x);
        let progress =
            self.drawer_drag.from + (self.drawer_drag.travel_x - claimed_at) / panel_width;
        self.menu_anim.set(progress.clamp(0.0, 1.0));
        cx.notify();
    }

    pub fn select_chat(&mut self, chat: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let from_list = self.selected_chat.is_none();
        if self.selected_chat != Some(chat) {
            self.message_draft.clear();
            self.message_formatting.clear();
            self.message_cursor = TextCursor::default();
            self.message_attachments.clear();
            self.message_error = None;
            self.media_viewer = None;
            self.stop_audio();
        }
        // Desktop has no software keyboard: keep typing routed to the message
        // field as soon as a chat is opened. On mobile the user taps the field
        // first so the IME does not pop up by itself.
        self.message_focused = cfg!(feature = "desktop");
        self.selected_chat = Some(chat);
        self.begin_chat_open(from_list);
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// Leaves the active mobile chat and returns to the chat list. The selected
    /// chat is kept until the slide-out animation finishes.
    pub fn back_to_chat_list(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.message_draft.clear();
        self.message_formatting.clear();
        self.message_cursor = TextCursor::default();
        self.message_attachments.clear();
        self.message_error = None;
        self.message_focused = false;
        self.media_viewer = None;
        self.stop_audio();
        self.begin_chat_close();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn focus_message_input(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.message_focused = true;
        self.focus_text_input(window, cx);
    }

    pub fn load_older_history(&mut self, cx: &mut Context<Self>) -> bool {
        let config = cx.global::<ClientConfig>().clone();
        let Some(server_index) = self.active_server_index(&config) else {
            return false;
        };
        let Some(chat) = self.selected_chat else {
            return false;
        };
        let net = cx.global::<NetGlobal>().net.clone();
        net.request_older_history(server_index, chat)
    }

    pub fn retry_history(&mut self, cx: &mut Context<Self>) {
        let config = cx.global::<ClientConfig>().clone();
        let Some(server_index) = self.active_server_index(&config) else {
            return;
        };
        let Some(chat) = self.selected_chat else {
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();
        if net.retry_history(server_index, chat) {
            cx.notify();
        }
    }

    /// Downloads an attachment, or reveals it in the file manager when it is
    /// already cached.
    pub fn attachment_clicked(
        &mut self,
        server_index: Option<usize>,
        sha256: &str,
        size: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(server_index) = server_index else {
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();
        if let Some(path) = net.cached_file(sha256) {
            platform::reveal_file(&path);
            return;
        }
        if net.is_downloading(server_index, sha256) {
            return;
        }
        net.queue_download_sized(server_index, sha256, size);
        if let Some(error) = net.download_error(server_index, sha256) {
            self.message_error = Some(format!("скачивание: {error}"));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taps_and_vertical_pans_never_claim_the_drawer() {
        assert_eq!(drawer_swipe_claim(0.0, 0.0), None);
        // Just inside the (shortened) slop.
        assert_eq!(drawer_swipe_claim(7.9, 0.0), None);
        assert_eq!(drawer_swipe_claim(-7.0, 2.0), None);
        // A clearly vertical list scroll: vertical travel beats horizontal.
        assert_eq!(drawer_swipe_claim(4.0, 20.0), None);
        assert_eq!(drawer_swipe_claim(-14.0, 16.0), None);
        // Exactly 45 degrees is still treated as a scroll.
        assert_eq!(drawer_swipe_claim(10.0, 10.0), None);
    }

    #[test]
    fn horizontal_pans_past_the_slop_report_their_direction() {
        // The shortened slop makes the drawer follow well before the old
        // 12 px threshold.
        assert_eq!(drawer_swipe_claim(8.0, 0.0), Some(true));
        assert_eq!(drawer_swipe_claim(10.0, 2.0), Some(true));
        // A diagonal-ish pan now counts as a drawer swipe.
        assert_eq!(drawer_swipe_claim(10.0, 6.0), Some(true));
        assert_eq!(drawer_swipe_claim(-10.0, 6.0), Some(false));
        assert_eq!(drawer_swipe_claim(40.0, 2.0), Some(true));
        assert_eq!(drawer_swipe_claim(-40.0, 2.0), Some(false));
        // A released flick that only shows its travel on the last sample.
        assert_eq!(drawer_swipe_claim(-60.0, 0.0), Some(false));
    }

    #[test]
    fn a_released_pan_settles_to_the_nearer_edge() {
        assert!(!drawer_swipe_settles_open(0.0));
        assert!(!drawer_swipe_settles_open(0.39));
        // A short follow-through past the new threshold keeps the drawer open
        // instead of snapping it back.
        assert!(drawer_swipe_settles_open(0.4));
        assert!(drawer_swipe_settles_open(1.0));
    }

    #[test]
    fn the_drawer_width_matches_the_panel_geometry() {
        // Phone width: 84% of the window, clamped to the 260 px floor.
        assert!((drawer_width(393.0) - 330.12).abs() < 0.01);
        // A narrow window never lets the panel reach the right edge.
        assert_eq!(drawer_width(300.0), 260.0);
        assert_eq!(drawer_width(200.0), 200.0);
    }
}
