#[cfg(feature = "desktop")]
use gpui::{
    AnyWindowHandle, Bounds, ClickEvent, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions, size,
};
use gpui::{
    AsyncApp, Context, FocusHandle, IntoElement, KeyDownEvent, Render, ScrollEvent, ScrollHandle,
    WeakEntity, Window, div, prelude::*, px,
};
#[cfg(target_os = "android")]
use gpui::{Keystroke, Modifiers};
use sha2::Digest;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::audio::AudioPlayer;
use crate::client::config::{ClientConfig, ServerConfig};
use crate::client::frames::account_dialog::{self, AccountDialogDraft};
use crate::client::frames::chat::{self, AudioUiState, PendingAttachment, SliderBounds};
use crate::client::frames::chat_dialog::{self, ChatCreateDraft};
#[cfg(feature = "desktop")]
use crate::client::frames::compact;
use crate::client::frames::server_dialog::{self, ServerDialogDraft};
use crate::client::frames::{chatlist, recovery_dialog, servers};
use crate::client::layout::{Layout, ShellMode};
use crate::client::net::{ChatCreateRequest, NetGlobal, NetState, RegistrationRequest};
use crate::client::platform;
use crate::client::theme::Theme;
use crate::client::widgets::topbar;
use crate::protocol::MAX_MESSAGE_ATTACHMENTS;
use crate::protocol::chat::{ClientChatMember, SizedContent};

/// Scroll bookkeeping for the open chat. The chat list is rebuilt every
/// frame, so this remembers what the previous frame showed.
struct HistoryAnchor {
    chat: Uuid,
    first_sent_at: Option<u64>,
    count: usize,
}

/// Duration and curve for the mobile chat slide and modal overlays.
const SLIDE_DURATION: Duration = Duration::from_millis(260);
const OVERLAY_DURATION: Duration = Duration::from_millis(180);

/// Snapshot of a dialog that is playing its closing animation. The live dialog
/// state is cleared immediately; this copy is only rendered until the shared
/// overlay tween reaches zero.
enum ClosingOverlay {
    Account(AccountDialogDraft),
    Server(ServerDialogDraft),
    Chat(ChatCreateDraft),
    Recovery {
        request: RegistrationRequest,
        password: String,
        error: Option<String>,
        pending: bool,
    },
}

/// Root view shared by desktop and mobile.
pub struct MainView {
    #[cfg(feature = "desktop")]
    compact_window: Option<AnyWindowHandle>,
    server_dialog: Option<ServerDialogDraft>,
    account_dialog: Option<AccountDialogDraft>,
    /// Server whose first-connection recovery password is being requested.
    recovery_server: Option<usize>,
    recovery_password: String,
    recovery_error: Option<String>,
    /// True while the recovery-password field owns keyboard focus.
    recovery_focused: bool,
    /// True after the password was handed to the worker; blocks double submits.
    recovery_pending: bool,
    /// Mobile server picker under the "Chats" header.
    server_menu_open: bool,
    selected_server: Option<usize>,
    /// Draft of the create-chat dialog while it is open.
    chat_dialog: Option<ChatCreateDraft>,
    /// Chat selected in the list (by UUID).
    selected_chat: Option<Uuid>,
    /// How far the mobile active-chat pane has slid in: 0 = list, 1 = chat.
    chat_slide: Tween,
    /// True while the mobile chat is playing its closing slide. The selected
    /// chat is cleared only after the tween settles.
    chat_closing: bool,
    /// Shared progress for every modal: 0 = hidden, 1 = fully shown.
    overlay_anim: Tween,
    /// Copy of the dialog that is currently animating out.
    closing_overlay: Option<ClosingOverlay>,
    /// Last recovery request shown, kept while its overlay animates out.
    recovery_request: Option<RegistrationRequest>,
    /// Text typed into the active-chat input.
    message_draft: String,
    /// True while the message input owns keyboard focus.
    message_focused: bool,
    /// Files waiting to be sent with the next message. Uploads start as soon
    /// as a file is picked.
    message_attachments: Vec<PendingAttachment>,
    /// Last attachment or send error shown above the input row.
    message_error: Option<String>,
    /// Scroll position of the active chat's message list.
    message_scroll: ScrollHandle,
    /// What the previous frame showed, used to keep the viewport stable when
    /// an older history page is prepended.
    history_anchor: Option<HistoryAnchor>,
    /// One inline audio player at a time; MCI uses a process-wide alias.
    audio_player: Option<AudioPlayer>,
    audio_key: Option<(usize, String)>,
    /// Slider geometry captured during paint and read by the click handler.
    audio_slider_bounds: SliderBounds,
    /// Invisible focus anchor. Keeping focus here routes key events through the
    /// root view without adding a full-window hitbox (which would break
    /// dragging the window by the top bar).
    key_focus: FocusHandle,
}

