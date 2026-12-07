#[cfg(feature = "desktop")]
use gpui::{
    AnyWindowHandle, Bounds, ClickEvent, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions, size,
};
use gpui::{
    App, AsyncApp, Context, FocusHandle, FollowMode, IntoElement, KeyDownEvent, ListAlignment,
    ListState, Render, WeakEntity, Window, div, prelude::*, px,
};
use gpui::{ClipboardEntry, ClipboardItem};
#[cfg(target_os = "android")]
use gpui::{Keystroke, Modifiers};
use sha2::Digest;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::audio::AudioPlayer;
use crate::client::config::{
    ClientConfig, ServerConfig, UpdateChannel, WindowBackground, sanitize_file_stem,
};
use crate::client::frames::account_dialog::{self, AccountDialogDraft};
use crate::client::frames::chat::{self, AudioUiState, PendingAttachment, SliderBounds};
use crate::client::frames::chat_dialog::{self, ChatCreateDraft};
#[cfg(feature = "desktop")]
use crate::client::frames::compact;
use crate::client::frames::server_dialog::{self, ServerDialogDraft};
use crate::client::frames::settings::{self, SettingsPage};
use crate::client::frames::{chatlist, media_viewer, menu, recovery_dialog, servers};
use crate::client::layout::{Layout, ShellMode};
use crate::client::net::{
    ChatCreateRequest, NetGlobal, NetState, PendingMessage, RegistrationRequest,
};
use crate::client::platform;
use crate::client::theme::Theme;
use crate::client::widgets::text_edit::{self, TextCursor, TextLimit};
use crate::client::widgets::text_input::ContentTypes;
use crate::client::widgets::topbar;
use crate::protocol::MAX_MESSAGE_ATTACHMENTS;
use crate::protocol::chat::{ClientChat, ClientChatMember, ClientMessage, SizedContent};

/// Duration and curve for the mobile chat slide and modal overlays.
const SLIDE_DURATION: Duration = Duration::from_millis(260);
const OVERLAY_DURATION: Duration = Duration::from_millis(180);

/// Snapshot of a dialog that is playing its closing animation. The live dialog
/// state is cleared immediately; this copy is only rendered until the shared
/// overlay tween reaches zero.
enum ClosingOverlay {
    Account(AccountDialogDraft),
    Server(ServerDialogDraft),
    Servers,
    Settings(SettingsPage),
    Chat(ChatCreateDraft),
    Recovery {
        request: RegistrationRequest,
        password: String,
        error: Option<String>,
        pending: bool,
    },
}

/// Which text field owns editing. Only one target edits at a time; the cursor
/// and selection live next to the target's string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditTarget {
    Recovery,
    Account,
    Server(server_dialog::DialogField),
    Chat(chat_dialog::ChatField),
    /// One hex color row in the theme editor.
    ThemeColor(usize),
    Message,
}

impl EditTarget {
    /// Only the message field accepts files, so a pasted file is uploaded
    /// instead of being inserted as text.
    fn accepts_files(self) -> bool {
        matches!(self, EditTarget::Message)
    }

    pub fn content_types(self) -> ContentTypes {
        if self.accepts_files() {
            ContentTypes::TEXT.union(ContentTypes::FILES)
        } else {
            ContentTypes::TEXT
        }
    }
}

/// An open Cut/Copy/Paste menu, positioned in window coordinates.
#[derive(Clone, Copy)]
struct ContextMenuState {
    target: EditTarget,
    x: f32,
    y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditCommand {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

/// Root view shared by desktop and mobile.
pub struct MainView {
    #[cfg(feature = "desktop")]
    compact_window: Option<AnyWindowHandle>,
    server_dialog: Option<ServerDialogDraft>,
    account_dialog: Option<AccountDialogDraft>,
    /// Server list / switching dialog.
    server_settings_open: bool,
    /// Appearance or memory page opened from the drawer.
    settings_page: Option<SettingsPage>,
    /// Editable copy of the active theme while the appearance page is open.
    theme_edit: Option<settings::ThemeEditDraft>,
    /// Last failure of a settings toggle that writes the config.
    settings_error: Option<String>,
    /// Right-side settings drawer.
    menu_open: bool,
    menu_anim: Tween,
    /// Dev-only renderer metrics overlay, toggled from the drawer's Debug
    /// section. Never rendered in builds without `debug-overlay`.
    #[cfg(feature = "debug-overlay")]
    debug_overlay_open: bool,
    /// Server whose first-connection recovery password is being requested.
    recovery_server: Option<usize>,
    recovery_password: String,
    recovery_error: Option<String>,
    /// True while the recovery-password field owns keyboard focus.
    recovery_focused: bool,
    /// True after the password was handed to the worker; blocks double submits.
    recovery_pending: bool,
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
    /// Fade-out of [`Self::closing_overlay`]. Kept separate from
    /// `overlay_anim`: closing a dialog that sits on top of another page must
    /// not hide the page that stays open.
    closing_anim: Tween,
    /// Copy of the dialog that is currently animating out.
    closing_overlay: Option<ClosingOverlay>,
    /// Last recovery request shown, kept while its overlay animates out.
    recovery_request: Option<RegistrationRequest>,
    /// Text typed into the active-chat input.
    message_draft: String,
    /// True while the message input owns keyboard focus.
    message_focused: bool,
    /// Caret and selection of the message input.
    message_cursor: TextCursor,
    /// Caret and selection of the recovery password field.
    recovery_cursor: TextCursor,
    /// Field the editing cursor currently belongs to.
    edit_target: Option<EditTarget>,
    /// Open Cut/Copy/Paste menu.
    context_menu: Option<ContextMenuState>,
    /// Files waiting to be sent with the next message. Uploads start as soon
    /// as a file is picked.
    message_attachments: Vec<PendingAttachment>,
    /// Last attachment or send error shown above the input row.
    message_error: Option<String>,
    /// Virtualized scroll state of the active chat's message list. It lives on
    /// the view so only the rows inside the viewport are built and laid out.
    message_list: ListState,
    /// Chat the message list currently holds, used to reset it on switch.
    message_list_chat: Option<Uuid>,
    message_list_messages: usize,
    message_list_pending: usize,
    message_list_first: Option<u64>,
    /// Set by the message list's scroll handler once it reaches the top; read
    /// during the next render to request an older history page.
    message_at_top: Rc<Cell<bool>>,
    /// Virtualized scroll state of the chat list. Kept on the view because
    /// mobile unmounts the list while the chat pane covers it.
    chat_list: ListState,
    chat_list_server: Option<usize>,
    /// One inline audio player at a time; MCI uses a process-wide alias.
    audio_player: Option<AudioPlayer>,
    audio_key: Option<(usize, String)>,
    /// Slider geometry captured during paint and read by the click handler.
    audio_slider_bounds: SliderBounds,
    /// Fullscreen photo/video viewer for the active chat.
    media_viewer: Option<media_viewer::MediaViewer>,
    /// Set once the viewer has taken keyboard focus on the render that follows
    /// `open_media_viewer`, so the opening animation cannot keep stealing it.
    media_viewer_focus: bool,
    /// Invisible focus anchor. Keeping focus here routes key events through the
    /// root view without adding a full-window hitbox (which would break
    /// dragging the window by the top bar).
    key_focus: FocusHandle,
}

impl MainView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        refresh_statuses(cx);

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

        Self {
            #[cfg(feature = "desktop")]
            compact_window: None,
            server_dialog: None,
            account_dialog: None,
            server_settings_open: false,
            settings_page: None,
            theme_edit: None,
            settings_error: None,
            menu_open: false,
            menu_anim: Tween::new(0.0),
            #[cfg(feature = "debug-overlay")]
            debug_overlay_open: false,
            recovery_server: None,
            recovery_password: String::new(),
            recovery_error: None,
            recovery_focused: false,
            recovery_pending: false,
            selected_server: None,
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
        }
    }

