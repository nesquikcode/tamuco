//! Navigation: server and chat selection, returning to the chat list,
//! history loading/retry and attachment downloads.
use gpui::{Context, Window};
use uuid::Uuid;

use crate::client::config::ClientConfig;
use crate::client::net::NetGlobal;
use crate::client::platform;
use crate::client::widgets::text_edit::TextCursor;

use super::*;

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

    pub fn select_chat(&mut self, chat: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let from_list = self.selected_chat.is_none();
        if self.selected_chat != Some(chat) {
            self.message_draft.clear();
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
