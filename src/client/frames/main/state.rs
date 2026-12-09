//! Root-view state: construction, virtualized list synchronization,
//! overlay/slide transitions, and the per-frame sync of server metadata and
//! first-connection recovery prompts.
use gpui::{Context, FollowMode, ListAlignment, ListState, Window, px};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;
use uuid::Uuid;

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::config::ClientConfig;
use crate::client::net::{NetGlobal, NetState, PendingMessage};
use crate::client::plugins::{Command, PluginHost, ServerEvent};
use crate::client::widgets::text_edit::TextCursor;
use crate::protocol::chat::{ClientChat, ClientMessage};

use super::render::refresh_statuses;
use super::*;

impl MainView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        refresh_statuses(cx);

        // Reopen the server that was active when the client last ran; the
        // fallback in `active_server_index` keeps the first entry for a config
        // without a remembered address.
        let selected_server = cx.global::<ClientConfig>().last_server_index();

        // Messages keep the newest rows at the tail. The scroll handler only
        // records that the viewport reached the history control; the next
        // render turns that into a history request, so layout never mutates
        // network state directly.
        let message_list = ListState::new(1, ListAlignment::Top, px(160.0));
        let message_at_top = Rc::new(Cell::new(false));
        {
            let at_top = message_at_top.clone();
            message_list.set_scroll_handler(move |event, _window, _cx| {
                if event.visible_range.start <= 1 {
                    at_top.set(true);
                }
            });
        }

        let view = Self {
            #[cfg(feature = "desktop")]
            compact_window: None,
            server_dialog: None,
            account_dialog: None,
            server_settings_open: false,
            settings_page: None,
            theme_edit: None,
            settings_error: None,
            cache_selection: HashSet::new(),
            cache_server: None,
            cache_kind: None,
            cache_menu_open: false,
            cache_preview: None,
            cache_limit: settings::CACHE_PAGE,
            menu_open: false,
            menu_anim: Tween::new(0.0),
            #[cfg(feature = "debug-overlay")]
            debug_overlay_open: false,
            recovery_server: None,
            recovery_password: String::new(),
            recovery_error: None,
            recovery_focused: false,
            recovery_pending: false,
            selected_server,
            chat_dialog: None,
            selected_chat: None,
            chat_slide: Tween::new(0.0),
            chat_closing: false,
            overlay_anim: Tween::new(0.0),
            closing_anim: Tween::new(1.0),
            closing_overlay: None,
            recovery_request: None,
            message_draft: String::new(),
            message_focused: false,
            message_cursor: TextCursor::default(),
            recovery_cursor: TextCursor::default(),
            edit_target: None,
            context_menu: None,
            message_attachments: Vec::new(),
            message_error: None,
            message_list,
            message_list_chat: None,
            message_list_messages: 0,
            message_list_pending: 0,
            message_list_first: None,
            message_at_top,
            chat_list: ListState::new(0, ListAlignment::Top, px(120.0)),
            chat_list_server: None,
            audio_player: None,
            audio_key: None,
            audio_slider_bounds: Rc::new(Cell::new((0.0, 0.0))),
            media_viewer: None,
            media_viewer_focus: false,
            key_focus: cx.focus_handle(),
            plugins: PluginHost::empty(),
        };

        // The host is built before the first frame, so the network layer gets
        // the loaded plugin ids exactly once here. An empty host publishes an
        // empty list, leaving the handshake unchanged.
        let installed = view.plugins.ids();
        cx.global::<NetGlobal>()
            .net
            .set_installed_plugins(installed);

        view
    }

    /// True while a transition that this view drives is running, i.e. while the
    /// client already paints every vsync and reads fresh net state in `render`.
    pub(super) fn is_animating(&self, now: Instant) -> bool {
        self.menu_anim.is_animating(now)
            || self.overlay_anim.is_animating(now)
            || self.closing_anim.is_animating(now)
            || self.chat_slide.is_animating(now)
            || self
                .media_viewer
                .as_ref()
                .is_some_and(|viewer| viewer.is_animating(now))
    }

    /// Reconciles the virtualized message list with the data this frame will
    /// render. Appending, prepending an older page and switching chats need
    /// different handling because the list caches measured row heights.
    pub(super) fn sync_message_list(
        &mut self,
        chat: Uuid,
        messages: &[ClientMessage],
        pending: &[PendingMessage],
    ) {
        // Item 0 is the history control; messages follow, then the outbox.
        let desired = 1 + messages.len() + pending.len();
        let first = messages.first().map(|message| message.sent_at);

        if self.message_list_chat != Some(chat) {
            self.message_list.reset(desired);
            self.message_list.set_follow_mode(FollowMode::Tail);
            self.message_list_chat = Some(chat);
            self.message_list_messages = messages.len();
            self.message_list_pending = pending.len();
            self.message_list_first = first;
            return;
        }

        // Older history was prepended: insert it right after the history
        // control. `splice` shifts the scroll anchor by the inserted count, so
        // the message the user was reading stays where it is.
        if first != self.message_list_first {
            let prepended = match self.message_list_first {
                Some(old_first) => messages.partition_point(|message| message.sent_at < old_first),
                None => messages.len(),
            };
            if prepended > 0 {
                self.message_list.splice(1..1, prepended);
            }
        }

        let current = self.message_list.item_count();
        if desired > current {
            self.message_list
                .splice(current..current, desired - current);
        } else if desired < current {
            self.message_list.splice(desired..current, 0);
        }

        self.message_list_messages = messages.len();
        self.message_list_pending = pending.len();
        self.message_list_first = first;
    }

    /// Keeps the chat list's cached row count in sync. Rows change height on
    /// their own (last-message subtitle), but the List re-measures whatever is
    /// on screen; only insertions and removals need a splice.
    pub(super) fn sync_chat_list(&mut self, server_index: Option<usize>, chats: &[ClientChat]) {
        let desired = chats.len();
        if self.chat_list_server != server_index {
            self.chat_list.reset(desired);
            self.chat_list_server = server_index;
            return;
        }

        let current = self.chat_list.item_count();
        if desired > current {
            self.chat_list.splice(current..current, desired - current);
        } else if desired < current {
            self.chat_list.splice(desired..current, 0);
        }
    }

    /// Starts or retargets the modal progress toward fully visible. Retargeting
    /// from the current value makes opening another dialog during a close
    /// animation continuous instead of snapping.
    pub(super) fn begin_open_overlay(&mut self) {
        self.closing_overlay = None;
        self.closing_anim.set(1.0);
        self.overlay_anim.animate_to_with(
            1.0,
            Instant::now(),
            AnimationSpec::new(OVERLAY_DURATION, Easing::EaseInOutCubic),
        );
    }

    /// Whether any live overlay page is mounted. A dialog may close while the
    /// servers/settings page below it stays open.
    fn has_open_overlay(&self) -> bool {
        self.server_settings_open
            || self.settings_page.is_some()
            || self.account_dialog.is_some()
            || self.server_dialog.is_some()
            || self.chat_dialog.is_some()
            || self.recovery_request.is_some()
    }

    pub(super) fn start_overlay_close(&mut self, overlay: ClosingOverlay) {
        let now = Instant::now();
        let spec = AnimationSpec::new(OVERLAY_DURATION, Easing::EaseInOutCubic);
        self.closing_overlay = Some(overlay);
        self.closing_anim.set(1.0);
        self.closing_anim.animate_to_with(0.0, now, spec);

        if self.has_open_overlay() {
            // Another page is still open under the fading snapshot: keep it
            // fully visible and clickable.
            self.overlay_anim.animate_to_with(1.0, now, spec);
        } else {
            self.overlay_anim.set(0.0);
        }
    }

    pub(super) fn close_account_overlay(&mut self) {
        if let Some(draft) = self.account_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Account(draft));
        }
    }

    pub(super) fn close_server_overlay(&mut self) {
        if let Some(draft) = self.server_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Server(draft));
        }
    }

    pub(super) fn close_chat_overlay(&mut self) {
        if let Some(draft) = self.chat_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Chat(draft));
        }
    }

    pub(super) fn begin_chat_open(&mut self, from_list: bool) {
        let now = Instant::now();
        if from_list {
            self.chat_slide.set(0.0);
        }
        self.chat_closing = false;
        self.chat_slide.animate_to_with(
            1.0,
            now,
            AnimationSpec::new(SLIDE_DURATION, Easing::EaseInOutCubic),
        );
    }

    pub(super) fn begin_chat_close(&mut self) {
        self.chat_closing = true;
        self.chat_slide.animate_to_with(
            0.0,
            Instant::now(),
            AnimationSpec::new(SLIDE_DURATION, Easing::EaseInOutCubic),
        );
    }

    /// Picks the first server waiting for a recovery password and keeps the
    /// current popup while that server still waits. Runs on every refresh.
    /// Returns `true` when the popup just opened (or switched servers), so the
    /// caller can move keyboard focus to the invisible key anchor.
    /// Replaces placeholder names (`host:port`) with the name reported by the
    /// server. User-edited names never match the address and are left alone.
    pub(super) fn adopt_server_metadata(&mut self, cx: &mut Context<Self>) {
        let net = cx.global::<NetGlobal>().net.clone();

        // Compare against the live config instead of cloning the whole server
        // list: this runs on every frame, and the common case is "nothing to
        // adopt".
        let mut adopted = Vec::new();
        {
            let config = cx.global::<ClientConfig>();
            for (index, server) in config.servers.iter().enumerate() {
                if server.name != server.address() {
                    continue;
                }
                let Some(metadata) = net.metadata(index) else {
                    continue;
                };
                let name = metadata.server_name.trim();
                if name.is_empty() || name == server.name {
                    continue;
                }
                adopted.push((index, name.chars().take(128).collect::<String>()));
            }
        }

        if adopted.is_empty() {
            return;
        }

        let save_result = {
            let config = cx.global_mut::<ClientConfig>();
            for (index, name) in &adopted {
                if let Some(server) = config.servers.get_mut(*index) {
                    if server.name == server.address() {
                        server.name = name.clone();
                    }
                }
            }
            config.save()
        };

        if let Err(err) = save_result {
            eprintln!("tamuco: failed to save adopted server names: {err}");
        }

        for (index, name) in adopted {
            net.rename_server(index, name);
        }
    }

    pub fn sync_recovery(&mut self, net: &NetState) -> bool {
        let requests = net.registration_requests();

        if let Some(index) = self.recovery_server {
            if let Some(request) = requests
                .iter()
                .find(|request| request.server_index == index)
            {
                self.recovery_request = Some(request.clone());
                if request.error.is_some() {
                    self.recovery_pending = false;
                }
                return false;
            }
        }

        match requests.first() {
            Some(request) => {
                if self.recovery_server != Some(request.server_index) {
                    self.recovery_request = Some(request.clone());
                    self.recovery_server = Some(request.server_index);
                    self.recovery_password.clear();
                    self.recovery_error = None;
                    self.recovery_focused = true;
                    self.recovery_pending = false;
                    self.begin_open_overlay();
                    return true;
                }
                self.recovery_request = Some(request.clone());
                false
            }
            None => {
                // Window closed (password submitted or server dropped).
                if self.recovery_server.is_some() {
                    self.recovery_focused = false;
                    crate::client::keyboard::hide_keyboard();
                    if let Some(request) = self.recovery_request.take() {
                        let password = std::mem::take(&mut self.recovery_password);
                        let error = self.recovery_error.take();
                        self.start_overlay_close(ClosingOverlay::Recovery {
                            request,
                            password,
                            error,
                            pending: self.recovery_pending,
                        });
                    }
                }
                self.recovery_server = None;
                self.recovery_password.clear();
                self.recovery_error = None;
                self.recovery_pending = false;
                false
            }
        }
    }

    /// Drains the server plugin packets the network workers queued and applies
    /// the commands the host returns, in order. Runs at the start of every
    /// frame so a notice or composer edit lands before the frame reads the
    /// chats and draft. The net layer caps its own queue, so one drain is
    /// already bounded.
    pub(super) fn sync_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let net = cx.global::<NetGlobal>().net.clone();
        let pushes = net.take_plugin_pushes();
        if pushes.is_empty() {
            return;
        }

        for push in pushes {
            let event = ServerEvent {
                server_index: push.server_index,
                plugin_id: push.plugin_id,
                payload: push.payload,
            };
            let commands = self.plugins.on_server_event(&event);
            for command in commands {
                match command {
                    Command::Notify { text } => self.message_error = Some(text),
                    Command::OpenChat { chat } => {
                        // Only switch to a chat the selected server still knows.
                        let exists = {
                            let config = cx.global::<ClientConfig>();
                            self.active_server_index(config).is_some_and(|index| {
                                net.chats(index).iter().any(|known| known.uuid == chat)
                            })
                        };
                        if exists {
                            self.select_chat(chat, window, cx);
                        }
                    }
                    Command::SetComposerText { chat, text } => {
                        if self.selected_chat == Some(chat) {
                            self.message_draft = text;
                            self.message_cursor = TextCursor::at_end(&self.message_draft);
                        }
                    }
                    Command::SendText { chat, text } => {
                        if self.selected_chat == Some(chat) {
                            self.message_draft = text;
                            self.message_cursor = TextCursor::at_end(&self.message_draft);
                            self.submit_message(window, cx);
                        }
                    }
                    Command::RefreshChats => {}
                }
            }
        }
    }
}