    /// True while a transition that this view drives is running, i.e. while the
    /// client already paints every vsync and reads fresh net state in `render`.
    fn is_animating(&self, now: Instant) -> bool {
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
    fn sync_message_list(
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
    fn sync_chat_list(&mut self, server_index: Option<usize>, chats: &[ClientChat]) {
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
    fn begin_open_overlay(&mut self) {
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

    fn start_overlay_close(&mut self, overlay: ClosingOverlay) {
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
        self.open_account_dialog_now(window, cx);
    }

    fn open_account_dialog_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = cx.global::<ClientConfig>().profile.clone();
        let mut draft = AccountDialogDraft::new(&profile);
        draft.focused = true;
        self.account_dialog = Some(draft);
        self.server_dialog = None;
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
        self.selected_server = Some(index);
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    /// Marks a server as selected and returns to the chat list.
    pub fn select_server(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_server = Some(index);
        self.media_viewer = None;
        self.begin_server_settings_close();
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
        if let Some(video) = self.media_viewer.as_mut().and_then(|viewer| viewer.video_mut()) {
            video.toggle(now);
            cx.notify();
        }
    }

    /// Mutes or unmutes the current video.
    pub fn media_toggle_mute(&mut self, cx: &mut Context<Self>) {
        if let Some(video) = self.media_viewer.as_mut().and_then(|viewer| viewer.video_mut()) {
            video.set_muted(!video.is_muted());
            cx.notify();
        }
    }

    /// Seeks the current video to a fraction of its duration.
    pub fn media_seek_fraction(&mut self, fraction: f32, cx: &mut Context<Self>) {
        let now = Instant::now();
        if let Some(video) = self.media_viewer.as_mut().and_then(|viewer| viewer.video_mut()) {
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

    fn step_media(&mut self, delta: isize, cx: &mut Context<Self>) {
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
    }

    fn sync_media_viewer(&mut self, net: &NetState, now: Instant) {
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
    fn media_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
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
                view.attach_paths(paths, cx);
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
        self.message_cursor = TextCursor::default();
        self.message_attachments.clear();
        self.message_error = None;
        self.message_focused = false;
        self.message_list.set_follow_mode(FollowMode::Tail);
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
            // The soft keyboard's action key is delivered as Escape. Sending
            // on Android happens only through the button, so this just closes
            // the keyboard.
            "escape" if cfg!(target_os = "android") => {
                crate::client::keyboard::hide_keyboard();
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

    /// Starts or retargets the right-side settings drawer.
    fn set_menu_open(&mut self, open: bool) {
        self.menu_open = open;
        self.menu_anim.animate_to_with(
            if open { 1.0 } else { 0.0 },
            Instant::now(),
            AnimationSpec::new(SLIDE_DURATION, Easing::EaseInOutCubic),
        );
    }

    pub fn toggle_menu(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = !self.menu_open;
        self.set_menu_open(open);
        if open {
            window.focus(&self.key_focus, cx);
            // A canceled Android installer leaves the update status in
            // `Installing`; re-check when the drawer is opened again.
            crate::client::update::recheck_if_installing();
        }
        cx.notify();
    }

    pub fn close_menu(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu_open {
            self.set_menu_open(false);
            window.focus(&self.key_focus, cx);
        }
        cx.notify();
    }

    pub fn menu_backdrop(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu_open {
            self.set_menu_open(false);
            window.focus(&self.key_focus, cx);
        }
        cx.notify();
    }

    pub fn menu_open_profile(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_account_dialog_now(window, cx);
    }

    pub fn menu_open_servers(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_server_settings_now(window, cx);
    }

    fn open_server_settings_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.server_settings_open = true;
        self.begin_open_overlay();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn menu_open_appearance(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_settings_page_now(SettingsPage::Appearance, window, cx);
    }

    pub fn menu_open_memory(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_settings_page_now(SettingsPage::Memory, window, cx);
    }

    /// Toggles the panel from the drawer's Debug section. The drawer stays
    /// open so the overlay can be observed behind it.
    #[cfg(feature = "debug-overlay")]
    pub(crate) fn toggle_debug_overlay(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.debug_overlay_open = !self.debug_overlay_open;
        cx.notify();
    }

    /// Drops the captured renderer lines. The ring refills every ~2 s.
    #[cfg(feature = "debug-overlay")]
    pub(crate) fn clear_debug_overlay(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::client::debug_overlay::clear_captured();
        cx.notify();
    }

    fn open_settings_page_now(
        &mut self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_page = Some(page);
        self.theme_edit = if page == SettingsPage::Appearance {
            let (themes_dir, theme_name) = {
                let config = cx.global::<ClientConfig>();
                (
                    config.appearance.themes_dir.clone(),
                    config.appearance.theme.clone(),
                )
            };
            let (base, _warnings) = Theme::load_or_create(&themes_dir, &theme_name);
            let path = themes_dir.join(format!("{}.json", sanitize_file_stem(&theme_name)));
            Some(settings::ThemeEditDraft::new(base, path))
        } else {
            None
        };
        self.begin_open_overlay();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// Applies the draft theme to the running app and saves it when all rows
    /// hold valid hex colors. Invalid rows keep the last valid values.
    fn apply_theme_edit(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.theme_edit.as_ref() else {
            return;
        };
        let (theme, error) = draft.preview();
        let ui_scale = cx.global::<ClientConfig>().appearance.ui_scale;
        let save_error = if error.is_none() {
            match self.theme_edit.as_mut() {
                Some(draft) => draft.persist(&theme).err(),
                None => None,
            }
        } else {
            None
        };

        cx.set_global(theme.scaled(ui_scale));
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.error = error.or(save_error);
        }
    }

    /// Switches the OS window background. Desktop only in the UI; Android
    /// never shows the control.
    pub fn set_window_background(
        &mut self,
        background: WindowBackground,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let save_error = {
            let config = cx.global_mut::<ClientConfig>();
            let previous = config.appearance.background;
            config.appearance.background = background;
            match config.save() {
                Ok(()) => None,
                Err(err) => {
                    config.appearance.background = previous;
                    Some(err.to_string())
                }
            }
        };

        if let Some(error) = save_error {
            if let Some(draft) = self.theme_edit.as_mut() {
                draft.error = Some(format!("failed to save config: {error}"));
            }
        } else {
            window.set_background_appearance(crate::client::app::window_background(background));
        }
        cx.notify();
    }

    /// Persists the automatic download threshold. `0` turns it off.
    pub fn set_auto_download_max_mb(
        &mut self,
        value: u32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let error = {
            let config = cx.global_mut::<ClientConfig>();
            let previous = config.memory.auto_download_max_mb;
            config.memory.auto_download_max_mb = value;
            config.normalize();
            match config.save() {
                Ok(()) => None,
                Err(err) => {
                    config.memory.auto_download_max_mb = previous;
                    Some(err.to_string())
                }
            }
        };

        match error {
            Some(err) => self.settings_error = Some(format!("failed to save config: {err}")),
            None => {
                self.settings_error = None;
                let limit = cx.global::<ClientConfig>().memory.auto_download_limit();
                cx.global::<NetGlobal>().net.set_auto_download_limit(limit);
            }
        }
        cx.notify();
    }

    /// Switches the updater between stable and dev releases.
    pub fn set_update_channel(&mut self, channel: UpdateChannel, cx: &mut Context<Self>) {
        let error = {
            let config = cx.global_mut::<ClientConfig>();
            let previous = config.updates.channel;
            config.updates.channel = channel;
            match config.save() {
                Ok(()) => None,
                Err(err) => {
                    config.updates.channel = previous;
                    Some(err.to_string())
                }
            }
        };

        match error {
            Some(err) => self.settings_error = Some(format!("failed to save config: {err}")),
            None => {
                self.settings_error = None;
                crate::client::update::start(channel);
            }
        }
        cx.notify();
    }

    /// Starts downloading the release the drawer is offering.
    pub fn download_update(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let crate::client::update::UpdateStatus::Available(release) =
            crate::client::update::status()
        {
            crate::client::update::download(release);
        }
        cx.notify();
    }

    /// Retries a failed update check from the drawer.
    pub fn retry_update_check(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::client::update::check();
        cx.notify();
    }

    fn close_settings_overlay(&mut self) {
        if let Some(page) = self.settings_page.take() {
            self.settings_error = None;
            self.start_overlay_close(ClosingOverlay::Settings(page));
        }
    }

    pub fn close_settings_page(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_settings_overlay();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    fn begin_server_settings_close(&mut self) {
        if self.server_settings_open {
            self.server_settings_open = false;
            self.start_overlay_close(ClosingOverlay::Servers);
        }
    }

    pub fn close_server_settings(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_server_settings_close();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn dialog_cancel(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_server_overlay();
        crate::client::keyboard::hide_keyboard();
        // The dialog owned keyboard focus; hand it back so the keyboard
        // shortcuts and the menu keep working after the overlay is gone.
        window.focus(&self.key_focus, cx);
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
        if self.media_viewer.is_some() {
            self.media_key(event, window, cx);
            return;
        }
        if self.handle_edit_key(event, cx) {
            return;
        }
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
        if self.settings_page.is_some() && event.keystroke.key.as_str() == "escape" {
            self.close_settings_overlay();
            cx.notify();
            return;
        }
        if self.server_settings_open && event.keystroke.key.as_str() == "escape" {
            self.begin_server_settings_close();
            cx.notify();
            return;
        }
        if self.menu_open && event.keystroke.key.as_str() == "escape" {
            self.set_menu_open(false);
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

    /// The field that currently receives editing. Mirrors the priority used by
    /// [`MainView::root_key`] so typing never goes to a hidden field.
    fn focused_target(&self) -> Option<EditTarget> {
        if self.recovery_server.is_some() {
            return self.recovery_focused.then_some(EditTarget::Recovery);
        }
        if self.account_dialog.is_some() {
            return self
                .account_dialog
                .as_ref()
                .filter(|draft| draft.focused)
                .map(|_| EditTarget::Account);
        }
        if self.server_dialog.is_some() {
            return self
                .server_dialog
                .as_ref()
                .filter(|draft| draft.focused)
                .map(|draft| EditTarget::Server(draft.field));
        }
        if self.chat_dialog.is_some() {
            return self
                .chat_dialog
                .as_ref()
                .filter(|draft| draft.focused)
                .map(|draft| EditTarget::Chat(draft.field));
        }
        if self.settings_page == Some(SettingsPage::Appearance) {
            return self
                .theme_edit
                .as_ref()
                .and_then(|draft| draft.focused)
                .map(EditTarget::ThemeColor);
        }
        if self.selected_chat.is_some() && self.message_focused {
            return Some(EditTarget::Message);
        }
        None
    }

    /// Keeps the stored cursor in step with focus. Moving focus to another
    /// field starts a fresh caret at its end.
    fn sync_edit_target(&mut self) -> Option<EditTarget> {
        let target = self.focused_target();
        if self.edit_target != target {
            self.edit_target = target;
            if let Some(target) = target {
                if let Some((text, cursor, _, _)) = self.edit_field(target) {
                    *cursor = TextCursor::at_end(text);
                }
            }
        }
        target
    }

    /// Mutable access to a field's value and cursor, plus its typing rules.
    fn edit_field(
        &mut self,
        target: EditTarget,
    ) -> Option<(&mut String, &mut TextCursor, TextLimit, fn(char) -> bool)> {
        let (text, cursor, limit, accept): (
            &mut String,
            &mut TextCursor,
            TextLimit,
            fn(char) -> bool,
        ) = match target {
            EditTarget::Recovery => (
                &mut self.recovery_password,
                &mut self.recovery_cursor,
                TextLimit::bytes(1024),
                text_edit::any_char,
            ),
            EditTarget::Account => {
                let draft = self.account_dialog.as_mut()?;
                (
                    &mut draft.nickname,
                    &mut draft.edit,
                    TextLimit::chars(64),
                    text_edit::any_char,
                )
            }
            EditTarget::Server(field) => {
                let draft = self.server_dialog.as_mut()?;
                match field {
                    server_dialog::DialogField::Name => (
                        &mut draft.name,
                        &mut draft.edit,
                        TextLimit::chars(128),
                        text_edit::any_char,
                    ),
                    server_dialog::DialogField::Address => (
                        &mut draft.host_port,
                        &mut draft.edit,
                        TextLimit::chars(255),
                        text_edit::address_char,
                    ),
                    server_dialog::DialogField::Username => (
                        &mut draft.username,
                        &mut draft.edit,
                        TextLimit::chars(crate::protocol::MAX_USERNAME_SIZE),
                        text_edit::username_char,
                    ),
                    server_dialog::DialogField::ProfileNickname => (
                        &mut draft.profile_nickname,
                        &mut draft.edit,
                        TextLimit::chars(crate::protocol::MAX_NICKNAME_SIZE),
                        text_edit::any_char,
                    ),
                }
            }
            EditTarget::Chat(field) => {
                let draft = self.chat_dialog.as_mut()?;
                match field {
                    chat_dialog::ChatField::Name => (
                        &mut draft.name,
                        &mut draft.edit,
                        TextLimit::chars(64),
                        text_edit::any_char,
                    ),
                    chat_dialog::ChatField::Description => (
                        &mut draft.description,
                        &mut draft.edit,
                        TextLimit::chars(1024),
                        text_edit::any_char,
                    ),
                    chat_dialog::ChatField::Members => (
                        &mut draft.members_raw,
                        &mut draft.edit,
                        TextLimit::chars(256),
                        text_edit::any_char,
                    ),
                }
            }
            EditTarget::ThemeColor(index) => {
                let draft = self.theme_edit.as_mut()?;
                let (text, cursor) = draft.field_mut(index)?;
                (text, cursor, TextLimit::chars(9), text_edit::hex_char)
            }
            EditTarget::Message => (
                &mut self.message_draft,
                &mut self.message_cursor,
                TextLimit::bytes(crate::protocol::MAX_CHATMESSAGE_SIZE),
                text_edit::multiline_char,
            ),
        };
        cursor.clamp(text);
        Some((text, cursor, limit, accept))
    }

    fn with_edit<R>(
        &mut self,
        target: EditTarget,
        edit: impl FnOnce(&mut String, &mut TextCursor, TextLimit, fn(char) -> bool) -> R,
    ) -> Option<R> {
        let (text, cursor, limit, accept) = self.edit_field(target)?;
        Some(edit(text, cursor, limit, accept))
    }

    /// Focuses a field without touching where the caret is.
    fn focus_field(&mut self, target: EditTarget) {
        match target {
            EditTarget::Recovery => self.recovery_focused = true,
            EditTarget::Account => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    draft.focused = true;
                }
            }
            EditTarget::Server(field) => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.field = field;
                    draft.focused = true;
                }
            }
            EditTarget::Chat(field) => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    draft.field = field;
                    draft.focused = true;
                }
            }
            EditTarget::ThemeColor(index) => {
                if let Some(draft) = self.theme_edit.as_mut() {
                    draft.focused = Some(index);
                }
            }
            EditTarget::Message => self.message_focused = true,
        }
    }

    /// Places the caret at `index`, used by taps inside a field.
    fn set_target_cursor(&mut self, target: EditTarget, index: usize) {
        if let Some((text, cursor, _, _)) = self.edit_field(target) {
            let len = text.chars().count();
            *cursor = TextCursor::collapsed(index.min(len));
        }
        self.edit_target = Some(target);
    }

    /// Left click inside a field: focus it, move the caret, open the IME.
    fn field_clicked(
        &mut self,
        target: EditTarget,
        index: usize,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.focus_field(target);
        self.set_target_cursor(target, index);
        self.focus_text_input(window, cx);
    }

    /// Pointer moved while the left button is held inside the focused field:
    /// keep the click anchor and move the caret, which grows the selection.
    fn field_dragged(
        &mut self,
        target: EditTarget,
        index: usize,
        _event: &gpui::MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_target != Some(target) {
            return;
        }
        let Some((text, cursor, _, _)) = self.edit_field(target) else {
            return;
        };
        let len = text.chars().count();
        let next = index.min(len);
        if cursor.cursor != next {
            cursor.cursor = next;
            cx.notify();
        }
    }

    /// Right click inside a field: keep a selection if there is one, otherwise
    /// place the caret, then show the clipboard menu.
    fn field_context(
        &mut self,
        target: EditTarget,
        index: usize,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_field(target);
        let switched = self.edit_target != Some(target);
        self.edit_target = Some(target);
        let has_selection = !switched
            && self
                .with_edit(target, |_, cursor, _, _| cursor.has_selection())
                .unwrap_or(false);
        if !has_selection {
            self.set_target_cursor(target, index);
        }
        self.context_menu = Some(ContextMenuState {
            target,
            x: f32::from(event.position.x),
            y: f32::from(event.position.y),
        });
        self.focus_text_input(window, cx);
    }

    fn clear_edit_feedback(&mut self, target: EditTarget) {
        match target {
            EditTarget::Recovery => self.recovery_error = None,
            EditTarget::Account => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::Server(_) => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::Chat(_) => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::ThemeColor(_) => {
                if let Some(draft) = self.theme_edit.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::Message => self.message_error = None,
        }
    }

    /// Handles editing keys and clipboard shortcuts for the focused field.
    /// Returns `false` for keys the dialogs still own (Enter, Tab, Escape).
    fn handle_edit_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.sync_edit_target() else {
            return false;
        };
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let extend = keystroke.modifiers.shift;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        let mut changed = true;

        if command {
            match key {
                "a" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::select_all(text, cursor)
                    });
                }
                "c" => self.edit_copy(target, cx),
                "x" => self.edit_cut(target, cx),
                "v" => self.edit_paste(target, cx),
                "left" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_word(text, cursor, -1, extend)
                    });
                }
                "right" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_word(text, cursor, 1, extend)
                    });
                }
                "home" => {
                    let _ = self.with_edit(target, |_, cursor, _, _| {
                        text_edit::move_home(cursor, extend)
                    });
                }
                "end" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_end(text, cursor, extend)
                    });
                }
                "backspace" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::delete_word(text, cursor, -1)
                    });
                }
                "delete" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::delete_word(text, cursor, 1)
                    });
                }
                _ => changed = false,
            }
        } else if keystroke.modifiers.alt || keystroke.modifiers.function {
            changed = false;
        } else {
            match key {
                "left" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_horizontal(text, cursor, -1, extend)
                    });
                }
                "right" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_horizontal(text, cursor, 1, extend)
                    });
                }
                "home" | "up" => {
                    let _ = self.with_edit(target, |_, cursor, _, _| {
                        text_edit::move_home(cursor, extend)
                    });
                }
                "end" | "down" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_end(text, cursor, extend)
                    });
                }
                "backspace" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::backspace(text, cursor)
                    });
                }
                "delete" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::delete_forward(text, cursor)
                    });
                }
                "enter" | "return" => {
                    // The message input is multi-line: Shift+Enter on desktop
                    // and Enter from the Android IME insert a line break.
                    // Sending on Android happens only through the button.
                    let newline = target == EditTarget::Message
                        && (cfg!(target_os = "android") || keystroke.modifiers.shift);
                    if newline {
                        let _ = self.with_edit(target, |text, cursor, limit, accept| {
                            text_edit::insert(text, cursor, "\n", accept, limit)
                        });
                    } else {
                        changed = false;
                    }
                }
                "tab" | "escape" => changed = false,
                _ => {
                    let input = if key == "space" {
                        " "
                    } else {
                        keystroke.key_char.as_deref().unwrap_or("")
                    };
                    if input.is_empty() {
                        changed = false;
                    } else {
                        let _ = self.with_edit(target, |text, cursor, limit, accept| {
                            text_edit::insert(text, cursor, input, accept, limit)
                        });
                    }
                }
            }
        }

        if changed {
            self.clear_edit_feedback(target);
            if matches!(target, EditTarget::ThemeColor(_)) {
                self.apply_theme_edit(cx);
            }
            cx.notify();
        }
        changed
    }

    fn edit_copy(&mut self, target: EditTarget, cx: &mut Context<Self>) {
        let selected = self
            .with_edit(target, |text, cursor, _, _| {
                text_edit::selected_text(text, cursor).map(str::to_string)
            })
            .flatten();
        if let Some(selected) = selected {
            cx.write_to_clipboard(ClipboardItem::new_string(selected));
        }
    }

    fn edit_cut(&mut self, target: EditTarget, cx: &mut Context<Self>) {
        self.edit_copy(target, cx);
        let _ = self.with_edit(target, |text, cursor, _, _| {
            text_edit::delete_selection(text, cursor)
        });
    }

    /// Pastes text into the field, or uploads files when the message input is
    /// the target and the clipboard contains paths.
    fn edit_paste(&mut self, target: EditTarget, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        let mut text = None;
        let mut files: Vec<PathBuf> = Vec::new();
        for entry in item.entries {
            match entry {
                ClipboardEntry::String(value) => text = Some(value.text),
                ClipboardEntry::ExternalPaths(paths) => files.extend(paths.paths().iter().cloned()),
                ClipboardEntry::Image(_) => {}
            }
        }

        if target.accepts_files() && !files.is_empty() {
            self.attach_paths(files, cx);
            return;
        }

        if let Some(text) = text {
            let _ = self.with_edit(target, |value, cursor, limit, accept| {
                text_edit::insert(value, cursor, &text, accept, limit)
            });
        }
    }

    fn context_menu_action(&mut self, command: EditCommand, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.take() else {
            return;
        };
        match command {
            EditCommand::Cut => self.edit_cut(menu.target, cx),
            EditCommand::Copy => self.edit_copy(menu.target, cx),
            EditCommand::Paste => self.edit_paste(menu.target, cx),
            EditCommand::SelectAll => {
                let _ = self.with_edit(menu.target, |text, cursor, _, _| {
                    text_edit::select_all(text, cursor)
                });
            }
        }
        if matches!(menu.target, EditTarget::ThemeColor(_)) {
            self.apply_theme_edit(cx);
        }
        cx.notify();
    }

    fn close_context_menu(
        &mut self,
        _event: &gpui::MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    /// Ctrl+V of files, and the file picker, share this queueing path.
    fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let Some(server_index) = server_index else {
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();

        for path in paths {
            if self.message_attachments.len() >= MAX_MESSAGE_ATTACHMENTS {
                self.message_error = Some(format!("не больше {MAX_MESSAGE_ATTACHMENTS} файлов"));
                break;
            }
            match chat::pending_attachment(&path) {
                Ok(attachment) => {
                    if net.queue_upload(
                        server_index,
                        attachment.path.clone(),
                        attachment.sha256.clone(),
                    ) {
                        self.message_attachments.push(attachment);
                        self.message_error = None;
                    } else {
                        self.message_error =
                            Some("не удалось поставить файл в очередь".to_string());
                    }
                }
                Err(err) => self.message_error = Some(err),
            }
        }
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
        self.context_menu = None;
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

/// Builds the left-click handler stored by a [`TextField`]. The field reports
/// the character index under the pointer; the view focuses and places the
/// caret there.
pub(crate) fn field_activate(
    cx: &mut Context<MainView>,
    target: EditTarget,
) -> impl Fn(usize, &gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
    let view = cx.entity();
    move |index, event, window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.field_clicked(target, index, event, window, cx);
        });
    }
}