impl MainView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        refresh_statuses(cx);
        Self {
            #[cfg(feature = "desktop")]
            compact_window: None,
            server_dialog: None,
            account_dialog: None,
            recovery_server: None,
            recovery_password: String::new(),
            recovery_error: None,
            recovery_focused: false,
            recovery_pending: false,
            server_menu_open: false,
            selected_server: None,
            chat_dialog: None,
            selected_chat: None,
            chat_slide: Tween::new(0.0),
            chat_closing: false,
            overlay_anim: Tween::new(0.0),
            closing_overlay: None,
            recovery_request: None,
            message_draft: String::new(),
            message_focused: false,
            message_attachments: Vec::new(),
            message_error: None,
            message_scroll: ScrollHandle::new(),
            history_anchor: None,
            audio_player: None,
            audio_key: None,
            audio_slider_bounds: Rc::new(Cell::new((0.0, 0.0))),
            key_focus: cx.focus_handle(),
        }
    }

    /// Starts or retargets the modal progress toward fully visible. Retargeting
    /// from the current value makes opening another dialog during a close
    /// animation continuous instead of snapping.
    fn begin_open_overlay(&mut self) {
        self.closing_overlay = None;
        self.overlay_anim.animate_to_with(
            1.0,
            Instant::now(),
            AnimationSpec::new(OVERLAY_DURATION, Easing::EaseInOutCubic),
        );
    }

    fn start_overlay_close(&mut self, overlay: ClosingOverlay) {
        self.closing_overlay = Some(overlay);
        self.overlay_anim.animate_to_with(
            0.0,
            Instant::now(),
            AnimationSpec::new(OVERLAY_DURATION, Easing::EaseInOutCubic),
        );
    }

    fn close_account_overlay(&mut self) {
        if let Some(draft) = self.account_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Account(draft));
        }
    }

    fn close_server_overlay(&mut self) {
        if let Some(draft) = self.server_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Server(draft));
        }
    }

    fn close_chat_overlay(&mut self) {
        if let Some(draft) = self.chat_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Chat(draft));
        }
    }

    fn begin_chat_open(&mut self, from_list: bool) {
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

    fn begin_chat_close(&mut self) {
        self.chat_closing = true;
        self.chat_slide.animate_to_with(
            0.0,
            Instant::now(),
            AnimationSpec::new(SLIDE_DURATION, Easing::EaseInOutCubic),
        );
    }

    pub fn open_account_dialog(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let profile = cx.global::<ClientConfig>().profile.clone();
        let mut draft = AccountDialogDraft::new(&profile);
        draft.focused = true;
        self.account_dialog = Some(draft);
        self.server_dialog = None;
        self.server_menu_open = false;
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    pub fn account_dialog_cancel(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_account_overlay();
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    pub fn account_dialog_focus_nickname(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.account_dialog.as_mut() {
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn account_dialog_pick_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let view = cx.entity();
        cx.spawn(async move |_weak, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                if let Some(draft) = view.account_dialog.as_mut() {
                    draft.avatar = Some(path);
                    draft.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn account_dialog_clear_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.account_dialog.as_mut() {
            draft.avatar = None;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn account_dialog_submit(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_account_dialog(window, cx);
    }

    fn submit_account_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.account_dialog.clone() else {
            return;
        };

        let nickname = draft.nickname.trim();
        let profile = crate::client::config::ProfileConfig {
            nickname: (!nickname.is_empty()).then(|| nickname.to_string()),
            avatar: draft.avatar.clone(),
        };
        let save_result = {
            let config = cx.global_mut::<ClientConfig>();
            let previous = config.profile.clone();
            config.profile = profile;
            config.normalize();
            let normalized = config.profile.clone();
            match config.save() {
                Ok(()) => Ok(normalized),
                Err(err) => {
                    config.profile = previous;
                    Err(err)
                }
            }
        };

        let profile = match save_result {
            Ok(profile) => profile,
            Err(err) => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    draft.error = Some(format!("failed to save config: {err}"));
                }
                cx.notify();
                return;
            }
        };

        let net = cx.global::<NetGlobal>().net.clone();
        net.set_global_profile(profile);
        self.close_account_overlay();
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        window.refresh();
        cx.notify();
    }

    pub fn open_server_dialog(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut draft = ServerDialogDraft::new();
        draft.focused = true;
        self.server_dialog = Some(draft);
        self.server_menu_open = false;
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    /// Opens the edit dialog for `index`, pre-filled from the config.
    pub fn open_server_edit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let config = cx.global::<ClientConfig>();
        let Some(server) = config.servers.get(index) else {
            return;
        };
        let mut draft = ServerDialogDraft::edit(index, server);
        draft.focused = true;
        if let Some(error) = cx.global::<NetGlobal>().net.username_error(index) {
            draft.error = Some(format!("Username rejected: {error}"));
        }
        self.server_dialog = Some(draft);
        self.server_menu_open = false;
        self.selected_server = Some(index);
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    /// Marks a server in the rail as selected. Selection is purely visual for
    /// now; chat list filtering will use it once chat packets exist.
    pub fn select_server(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_server = Some(index);
        self.server_menu_open = false;
        cx.notify();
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
            self.message_attachments.clear();
            self.message_error = None;
            self.stop_audio();
            self.history_anchor = None;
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
        self.message_attachments.clear();
        self.message_error = None;
        self.message_focused = false;
        self.stop_audio();
        self.history_anchor = None;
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

    /// Loads the next older history page when the message list is scrolled to
    /// the top. Repeated wheel events are harmless: the network layer ignores
    /// requests while a page is already in flight.
    pub fn message_scrolled(
        &mut self,
        _event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if f32::from(self.message_scroll.offset().y) < -24.0 {
            return;
        }
        if self.load_older_history(cx) {
            cx.notify();
        }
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

    fn stop_audio(&mut self) {
        self.audio_player = None;
        self.audio_key = None;
    }

    pub fn remove_message_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.message_attachments.len() {
            self.message_attachments.remove(index);
            self.message_error = None;
        }
        cx.notify();
    }

    /// Opens the file picker and queues uploads for every selected file.
    pub fn attach_message_file(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_attach = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config).is_some() && self.selected_chat.is_some()
        };
        if !can_attach {
            return;
        }

        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        let view = cx.entity();
        cx.spawn(async move |_weak, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            let _ = view.update(cx, |view, cx| {
                let server_index = {
                    let config = cx.global::<ClientConfig>();
                    view.active_server_index(&config)
                };
                let Some(server_index) = server_index else {
                    return;
                };
                let net = cx.global::<NetGlobal>().net.clone();

                for path in paths {
                    if view.message_attachments.len() >= MAX_MESSAGE_ATTACHMENTS {
                        view.message_error =
                            Some(format!("не больше {MAX_MESSAGE_ATTACHMENTS} файлов"));
                        break;
                    }
                    match chat::pending_attachment(&path) {
                        Ok(attachment) => {
                            if net.queue_upload(
                                server_index,
                                attachment.path.clone(),
                                attachment.sha256.clone(),
                            ) {
                                view.message_attachments.push(attachment);
                                view.message_error = None;
                            } else {
                                view.message_error =
                                    Some("не удалось поставить файл в очередь".to_string());
                            }
                        }
                        Err(err) => view.message_error = Some(err),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn send_message(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_message(window, cx);
    }

    /// Queues the input as a message. Files must be fully uploaded first so a
    /// message never references bytes the server does not have yet.
    fn submit_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.selected_chat else {
            return;
        };
        let text = self.message_draft.trim().to_string();
        if text.is_empty() && self.message_attachments.is_empty() {
            return;
        }

        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let Some(server_index) = server_index else {
            self.message_error = Some("нет активного сервера".to_string());
            cx.notify();
            return;
        };

        let net = cx.global::<NetGlobal>().net.clone();
        if let Some(attachment) = self
            .message_attachments
            .iter()
            .find(|attachment| !net.is_uploaded(server_index, &attachment.sha256))
        {
            let error = net
                .upload_error(server_index, &attachment.sha256)
                .unwrap_or_else(|| "файл ещё загружается".to_string());
            self.message_error = Some(error);
            cx.notify();
            return;
        }

        let attachments = self
            .message_attachments
            .iter()
            .map(|attachment| attachment.attachment.clone())
            .collect::<Vec<_>>();

        net.queue_message(
            server_index,
            chat,
            SizedContent { text },
            Vec::new(),
            attachments,
        );

        self.message_draft.clear();
        self.message_attachments.clear();
        self.message_error = None;
        self.message_focused = false;
        self.message_scroll.scroll_to_bottom();
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Typing in the active-chat input. Enter sends, Escape is reserved.
    fn message_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.message_focused {
            return;
        }
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "backspace" => {
                self.message_draft.pop();
            }
            "enter" | "return" => {
                self.submit_message(window, cx);
                return;
            }
            // The soft keyboard's "done" action is delivered as Escape; treat
            // it like Enter so the IME can submit without a dedicated key.
            "escape" if cfg!(target_os = "android") => {
                self.submit_message(window, cx);
                return;
            }
            "space" => self.push_message_char(' '),
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                for ch in text.chars() {
                    self.push_message_char(ch);
                }
            }
        }

        cx.notify();
    }

    fn push_message_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        if self.message_draft.len() + ch.len_utf8() < crate::protocol::MAX_CHATMESSAGE_SIZE {
            self.message_draft.push(ch);
        }
    }

    /// Opens the create-chat dialog for the active server.
    pub fn open_chat_dialog(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_servers = {
            let config = cx.global::<ClientConfig>();
            !config.servers.is_empty()
        };
        if !has_servers {
            return;
        }
        self.server_menu_open = false;
        let mut draft = ChatCreateDraft::default();
        draft.focused = true;
        self.chat_dialog = Some(draft);
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_cancel(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_chat_overlay();
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    pub fn chat_dialog_focus_name(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.field = chat_dialog::ChatField::Name;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_focus_description(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.field = chat_dialog::ChatField::Description;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_focus_members(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.field = chat_dialog::ChatField::Members;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_add_member(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.chat_dialog.as_mut() else {
            return;
        };
        let raw = draft.members_raw.clone();
        if !raw.trim().is_empty() {
            draft.members.push(chat_dialog::MemberEntry::parse(raw));
        }
        draft.members_raw.clear();
        draft.focused = true;
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_remove_member_value(&mut self, value: String, cx: &mut Context<Self>) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.members.retain(|entry| entry.raw != value);
        }
        cx.notify();
    }

    /// Opens the platform file picker and hashes the chosen avatar file.
    pub fn chat_dialog_pick_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let view = cx.entity();
        cx.spawn(async move |_weak, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let read = std::fs::read(&path);
            let _ = view.update(cx, |view, cx| {
                if let Some(draft) = view.chat_dialog.as_mut() {
                    match read {
                        Ok(bytes) => {
                            let hash = hex_bytes(&sha2::Sha256::digest(&bytes));
                            draft.avatar_path = Some(path);
                            draft.avatar_sha256 = Some(hash);
                            draft.error = None;
                        }
                        Err(err) => {
                            draft.error = Some(format!("could not read avatar file: {err}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn chat_dialog_clear_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.avatar_path = None;
            draft.avatar_sha256 = None;
        }
        cx.notify();
    }

    pub fn chat_dialog_submit(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_chat_dialog(window, cx);
    }

    /// Queues the chat creation. The dialog watches the worker's outcome and
    /// closes on `NewChat` or shows the failure reason.
    fn submit_chat_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.chat_dialog.clone() else {
            return;
        };
        if draft.pending {
            return;
        }

        let name = draft.name.trim();
        if name.is_empty() {
            if let Some(draft) = self.chat_dialog.as_mut() {
                draft.error = Some("enter a chat name".to_string());
            }
            window.focus(&self.key_focus, cx);
            cx.notify();
            return;
        }

        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let Some(server_index) = server_index else {
            if let Some(draft) = self.chat_dialog.as_mut() {
                draft.error = Some("no server configured".to_string());
            }
            cx.notify();
            return;
        };

        let members = draft
            .members
            .iter()
            .map(|entry| ClientChatMember {
                uuid: entry.uuid.unwrap_or_else(Uuid::nil),
                permissions: Default::default(),
                username: entry.username.clone(),
                nickname: None,
                avatar_sha256: None,
            })
            .collect();

        let net = cx.global::<NetGlobal>().net.clone();

        // The server resolves the chat avatar by its hash, so the file must be
        // queued before the creation packet. The session loop sends all
        // pending chunks before `CreateChat`.
        if let (Some(path), Some(sha256)) = (draft.avatar_path.clone(), draft.avatar_sha256.clone())
        {
            if !net.queue_upload(server_index, path, sha256) {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    draft.error = Some("avatar file could not be uploaded".to_string());
                }
                cx.notify();
                return;
            }
        }

        let request = ChatCreateRequest {
            name: name.chars().take(64).collect(),
            unique_name: None,
            description: {
                let description = draft.description.trim();
                (!description.is_empty()).then(|| description.chars().take(1024).collect())
            },
            avatar_sha256: draft.avatar_sha256.clone(),
            members,
        };

        if !net.queue_chat_create(server_index, request) {
            if let Some(draft) = self.chat_dialog.as_mut() {
                draft.error = Some("a chat is already being created".to_string());
            }
            cx.notify();
            return;
        }

        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.pending = true;
            draft.error = None;
        }
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// Opens or closes the mobile server picker.
    pub fn toggle_server_menu(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.server_menu_open = !self.server_menu_open;
        if self.server_menu_open {
            window.focus(&self.key_focus, cx);
        }
        cx.notify();
    }

    pub fn close_server_menu(
        &mut self,
        _event: &gpui::MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.server_menu_open {
            self.server_menu_open = false;
            cx.notify();
        }
    }

    pub fn dialog_cancel(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_server_overlay();
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    pub fn dialog_uuid_new(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog_set_uuid(None);
        cx.notify();
    }

    pub fn dialog_key_new(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog_set_key(None);
        cx.notify();
    }

    pub fn dialog_set_uuid(&mut self, source: Option<usize>) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.uuid_reuse = source;
            draft.error = None;
        }
    }

    pub fn dialog_set_key(&mut self, source: Option<usize>) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.key_pin = source;
            draft.error = None;
        }
    }

    pub fn dialog_focus_name(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.field = server_dialog::DialogField::Name;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn dialog_focus_address(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.field = server_dialog::DialogField::Address;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn dialog_focus_username(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.field = server_dialog::DialogField::Username;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn dialog_focus_profile_nickname(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.field = server_dialog::DialogField::ProfileNickname;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn dialog_profile_shared(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.profile_separate = false;
            if draft.field == server_dialog::DialogField::ProfileNickname {
                draft.field = server_dialog::DialogField::Username;
            }
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_profile_separate(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.profile_separate = true;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_toggle_advanced(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.advanced_open = !draft.advanced_open;
            if !draft.advanced_open && draft.field == server_dialog::DialogField::ProfileNickname {
                draft.field = server_dialog::DialogField::Username;
            }
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_pick_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let view = cx.entity();
        cx.spawn(async move |_weak, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                if let Some(draft) = view.server_dialog.as_mut() {
                    draft.profile_avatar = Some(path);
                    draft.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn dialog_clear_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.profile_avatar = None;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_toggle_auto_connect(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.auto_connect = !draft.auto_connect;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_toggle_clear_pin(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.clear_pin = !draft.clear_pin;
            draft.error = None;
        }
        cx.notify();
    }

    /// Routes keyboard input to the recovery popup first, then to the
    /// add-server dialog while one of them is open.
    /// Android only: the software keyboard delivers text asynchronously
    /// (see `mobile::take_ime_text`). Route it through the same key handling
    /// as a hardware keyboard by synthesizing [`KeyDownEvent`]s.
    /// "\x08" from the IME means backspace; a newline means the IME's "done"
    /// action commits the field (mapped to Enter).
    #[cfg(target_os = "android")]
    fn drain_android_text_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inputs = crate::client::mobile::take_ime_text();
        if inputs.is_empty() {
            return;
        }
        for text in inputs {
            for ch in text.chars() {
                let (key, key_char) = match ch {
                    '\u{8}' => ("backspace", None),
                    '\n' => ("enter", None),
                    ' ' => ("space", Some(ch.to_string())),
                    c if c.is_control() => continue,
                    c => ("", Some(c.to_string())),
                };
                let event = KeyDownEvent {
                    keystroke: Keystroke {
                        key: key.to_string(),
                        key_char,
                        modifiers: Modifiers::default(),
                    },
                    is_held: false,
                    prefer_character_input: true,
                };
                self.root_key(&event, window, cx);
            }
        }
    }

    pub fn root_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.recovery_server.is_some() {
            self.recovery_key(event, window, cx);
            return;
        }
        if self.account_dialog.is_some() {
            self.account_dialog_key(event, window, cx);
            return;
        }
        if self.server_dialog.is_some() {
            self.dialog_key(event, window, cx);
            return;
        }
        if self.chat_dialog.is_some() {
            self.chat_dialog_key(event, window, cx);
            return;
        }
        if self.server_menu_open && event.keystroke.key.as_str() == "escape" {
            self.server_menu_open = false;
            cx.notify();
            return;
        }
        if self.selected_chat.is_some() {
            self.message_key(event, window, cx);
        }
    }

    /// Picks the first server waiting for a recovery password and keeps the
    /// current popup while that server still waits. Runs on every refresh.
    /// Returns `true` when the popup just opened (or switched servers), so the
    /// caller can move keyboard focus to the invisible key anchor.
    /// Replaces placeholder names (`host:port`) with the name reported by the
    /// server. User-edited names never match the address and are left alone.
    fn adopt_server_metadata(&mut self, cx: &mut Context<Self>) {
        let net = cx.global::<NetGlobal>().net.clone();
        let servers = cx.global::<ClientConfig>().servers.clone();

        let mut adopted = Vec::new();
        for (index, server) in servers.iter().enumerate() {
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

    /// Focuses the invisible key anchor and opens the software keyboard.
    ///
    /// Tapping an input must always *show* the IME. Toggling would close an
    /// already visible keyboard, and a local "shown" flag goes stale as soon
    /// as the user hides the IME with the system back button.
    fn focus_text_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::show_keyboard();
        cx.notify();
    }

    /// Drops focus from every input and hides the software keyboard. Bound to
    /// taps outside a field, both in dialogs and in the chat pane.
    pub fn dismiss_text_input(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recovery_focused = false;
        self.message_focused = false;
        if let Some(draft) = self.account_dialog.as_mut() {
            draft.focused = false;
        }
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.focused = false;
        }
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.focused = false;
        }
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Tap on the recovery-password field: focus it and open the keyboard.
    pub fn focus_recovery_input(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recovery_focused = true;
        self.focus_text_input(window, cx);
    }

    /// Typing in the recovery-password popup. Escape cannot dismiss it because
    /// the server keeps the connection in `REGISTERING` until `SetRecovery`.
    pub fn recovery_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.recovery_focused {
            return;
        }
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "backspace" => {
                self.recovery_password.pop();
            }
            "enter" | "return" => {
                self.submit_recovery(window, cx);
                return;
            }
            "escape" => return,
            "space" => {
                if self.recovery_password.len() < 1024 {
                    self.recovery_password.push(' ');
                }
            }
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                for ch in text.chars() {
                    if !ch.is_control() && self.recovery_password.len() < 1024 {
                        self.recovery_password.push(ch);
                    }
                }
            }
        }

        self.recovery_error = None;
        cx.notify();
    }

    pub fn submit_recovery_click(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_recovery(window, cx);
    }

    /// Hands the typed password to the server worker, which sends
    /// `SetRecovery` and switches the connection to `FULL`.
    fn submit_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.recovery_server else {
            return;
        };
        if self.recovery_pending {
            return;
        }
        if self.recovery_password.is_empty() {
            self.recovery_error = Some("password must not be empty".to_string());
            cx.notify();
            return;
        }

        let net = cx.global::<NetGlobal>().net.clone();
        net.submit_recovery(index, self.recovery_password.clone());
        self.recovery_pending = true;
        self.recovery_error = None;
        window.refresh();
        cx.notify();
    }

    /// Typing in the account dialog. Enter saves and Escape cancels.
    pub fn account_dialog_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let focused = self
            .account_dialog
            .as_ref()
            .is_some_and(|draft| draft.focused);
        if !focused && keystroke.key.as_str() != "escape" {
            return;
        }
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "backspace" => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    draft.nickname.pop();
                    draft.error = None;
                }
            }
            "enter" | "return" => {
                self.submit_account_dialog(window, cx);
                return;
            }
            "escape" => {
                self.close_account_overlay();
                crate::client::keyboard::hide_keyboard();
                cx.notify();
                return;
            }
            "space" => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    if draft.nickname.chars().count() < 64 {
                        draft.nickname.push(' ');
                    }
                }
            }
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                let Some(draft) = self.account_dialog.as_mut() else {
                    return;
                };
                for ch in text.chars() {
                    if !ch.is_control() && draft.nickname.chars().count() < 64 {
                        draft.nickname.push(ch);
                    }
                }
            }
        }

        cx.notify();
    }

    /// Typing in the server dialog. Tab switches between name and address;
    /// Enter submits and Escape cancels.
    pub fn dialog_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let focused = self
            .server_dialog
            .as_ref()
            .is_some_and(|draft| draft.focused);
        if !focused && keystroke.key.as_str() != "escape" {
            return;
        }
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "tab" => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.cycle_field();
                    draft.error = None;
                }
            }
            "backspace" => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    match draft.field {
                        server_dialog::DialogField::Name => {
                            draft.name.pop();
                        }
                        server_dialog::DialogField::Address => {
                            draft.host_port.pop();
                        }
                        server_dialog::DialogField::Username => {
                            draft.username.pop();
                        }
                        server_dialog::DialogField::ProfileNickname => {
                            draft.profile_nickname.pop();
                        }
                    }
                }
            }
            "enter" | "return" => {
                self.submit_server_dialog(window, cx);
                return;
            }
            "escape" => {
                self.close_server_overlay();
                crate::client::keyboard::hide_keyboard();
                cx.notify();
                return;
            }
            "space" => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    match draft.field {
                        server_dialog::DialogField::Name if draft.name.len() < 128 => {
                            draft.name.push(' ');
                        }
                        server_dialog::DialogField::ProfileNickname
                            if draft.profile_nickname.len()
                                < crate::protocol::MAX_NICKNAME_SIZE =>
                        {
                            draft.profile_nickname.push(' ');
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                let Some(draft) = self.server_dialog.as_mut() else {
                    return;
                };
                match draft.field {
                    server_dialog::DialogField::Name => {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.name.len() < 128 {
                                draft.name.push(ch);
                            }
                        }
                    }
                    server_dialog::DialogField::Address => {
                        for ch in text.chars() {
                            if ch.is_ascii_alphanumeric()
                                || matches!(ch, '.' | ':' | '-' | '_' | '[' | ']')
                            {
                                draft.host_port.push(ch);
                            }
                        }
                    }
                    server_dialog::DialogField::Username => {
                        for ch in text.chars() {
                            if (ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
                                && draft.username.len() < crate::protocol::MAX_USERNAME_SIZE
                            {
                                draft.username.push(ch);
                            }
                        }
                    }
                    server_dialog::DialogField::ProfileNickname => {
                        for ch in text.chars() {
                            if !ch.is_control()
                                && draft.profile_nickname.chars().count()
                                    < crate::protocol::MAX_NICKNAME_SIZE
                            {
                                draft.profile_nickname.push(ch);
                            }
                        }
                    }
                }
            }
        }

        cx.notify();
    }

    /// Typing in the create-chat dialog. Tab cycles fields, Enter adds a
    /// member (or submits) and Escape cancels.
    pub fn chat_dialog_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let focused = self.chat_dialog.as_ref().is_some_and(|draft| draft.focused);
        if !focused && keystroke.key.as_str() != "escape" {
            return;
        }
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "tab" => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    draft.field = match draft.field {
                        chat_dialog::ChatField::Name => chat_dialog::ChatField::Description,
                        chat_dialog::ChatField::Description => chat_dialog::ChatField::Members,
                        chat_dialog::ChatField::Members => chat_dialog::ChatField::Name,
                    };
                    draft.error = None;
                }
            }
            "backspace" => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    match draft.field {
                        chat_dialog::ChatField::Name => {
                            draft.name.pop();
                        }
                        chat_dialog::ChatField::Description => {
                            draft.description.pop();
                        }
                        chat_dialog::ChatField::Members => {
                            draft.members_raw.pop();
                        }
                    }
                }
            }
            "enter" | "return" => {
                if let Some(draft) = self.chat_dialog.as_ref() {
                    if draft.field == chat_dialog::ChatField::Members
                        && !draft.members_raw.trim().is_empty()
                    {
                        self.chat_dialog_add_member(&gpui::ClickEvent::default(), window, cx);
                        return;
                    }
                }
                self.submit_chat_dialog(window, cx);
                return;
            }
            "escape" => {
                self.close_chat_overlay();
                crate::client::keyboard::hide_keyboard();
                cx.notify();
                return;
            }
            "space" => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    match draft.field {
                        chat_dialog::ChatField::Name if draft.name.chars().count() < 64 => {
                            draft.name.push(' ');
                        }
                        chat_dialog::ChatField::Description
                            if draft.description.chars().count() < 1024 =>
                        {
                            draft.description.push(' ');
                        }
                        chat_dialog::ChatField::Members
                            if draft.members_raw.chars().count() < 256 =>
                        {
                            draft.members_raw.push(' ');
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                let Some(draft) = self.chat_dialog.as_mut() else {
                    return;
                };
                match draft.field {
                    chat_dialog::ChatField::Name => {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.name.chars().count() < 64 {
                                draft.name.push(ch);
                            }
                        }
                    }
                    chat_dialog::ChatField::Description => {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.description.chars().count() < 1024 {
                                draft.description.push(ch);
                            }
                        }
                    }
                    chat_dialog::ChatField::Members => {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.members_raw.chars().count() < 256 {
                                draft.members_raw.push(ch);
                            }
                        }
                    }
                }
            }
        }

        cx.notify();
    }

    /// Watches a submitted creation. A server failure is shown and the dialog
    /// stays open; a `NewChat` closes it.
    fn sync_chat_dialog(&mut self, net: &NetState, server_index: usize) {
        let pending = {
            let Some(draft) = self.chat_dialog.as_ref() else {
                return;
            };
            if !draft.pending {
                return;
            }
            net.pending_chat_create(server_index)
        };

        let error = net.chat_create_error(server_index);
        if let Some(draft) = self.chat_dialog.as_mut() {
            if let Some(error) = error {
                draft.error = Some(error);
                draft.pending = false;
                net.clear_chat_create_error(server_index);
                return;
            }
        }

        if !pending {
            self.close_chat_overlay();
            crate::client::keyboard::hide_keyboard();
        }
    }

    pub fn dialog_submit_click(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_server_dialog(window, cx);
    }

    /// Validates the draft, writes the config and starts or restarts the
    /// connection worker. In edit mode the old entry is restored if saving
    /// fails.
    fn submit_server_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.server_dialog.clone() else {
            return;
        };

        let (host, port) = match server_dialog::parse_host_port(&draft.host_port) {
            Ok(address) => address,
            Err(err) => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.error = Some(err);
                }
                cx.notify();
                return;
            }
        };

        let name = {
            let trimmed = draft.name.trim();
            if trimmed.is_empty() {
                format!("{host}:{port}")
            } else {
                trimmed.chars().take(128).collect()
            }
        };

        let username = match draft.username.trim() {
            "" => None,
            raw => match crate::protocol::validate_username(raw) {
                Ok(username) => Some(username),
                Err(err) => {
                    if let Some(draft) = self.server_dialog.as_mut() {
                        draft.error = Some(err);
                    }
                    cx.notify();
                    return;
                }
            },
        };
        let profile = draft.profile();

        if let Some(index) = draft.edit_index {
            self.save_server_edit(index, name, host, port, draft, window, cx);
            return;
        }

        let config = cx.global_mut::<ClientConfig>();

        let uuid = match draft.uuid_reuse {
            None => Uuid::new_v4(),
            Some(index) => config
                .servers
                .get(index)
                .and_then(|server| server.client_uuid)
                .unwrap_or_else(Uuid::new_v4),
        };
        let pinned_key = match draft.key_pin {
            None => None,
            Some(index) => config
                .servers
                .get(index)
                .and_then(|server| server.pinned_server_key.clone()),
        };

        let server = ServerConfig {
            name,
            host,
            port,
            username,
            profile,
            client_uuid: Some(uuid),
            pinned_server_key: pinned_key,
            auto_connect: draft.auto_connect,
        };

        let config_index = config.servers.len();
        config.servers.push(server);
        config.normalize();
        let server = config.servers[config_index].clone();

        if let Err(err) = config.save() {
            config.servers.pop();
            if let Some(draft) = self.server_dialog.as_mut() {
                draft.error = Some(format!("failed to save config: {err}"));
            }
            cx.notify();
            return;
        }

        let net = cx.global::<NetGlobal>().net.clone();
        net.add_server(config_index, server);

        self.selected_server = Some(config_index);
        self.close_server_overlay();
        crate::client::keyboard::hide_keyboard();
        window.refresh();
        cx.notify();
    }

    fn save_server_edit(
        &mut self,
        index: usize,
        name: String,
        host: String,
        port: u16,
        draft: server_dialog::ServerDialogDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(previous) = cx.global::<ClientConfig>().servers.get(index).cloned() else {
            self.close_server_overlay();
            crate::client::keyboard::hide_keyboard();
            cx.notify();
            return;
        };

        let mut updated = previous.clone();
        updated.name = name;
        updated.host = host;
        updated.port = port;
        updated.username = match draft.username.trim() {
            "" => None,
            raw => match crate::protocol::validate_username(raw) {
                Ok(username) => Some(username),
                Err(err) => {
                    if let Some(draft) = self.server_dialog.as_mut() {
                        draft.error = Some(err);
                    }
                    cx.notify();
                    return;
                }
            },
        };
        updated.profile = draft.profile();
        updated.auto_connect = draft.auto_connect;
        if draft.clear_pin {
            updated.pinned_server_key = None;
        }

        let save_result = {
            let config = cx.global_mut::<ClientConfig>();
            config.servers[index] = updated;
            config.normalize();
            let normalized = config.servers[index].clone();
            match config.save() {
                Ok(()) => Ok(normalized),
                Err(err) => {
                    config.servers[index] = previous.clone();
                    Err(err)
                }
            }
        };

        let updated = match save_result {
            Ok(updated) => updated,
            Err(err) => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.error = Some(format!("failed to save config: {err}"));
                }
                cx.notify();
                return;
            }
        };

        let net = cx.global::<NetGlobal>().net.clone();
        let only_name = previous.host == updated.host
            && previous.port == updated.port
            && previous.username == updated.username
            && previous.profile == updated.profile
            && previous.auto_connect == updated.auto_connect
            && previous.pinned_server_key == updated.pinned_server_key
            && previous.client_uuid == updated.client_uuid;
        if only_name {
            net.rename_server(index, updated.name);
        } else {
            net.update_server(index, updated);
        }

        self.selected_server = Some(index);
        self.close_server_overlay();
        crate::client::keyboard::hide_keyboard();
        window.refresh();
        cx.notify();
    }

    /// Opens the compact window and minimizes the main one, or closes the
    /// compact window and brings the main one back.
    #[cfg(feature = "desktop")]
    pub fn toggle_compact(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = self.compact_window {
            if handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
            {
                self.compact_window = None;
                window.activate_window();
                return;
            }
            // The compact window was already closed; just bring the main back.
            self.compact_window = None;
            window.activate_window();
            return;
        }

        let (width, height, keep_on_top) = {
            let config = cx.global::<ClientConfig>();
            (
                config.compact.width,
                config.compact.height,
                config.compact.keep_on_top,
            )
        };
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Tamuco Compact".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            focus: true,
            show: true,
            kind: if keep_on_top {
                WindowKind::PopUp
            } else {
                WindowKind::Normal
            },
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            display_id: None,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("tamuco".to_string()),
            window_min_size: Some(size(px(width), px(height))),
            window_decorations: None,
            tabbing_identifier: None,
            app_owns_titlebar_drag: false,
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            thermal_frame_interval: None,
            icon: None,
            use_display_p3: false,
        };

        let main_window = window.window_handle();

        // Opening a window inside a click handler deadlocks on the app lock, so
        // the compact window is opened from a spawned foreground task. The main
        // window is minimized only after the compact window actually opened.
        cx.spawn(async move |view: WeakEntity<MainView>, cx: &mut AsyncApp| {
            let result = cx.open_window(options, move |_, cx| {
                cx.new(|cx| compact::CompactView::new(main_window, cx))
            });

            match result {
                Ok(handle) => {
                    let compact = handle.into();
                    let _ = view.update(cx, |view, _| view.compact_window = Some(compact));
                    let _ = main_window.update(cx, |_, window, _| window.minimize_window());
                }
                Err(err) => eprintln!("tamuco: failed to open compact window: {err}"),
            }
        })
        .detach();
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Android: the software keyboard delivers text asynchronously through
        // a global queue (see mobile::take_ime_text); route it through the
        // same key handling as a hardware keyboard.
        #[cfg(target_os = "android")]
        self.drain_android_text_input(window, cx);

        self.adopt_server_metadata(cx);
        let config = cx.global::<ClientConfig>().clone();
        let theme = cx.global::<Theme>().clone();
        let net = cx.global::<NetGlobal>().net.clone();
        let now = Instant::now();

        // Finish deferred transitions before deciding what to render.
        if self.chat_closing && !self.chat_slide.is_animating(now) {
            self.chat_closing = false;
            self.selected_chat = None;
        }
        if self.overlay_anim.target() <= f32::EPSILON && !self.overlay_anim.is_animating(now) {
            self.closing_overlay = None;
        }

        if self.sync_recovery(&net) {
            window.focus(&self.key_focus, cx);
            // First-connection password popup appeared: bring up the IME so
            // the user can type without an extra tap.
            crate::client::keyboard::show_keyboard();
        }

        let server_index = self.active_server_index(&config);
        if let Some(index) = server_index {
            self.sync_chat_dialog(&net, index);
        }
        let chats = server_index
            .map(|index| net.chats(index))
            .unwrap_or_default();
        if let Some(uuid) = self.selected_chat {
            if !chats.iter().any(|chat| chat.uuid == uuid) {
                self.selected_chat = None;
                self.chat_slide.set(0.0);
                self.chat_closing = false;
                self.stop_audio();
                self.history_anchor = None;
            }
        }

        let selected_chat_data = self
            .selected_chat
            .and_then(|uuid| chats.iter().find(|chat| chat.uuid == uuid));
        if let Some(index) = server_index {
            let rejected = self
                .selected_chat
                .and_then(|chat| net.take_rejected_message(index, chat));
            if let Some(rejected) = rejected {
                self.message_error = Some(format!("сообщение не отправлено: {}", rejected.reason));
            }
        }
        let (messages, history) = match (server_index, selected_chat_data) {
            (Some(index), Some(chat)) => (
                net.messages(index, chat.uuid),
                net.history_status(index, chat.uuid),
            ),
            _ => (Arc::new(Vec::new()), Default::default()),
        };

        // The message list is rebuilt every frame. Compare it with the previous
        // frame to decide whether to stick to the bottom, restore the old top
        // after prepending history, or leave the viewport where the user put it.
        if let (Some(index), Some(chat)) = (server_index, selected_chat_data) {
            net.ensure_history(index, chat.uuid);
            let first_sent_at = messages.first().map(|message| message.sent_at);
            let offset = f32::from(self.message_scroll.offset().y);
            let max_offset = f32::from(self.message_scroll.max_offset().y);
            let near_bottom = offset <= -(max_offset - 80.0);

            match self.history_anchor.take() {
                Some(anchor) if anchor.chat == chat.uuid => {
                    if let Some(old_first) = anchor.first_sent_at {
                        if first_sent_at.is_some_and(|new_first| new_first != old_first) {
                            let prepended =
                                messages.partition_point(|message| message.sent_at < old_first);
                            if prepended > 0 {
                                // Child 0 is the history control row.
                                self.message_scroll.scroll_to_top_of_item(1 + prepended);
                            }
                        }
                    } else if !messages.is_empty() {
                        self.message_scroll.scroll_to_bottom();
                    }

                    if messages.len() > anchor.count
                        && first_sent_at == anchor.first_sent_at
                        && near_bottom
                    {
                        self.message_scroll.scroll_to_bottom();
                    }
                }
                _ => {
                    self.stop_audio();
                    self.message_scroll.scroll_to_bottom();
                }
            }

            self.history_anchor = Some(HistoryAnchor {
                chat: chat.uuid,
                first_sent_at,
                count: messages.len(),
            });
        } else {
            self.history_anchor = None;
        }

        if let Some(index) = server_index {
            chat::sync_upload_animations(
                &mut self.message_attachments,
                index,
                &net,
                std::time::Instant::now(),
            );
        }
        if let Some(player) = self.audio_player.as_mut() {
            player.sync();
        }
        let audio_state = self.audio_key.as_ref().and_then(|(server_index, sha256)| {
            let player = self.audio_player.as_ref()?;
            Some(AudioUiState {
                server_index: *server_index,
                sha256: sha256.clone(),
                position: player.position(),
                duration: player.duration(),
                playing: player.is_playing(),
            })
        });

        let viewport = window.viewport_size();
        let layout = Layout::compute(
            f32::from(viewport.width),
            f32::from(viewport.height),
            &config.layout,
        );
        let mobile = layout.mode == ShellMode::Mobile;
        // Share one sample of the slide tween between the chat pane and the
        // top bar, which collapses as the chat covers the screen.
        let chat_slide = self.chat_slide.value(now);
        let own_uuid = server_index
            .and_then(|index| config.servers.get(index))
            .and_then(|server| server.client_uuid);
        // Keep text and attachments inside the configured share of the chat
        // pane. The message list adds horizontal padding, so remove it here.
        let message_max_width = ((layout.chat_width() - theme.metrics.spacing * 2.0)
            * config.layout.message_width_ratio)
            .max(120.0);

        let active_chat = match selected_chat_data {
            Some(chat) => chat::render(
                &theme,
                chat,
                messages.as_slice(),
                &history,
                &self.message_scroll,
                audio_state.as_ref(),
                &self.audio_slider_bounds,
                &self.message_draft,
                self.message_focused,
                &self.message_attachments,
                server_index,
                own_uuid,
                message_max_width,
                self.message_error.as_deref(),
                &net,
                mobile,
                cx,
            ),
            None => chat::render_empty(&theme),
        };

        let body = match layout.mode {
            ShellMode::Desktop => div()
                .flex()
                .flex_1()
                .min_h(px(0.0))
                .child(servers::render_rail(
                    &config,
                    &theme,
                    layout,
                    &cx.global::<NetGlobal>().net.statuses(),
                    server_index,
                    cx,
                ))
                .child(chatlist::render(
                    &config,
                    &theme,
                    layout,
                    server_index,
                    &chats,
                    self.selected_chat,
                    &net,
                    cx,
                ))
                .child(active_chat),
            ShellMode::Mobile => {
                let list = chatlist::render_mobile(
                    &config,
                    &theme,
                    layout,
                    server_index,
                    self.server_menu_open,
                    &chats,
                    self.selected_chat,
                    &net,
                    cx,
                );

                let mut container = div().relative().flex().flex_1().min_h(px(0.0)).child(list);

                // The active chat slides in from the right and back out over
                // the list, which stays mounted underneath the whole time.
                if self.selected_chat.is_some() {
                    let offset = (1.0 - chat_slide) * layout.width;
                    container = container.child(
                        div()
                            .absolute()
                            .top(px(0.0))
                            .left(px(offset))
                            .size_full()
                            .occlude()
                            .child(active_chat),
                    );
                }

                container
            }
        };

        // A tap anywhere outside a field drops keyboard focus and closes the
        // IME. Text fields stop propagation on their own mouse-down handler.
        let body = body.on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(MainView::dismiss_text_input),
        );

        let mut root = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.colors.window_background.rgba())
            .text_color(theme.colors.text_primary.rgba())
            .text_size(px(theme.metrics.font_size))
            .on_key_down(cx.listener(MainView::root_key))
            .child(
                div()
                    .absolute()
                    .bottom(px(0.0))
                    .right(px(0.0))
                    .w(px(0.0))
                    .h(px(0.0))
                    .track_focus(&self.key_focus),
            );

        // Desktop always keeps the title bar. Vertically laid out screens give
        // the active chat the full height; collapsing the bar's height with the
        // slide keeps the layout from jumping when the pane covers the list.
        if !mobile {
            root = root.child(topbar::render(&theme, window.is_maximized(), false, cx));
        } else {
            let bar_height = theme.metrics.top_bar_height * (1.0 - chat_slide).clamp(0.0, 1.0);
            if bar_height > 0.5 {
                root = root.child(
                    div()
                        .w_full()
                        .h(px(bar_height))
                        .flex_shrink_0()
                        .overflow_hidden()
                        .child(topbar::render(&theme, false, true, cx)),
                );
            }
        }

        let mut root = root
            .child(body)
            .when(!mobile, |root| root.child(status_bar(&config, &theme)));

        if self.server_menu_open && layout.mode == ShellMode::Mobile {
            root = root.child(
                div()
                    .absolute()
                    .top(px(theme.metrics.top_bar_height))
                    .left(px(0.0))
                    .size_full()
                    .occlude()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(MainView::close_server_menu),
                    ),
            );
            root = root.child(servers::render_mobile_menu(
                &config,
                &theme,
                layout,
                &net.statuses(),
                server_index,
                cx,
            ));
        }

        let appear = self.overlay_anim.value(now);

        if let Some(draft) = self.account_dialog.as_ref() {
            root = root.child(account_dialog::overlay(&theme, layout, draft, appear, cx));
        }

        if let Some(draft) = self.server_dialog.as_ref() {
            root = root.child(server_dialog::overlay(
                &config, &theme, layout, draft, appear, cx,
            ));
        }

        if let Some(draft) = self.chat_dialog.as_ref() {
            root = root.child(chat_dialog::overlay(&theme, layout, draft, appear, cx));
        }

        if let Some(request) = self.recovery_request.as_ref() {
            let error = self.recovery_error.as_deref().or(request.error.as_deref());
            root = root.child(recovery_dialog::overlay(
                &theme,
                layout,
                request,
                &self.recovery_password,
                error,
                self.recovery_pending,
                self.recovery_focused,
                appear,
                cx,
            ));
        }

        // Dialogs that are animating out keep their last state for one short
        // transition. They are read-only copies; the live dialog is cleared.
        if let Some(overlay) = self.closing_overlay.as_ref() {
            match overlay {
                ClosingOverlay::Account(draft) => {
                    root = root.child(account_dialog::overlay(&theme, layout, draft, appear, cx));
                }
                ClosingOverlay::Server(draft) => {
                    root = root.child(server_dialog::overlay(
                        &config, &theme, layout, draft, appear, cx,
                    ));
                }
                ClosingOverlay::Chat(draft) => {
                    root = root.child(chat_dialog::overlay(&theme, layout, draft, appear, cx));
                }
                ClosingOverlay::Recovery {
                    request,
                    password,
                    error,
                    pending,
                } => {
                    let error = error.as_deref().or(request.error.as_deref());
                    root = root.child(recovery_dialog::overlay(
                        &theme, layout, request, password, error, *pending, false, appear, cx,
                    ));
                }
            }
        }

        // Keep the animation clock running while either transition is active.
        if self.chat_slide.is_animating(now) || self.overlay_anim.is_animating(now) {
            window.request_animation_frame();
        }

        root
    }
}

fn status_bar(config: &ClientConfig, theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .h(px(theme.metrics.status_bar_height))
        .px(px(theme.metrics.spacing))
        .bg(theme.colors.top_bar.rgba())
        .border_t_1()
        .border_color(theme.colors.divider.rgba())
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_muted.rgba())
        .child(format!(
            "theme {} | {}",
            config.appearance.theme,
            config.config_path().display()
        ))
}

/// Encodes a byte slice as a lowercase hex string. Used to name avatar files
/// by their sha256 digest (hex only; the byte upload layer is a later task).
fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Keeps the UI fresh while background workers change statuses.
fn refresh_statuses(cx: &mut Context<MainView>) {
    cx.spawn(
        async move |_weak: WeakEntity<MainView>, cx: &mut AsyncApp| {
            loop {
                cx.refresh();
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
            }
        },
    )
    .detach();
}