/// Builds the right-click handler stored by a [`TextField`].
pub(crate) fn field_context(
    cx: &mut Context<MainView>,
    target: EditTarget,
) -> impl Fn(usize, &gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
    let view = cx.entity();
    move |index, event, window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.field_context(target, index, event, window, cx);
        });
    }
}

/// Builds the drag handler stored by a [`TextField`]; it extends the selection
/// from the click anchor while the left button is held.
pub(crate) fn field_drag(
    cx: &mut Context<MainView>,
    target: EditTarget,
) -> impl Fn(usize, &gpui::MouseMoveEvent, &mut Window, &mut gpui::App) + 'static {
    let view = cx.entity();
    move |index, event, window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.field_dragged(target, index, event, window, cx);
        });
    }
}

/// Mirrors [`Context::listener`] for code that only has a plain [`App`].
///
/// Virtualized list items are built during layout, outside the view's render
/// borrow, so they cannot borrow a `Context<MainView>` to register handlers.
/// A weak handle is enough: the callback runs later, when the entity is free.
pub(crate) fn view_listener<E: ?Sized>(
    view: &WeakEntity<MainView>,
    listener: impl Fn(&mut MainView, &E, &mut Window, &mut Context<MainView>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let view = view.clone();
    move |event: &E, window: &mut Window, cx: &mut App| {
        let _ = view.update(cx, |view, cx| listener(view, event, window, cx));
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Android: the software keyboard delivers text asynchronously through
        // a global queue (see mobile::take_ime_text); route it through the
        // same key handling as a hardware keyboard.
        #[cfg(target_os = "android")]
        self.drain_android_text_input(window, cx);
        self.sync_edit_target();

        self.adopt_server_metadata(cx);
        let config = cx.global::<ClientConfig>().clone();
        let theme = cx.global::<Theme>().clone();
        let net = cx.global::<NetGlobal>().net.clone();
        let now = Instant::now();

        // Route the arrow/Escape shortcuts to the root while the fullscreen
        // viewer is open, even if a text field still owned focus when it
        // opened. Only the first viewer frame needs to claim focus.
        if self.media_viewer.is_some() {
            if !self.media_viewer_focus {
                self.media_viewer_focus = true;
                window.focus(&self.key_focus, cx);
            }
        } else {
            self.media_viewer_focus = false;
        }

        // Finish deferred transitions before deciding what to render.
        if self.chat_closing && !self.chat_slide.is_animating(now) {
            self.chat_closing = false;
            self.selected_chat = None;
        }
        if self.closing_anim.target() <= f32::EPSILON && !self.closing_anim.is_animating(now) {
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
                self.media_viewer = None;
                self.stop_audio();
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

        // Outbox rows belong to the selected chat and sit after the confirmed
        // messages in the virtualized list.
        let pending: Vec<PendingMessage> = match (server_index, selected_chat_data) {
            (Some(index), Some(chat)) => net
                .pending_messages(index)
                .into_iter()
                .filter(|message| message.chat == chat.uuid)
                .collect(),
            _ => Vec::new(),
        };

        // Keep the message list's cached row count in sync and load an older
        // page when the scroll handler reported that the history control is
        // visible. Tail following handles new messages; prepends keep the
        // reader's position.
        if let (Some(index), Some(chat)) = (server_index, selected_chat_data) {
            net.ensure_history(index, chat.uuid);
            self.sync_message_list(chat.uuid, messages.as_slice(), &pending);
        } else {
            self.message_list_chat = None;
        }
        if self.message_at_top.replace(false) && self.load_older_history(cx) {
            cx.notify();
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
        self.sync_media_viewer(&net, now);

        let viewport = window.viewport_size();
        // On Android the window itself is not resized (the manifest uses
        // `adjustNothing`, because a fullscreen theme defeats `adjustResize` and
        // the system would pan the whole surface). Shrink the root instead: it
        // is top-aligned, so the top bar and chat header stay put while the
        // message list gets shorter and the input row rises above the IME.
        let keyboard_height = crate::client::keyboard::keyboard_height();
        let content_height = (f32::from(viewport.height) - keyboard_height).max(0.0);
        let layout = Layout::compute(f32::from(viewport.width), content_height, &config.layout);
        let mobile = layout.mode == ShellMode::Mobile;
        // Share one sample of the slide tween between the chat pane and the
        // top bar, which collapses as the chat covers the screen.
        let chat_slide = self.chat_slide.value(now);
        let menu_progress = self.menu_anim.value(now);
        // On mobile only the pane that is actually on screen is mounted. A
        // hidden pane would still be laid out and painted on every frame,
        // which means the whole message history (images included) would be
        // rasterized behind the chat list, and vice versa. Both panes stay
        // mounted while the slide transition is running to avoid a blank
        // frame in the middle of the animation.
        let chat_transitioning = self.chat_slide.is_animating(now);
        let chat_open = self.selected_chat.is_some();
        let mount_chat = !mobile || chat_open;
        let mount_list = !mobile || !chat_open || chat_transitioning;
        let own_uuid = server_index
            .and_then(|index| config.servers.get(index))
            .and_then(|server| server.client_uuid);
        // Keep text and attachments inside the configured share of the chat
        // pane. The message list adds horizontal padding, so remove it here.
        // Mobile bubbles get a wider floor: with the Android UI scale applied
        // the default ratio leaves only a couple of words per line.
        let message_ratio = if mobile {
            config.layout.message_width_ratio.max(0.8)
        } else {
            config.layout.message_width_ratio
        };
        let message_max_width =
            ((layout.chat_width() - theme.metrics.spacing * 2.0) * message_ratio).max(120.0);
        // Photos and videos must stay inside 75% of the pane, including the
        // 2 px inset the tile has on each side of the bubble and the message
        // list's horizontal padding.
        let media_max_width =
            (layout.chat_width() * 0.75 - theme.metrics.spacing * 2.0 - 4.0).max(96.0);

        self.sync_chat_list(server_index, &chats);
        let view = cx.weak_entity();

        let active_chat = if mount_chat {
            Some(match selected_chat_data {
                Some(chat) => chat::render(
                    &theme,
                    chat,
                    &messages,
                    &pending,
                    &history,
                    &self.message_list,
                    audio_state.as_ref(),
                    &self.audio_slider_bounds,
                    &self.message_draft,
                    self.message_cursor,
                    self.message_focused,
                    &self.message_attachments,
                    server_index,
                    own_uuid,
                    message_max_width,
                    media_max_width,
                    self.message_error.as_deref(),
                    &net,
                    mobile,
                    cx,
                ),
                None => chat::render_empty(&theme),
            })
        } else {
            None
        };

        let body = match layout.mode {
            ShellMode::Desktop => div()
                .flex()
                .flex_1()
                .min_h(px(0.0))
                .child(chatlist::render(
                    &config,
                    &theme,
                    layout,
                    server_index,
                    &chats,
                    self.selected_chat,
                    &net,
                    &self.chat_list,
                    &view,
                ))
                .child(active_chat.expect("desktop always mounts the active chat pane")),
            ShellMode::Mobile => {
                let mut container = div().relative().flex().flex_1().min_h(px(0.0));

                if mount_list {
                    container = container.child(chatlist::render_mobile(
                        &config,
                        &theme,
                        layout,
                        server_index,
                        &chats,
                        self.selected_chat,
                        &net,
                        &self.chat_list,
                        &view,
                    ));
                }

                // The active chat slides in from the right and back out over
                // the list, which is mounted only while the transition runs.
                if let Some(active_chat) = active_chat {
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

        // The root fill exists for the desktop window-background mode, where
        // the shell does not cover the whole client area and the theme's
        // `window_background` alpha is meaningful. Android's surface is opaque
        // and the top bar plus whichever pane is mounted already paint every
        // pixel, so on Android the fill was a full-screen quad (2.5M device
        // pixels) that the next layer always covered: pure overdraw per frame.
        let root = div()
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .h(px(content_height));
        #[cfg(not(target_os = "android"))]
        let root = root.bg(theme.colors.window_background.rgba());
        let mut root = root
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

        #[cfg(feature = "debug-overlay")]
        let debug_overlay_open = self.debug_overlay_open;
        #[cfg(not(feature = "debug-overlay"))]
        let debug_overlay_open = false;
        if self.menu_open || menu_progress > 0.001 {
            root = root.child(menu::render(
                &config,
                &theme,
                layout,
                server_index,
                menu_progress,
                debug_overlay_open,
                cx,
            ));
        }

        let appear = self.overlay_anim.value(now);
        let closing_appear = self.closing_anim.value(now);

        if self.server_settings_open {
            root = root.child(servers::settings_overlay(
                &config,
                &theme,
                layout,
                &net.statuses(),
                server_index,
                appear,
                cx,
            ));
        }

        if let Some(page) = self.settings_page {
            root = root.child(settings::overlay(
                &config,
                &theme,
                layout,
                page,
                self.theme_edit.as_ref(),
                self.settings_error.as_deref(),
                appear,
                cx,
            ));
        }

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
                self.recovery_cursor,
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
                    root = root.child(account_dialog::overlay(
                        &theme,
                        layout,
                        draft,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Server(draft) => {
                    root = root.child(server_dialog::overlay(
                        &config,
                        &theme,
                        layout,
                        draft,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Servers => {
                    root = root.child(servers::settings_overlay(
                        &config,
                        &theme,
                        layout,
                        &net.statuses(),
                        server_index,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Settings(page) => {
                    root = root.child(settings::overlay(
                        &config,
                        &theme,
                        layout,
                        *page,
                        self.theme_edit.as_ref(),
                        self.settings_error.as_deref(),
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Chat(draft) => {
                    root = root.child(chat_dialog::overlay(
                        &theme,
                        layout,
                        draft,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Recovery {
                    request,
                    password,
                    error,
                    pending,
                } => {
                    let error = error.as_deref().or(request.error.as_deref());
                    root = root.child(recovery_dialog::overlay(
                        &theme,
                        layout,
                        request,
                        password,
                        TextCursor::default(),
                        error,
                        *pending,
                        false,
                        closing_appear,
                        cx,
                    ));
                }
            }
        }

        if let Some(viewer) = self.media_viewer.as_ref() {
            root = root.child(media_viewer::render(
                viewer, &theme, layout, now, &net, cx,
            ));
        }

        if let Some(menu) = self.context_menu {
            let (has_selection, has_text) = self
                .with_edit(menu.target, |text, cursor, _, _| {
                    (cursor.has_selection(), !text.is_empty())
                })
                .unwrap_or((false, false));

            let menu_width = 168.0;
            let menu_height = 4.0 * 30.0 + 8.0;
            let x = menu
                .x
                .min((layout.width - menu_width - 8.0).max(8.0))
                .max(8.0);
            let y = menu
                .y
                .min((content_height - menu_height - 8.0).max(8.0))
                .max(8.0);

            root = root.child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .size_full()
                    .occlude()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(MainView::close_context_menu),
                    ),
            );

            let mut panel = div()
                .id("edit-context-menu")
                .absolute()
                .top(px(y))
                .left(px(x))
                .w(px(menu_width))
                .py(px(4.0))
                .flex()
                .flex_col()
                .rounded(px(6.0))
                .bg(theme.colors.chat_list.rgba())
                .border_1()
                .border_color(theme.colors.divider.rgba())
                .occlude();

            let items = [
                ("ctx-cut", "Cut", EditCommand::Cut, has_selection),
                ("ctx-copy", "Copy", EditCommand::Copy, has_selection),
                ("ctx-paste", "Paste", EditCommand::Paste, true),
                (
                    "ctx-select-all",
                    "Select all",
                    EditCommand::SelectAll,
                    has_text,
                ),
            ];
            for (id, label, command, enabled) in items {
                let mut item = div()
                    .id(id)
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(10.0))
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(if enabled {
                        theme.colors.text_primary.rgba()
                    } else {
                        theme.colors.text_muted.rgba()
                    });
                if enabled {
                    item = item
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.colors.hover.rgba()))
                        .on_click(cx.listener(
                            move |view, _event: &gpui::ClickEvent, _window, cx| {
                                view.context_menu_action(command, cx)
                            },
                        ));
                }
                panel = panel.child(item.child(label));
            }
            root = root.child(panel);
        }

        // Dev-only renderer metrics. Added last so it covers dialogs too; it has
        // no hitbox, hitbox-dependent state or focus handle, so it changes
        // nothing else about the frame.
        #[cfg(feature = "debug-overlay")]
        if self.debug_overlay_open {
            root = root.child(crate::client::debug_overlay::overlay(&theme, layout));
        }

        // Keep the animation clock running while either transition is active.
        if self.chat_slide.is_animating(now)
            || self.overlay_anim.is_animating(now)
            || self.closing_anim.is_animating(now)
            || self.menu_anim.is_animating(now)
            || self
                .media_viewer
                .as_ref()
                .is_some_and(|viewer| viewer.is_animating(now))
        {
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
///
/// Background workers mutate [`NetState`] without notifying any view, so the
/// client needs a poll. `cx.refresh()` forces an uncached repaint of every
/// window, which is the right hammer when the screen is idle but a wasted
/// full-frame hitch while a transition is already painting every vsync: those
/// frames read the net state anyway, so they pick the change up within one
/// frame. Skip the forced refresh while a tween is running.
fn refresh_statuses(cx: &mut Context<MainView>) {
    cx.spawn(async move |this: WeakEntity<MainView>, cx: &mut AsyncApp| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
            let Ok(animating) = this.read_with(cx, |view, _| view.is_animating(Instant::now()))
            else {
                // The view is gone; there is nothing left to refresh.
                return;
            };
            if animating {
                continue;
            }
            cx.refresh();
        }
    })
    .detach();
}
