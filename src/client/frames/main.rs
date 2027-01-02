//! Root view shared by desktop and mobile: the shared state/types plus the
//! per-responsibility child modules.
#[cfg(feature = "desktop")]
use gpui::AnyWindowHandle;
use gpui::{FocusHandle, ListState, SharedString};
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;
use uuid::Uuid;

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::audio::AudioPlayer;
use crate::client::formatting;
use crate::client::frames::account_dialog::AccountDialogDraft;
use crate::client::frames::account_transfer::AccountTransferDraft;
use crate::client::frames::chat::{AttachSheetDraft, PendingAttachment, SheetDrag, SliderBounds};
use crate::client::frames::chat_dialog::{self, ChatCreateDraft};
use crate::client::frames::chat_info::ChatInfoDraft;
use crate::client::frames::media_viewer;
use crate::client::frames::server_dialog::{self, ServerDialogDraft};
use crate::client::frames::settings::{self, SettingsPage};
use crate::client::links::TamucoLink;
use crate::client::net::{CacheKind, RegistrationRequest};
use crate::client::plugins::{Command, PluginHost};
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::{ContentTypes, TextScroll};

mod account;
mod account_transfer;
mod chat_dialog_actions;
mod chat_info_actions;
mod editing;
mod keys;
mod links;
mod media;
mod messaging;
mod navigation;
mod render;
mod server_edit;
mod settings_actions;
mod state;
#[cfg(feature = "desktop")]
mod window;

pub(crate) use editing::{
    accepts_long_press, field_activate, field_context, field_drag, field_long_press, view_listener,
};
pub(crate) use navigation::{DrawerDrag, drawer_width, register_drawer_gesture};

/// Duration and curve for the mobile chat slide and modal overlays.
const SLIDE_DURATION: Duration = Duration::from_millis(260);
const OVERLAY_DURATION: Duration = Duration::from_millis(180);

/// Context menu appearance: a short fade with a small upward slide.
const MENU_APPEAR: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(130), Easing::EaseOutCubic);
/// Context menu movement when it is retargeted while already open.
const MENU_MOVE: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(160), Easing::EaseInOutCubic);

/// Distance kept between the context menu panel and the window edges.
const MENU_MARGIN: f32 = 8.0;
/// Gap between the context menu panel and the text (or press point) it acts on.
const MENU_GAP: f32 = 8.0;

/// A window-space rectangle `(x, y, width, height)`.
type WindowRect = (f32, f32, f32, f32);

/// Snapshot of a dialog that is playing its closing animation. The live dialog
/// state is cleared immediately; this copy is only rendered until the shared
/// overlay tween reaches zero.
enum ClosingOverlay {
    Account(AccountDialogDraft),
    Transfer(AccountTransferDraft),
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
    /// One text field of the chat-info panel.
    ChatInfo(crate::client::frames::chat_info::ChatInfoField),
    /// One hex color row in the theme editor.
    ThemeColor(usize),
    /// Caption field of the attachment bottom sheet.
    AttachCaption,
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

/// What an open context menu acts on: an editable field with a selection, or
/// a read-only message bubble that can only be copied.
#[derive(Clone)]
enum MenuTarget {
    Field(EditTarget),
    Message(SharedString),
}

/// An open Cut/Copy/Paste menu, positioned in window coordinates.
#[derive(Clone)]
struct ContextMenuState {
    target: MenuTarget,
    /// Press point that opened the menu, in window coordinates. Fields use it
    /// as the panel position; a message bubble falls back to it when the
    /// selected text has no measurable rectangle (a press on whitespace).
    x: f32,
    y: f32,
    /// Window rectangle of the selected text, when the menu acts on a bubble.
    /// The panel is centered over it and placed above (or below) it.
    anchor: Option<WindowRect>,
}

/// Places the context menu panel. With a text rectangle the panel is
/// horizontally centered over it and sits `MENU_GAP` above its top edge; when
/// there is no room above (or no rectangle at all) it goes below. The result is
/// clamped into the window with [`MENU_MARGIN`] on every side.
fn place_context_menu(
    anchor: Option<WindowRect>,
    press: (f32, f32),
    menu_width: f32,
    menu_height: f32,
    viewport_width: f32,
    viewport_height: f32,
) -> (f32, f32) {
    let (x, y) = match anchor {
        Some((left, top, width, height)) => {
            let centered = left + width * 0.5 - menu_width * 0.5;
            let above = top - MENU_GAP - menu_height;
            let y = if above >= MENU_MARGIN {
                above
            } else {
                top + height + MENU_GAP
            };
            (centered, y)
        }
        None => {
            // A field has no text rectangle: aim the panel at the press point.
            let (x, y) = press;
            let above = y - MENU_GAP - menu_height;
            let y = if above >= MENU_MARGIN {
                above
            } else {
                y + MENU_GAP
            };
            (x, y)
        }
    };

    (
        clamp_menu_axis(x, menu_width, viewport_width),
        clamp_menu_axis(y, menu_height, viewport_height),
    )
}

/// Clamps one menu axis into `[MENU_MARGIN, viewport - size - MENU_MARGIN]`.
/// A panel larger than the window sticks to the leading edge instead of
/// producing an inverted range.
fn clamp_menu_axis(start: f32, size: f32, viewport: f32) -> f32 {
    let max = (viewport - size - MENU_MARGIN).max(MENU_MARGIN);
    start.clamp(MENU_MARGIN, max)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditCommand {
    Cut,
    Copy,
    Paste,
    SelectAll,
    Format(formatting::Toggle),
}

/// Root view shared by desktop and mobile.
pub struct MainView {
    #[cfg(feature = "desktop")]
    compact_window: Option<AnyWindowHandle>,
    server_dialog: Option<ServerDialogDraft>,
    account_dialog: Option<AccountDialogDraft>,
    /// Server transfer link and QR code, while the panel is open.
    account_transfer: Option<AccountTransferDraft>,
    /// Server list / switching dialog.
    server_settings_open: bool,
    /// Appearance or memory page opened from the drawer.
    settings_page: Option<SettingsPage>,
    /// Editable copy of the active theme while the appearance page is open.
    theme_edit: Option<settings::ThemeEditDraft>,
    /// Last failure of a settings toggle that writes the config.
    settings_error: Option<String>,
    /// Checked blobs in the Memory page's cache browser, by SHA-256.
    cache_selection: HashSet<String>,
    /// Selected server of the cache browser, by `CacheGroup::key`.
    cache_server: Option<String>,
    /// Kind filter of the cache browser; `None` shows every kind.
    cache_kind: Option<CacheKind>,
    /// True while the cache browser's server dropdown is expanded.
    cache_menu_open: bool,
    /// Digest shown in the cache browser's large preview.
    cache_preview: Option<String>,
    /// Number of tiles the cache grid shows; raised by "Show more".
    cache_limit: usize,
    /// Right-side settings drawer.
    menu_open: bool,
    menu_anim: Tween,
    /// Finger pan currently driving the mobile settings drawer open or closed.
    drawer_drag: DrawerDrag,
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
    /// Chat-info panel of the selected chat, while it is open.
    chat_info: Option<ChatInfoDraft>,
    /// Open/close progress of the chat-info panel.
    chat_info_anim: Tween,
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
    /// Metadata revision the server-name scan last saw, so the per-frame
    /// `adopt_server_metadata` pass can skip the config scan when nothing
    /// advertised changed.
    metadata_revision: Option<u64>,
    /// Text typed into the active-chat input.
    message_draft: String,
    /// Author formatting spans over `message_draft`, in byte offsets.
    message_formatting: Vec<formatting::Span>,
    /// True while the message input owns keyboard focus.
    message_focused: bool,
    /// Caret and selection of the message input.
    message_cursor: TextCursor,
    /// Vertical scroll of the message input once its draft outgrows the box.
    message_scroll: Rc<TextScroll>,
    /// Caret and selection of the recovery password field.
    recovery_cursor: TextCursor,
    /// Field the editing cursor currently belongs to.
    edit_target: Option<EditTarget>,
    /// Open Cut/Copy/Paste menu.
    context_menu: Option<ContextMenuState>,
    /// Animated top-left of the context menu panel, in window coordinates.
    /// Retargeting while the panel is visible glides it to the new anchor.
    menu_x: Tween,
    menu_y: Tween,
    /// Appearance progress of the panel: 0 = hidden, 1 = fully shown.
    menu_appear: Tween,
    /// Set when the menu opens; the next render snaps the panel to its placed
    /// position instead of gliding from a stale one.
    menu_fresh: bool,
    /// Files waiting to be sent with the next message. Uploads start as soon
    /// as a file is picked.
    message_attachments: Vec<PendingAttachment>,
    /// Last attachment or send error shown above the input row.
    message_error: Option<String>,
    /// Set after the attachment sheet's Send once its files were queued into
    /// `message_attachments`: the message is sent automatically as soon as
    /// every attachment is stored on the server. Cleared on upload error, chat
    /// switch and after the send.
    message_auto_submit: bool,
    /// Device media bottom sheet opened by the composer's attach button.
    attach_sheet: Option<AttachSheetDraft>,
    /// Open/close progress of the attachment sheet: 0 = hidden below the
    /// bottom edge, 1 = docked.
    attach_sheet_anim: Tween,
    /// Finger pan currently dragging the attachment sheet down to close it.
    attach_sheet_drag: SheetDrag,
    /// Monotonic serial of sheet drafts; a background import result is only
    /// applied to the draft that started it.
    attach_sheet_serial: u64,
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
    /// Chat deep link from a notification tap that arrived before the chat
    /// list had loaded, with the number of frames spent waiting. A cold start
    /// from a notification needs this: the link is delivered before the first
    /// server answer, so the target chat is not known yet.
    deferred_link: Option<(TamucoLink, u32)>,
    /// Invisible focus anchor. Keeping focus here routes key events through the
    /// root view without adding a full-window hitbox (which would break
    /// dragging the window by the top bar).
    key_focus: FocusHandle,
    /// Client plugins loaded for this build. Server plugin packets are drained
    /// into it at the start of every frame.
    plugins: PluginHost,
    /// Commands returned by `PluginHost::startup`. The view is constructed
    /// without a window or selected chat, so the first `sync_plugins` tick
    /// applies them through the normal UI path.
    pending_plugin_commands: Vec<Command>,
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: f32 = 168.0;
    const HEIGHT: f32 = 60.0;
    const VIEWPORT: (f32, f32) = (800.0, 600.0);

    #[test]
    fn menu_sits_above_the_selected_text_when_there_is_room() {
        // A bubble in the middle of the window.
        let anchor = Some((300.0, 300.0, 100.0, 20.0));
        let (x, y) = place_context_menu(anchor, (0.0, 0.0), WIDTH, HEIGHT, VIEWPORT.0, VIEWPORT.1);
        // Centered on the text: 300 + 50 - 84.
        assert!((x - 266.0).abs() < 0.5);
        // Just above it: 300 - 8 - 60.
        assert!((y - 232.0).abs() < 0.5);
    }

    #[test]
    fn menu_drops_below_the_text_near_the_top_edge() {
        let anchor = Some((300.0, 40.0, 100.0, 20.0));
        let (_, y) = place_context_menu(anchor, (0.0, 0.0), WIDTH, HEIGHT, VIEWPORT.0, VIEWPORT.1);
        // 40 - 8 - 60 is negative, so the panel goes under the text.
        assert!((y - 68.0).abs() < 0.5);
    }

    #[test]
    fn menu_is_clamped_into_the_window() {
        // A selection hard against the right edge.
        let anchor = Some((760.0, 300.0, 40.0, 20.0));
        let (x, _) = place_context_menu(anchor, (0.0, 0.0), WIDTH, HEIGHT, VIEWPORT.0, VIEWPORT.1);
        assert!((x - (VIEWPORT.0 - WIDTH - MENU_MARGIN)).abs() < 0.5);

        // A press point near the top-left corner (no text rectangle).
        let (x, y) = place_context_menu(None, (2.0, 2.0), WIDTH, HEIGHT, VIEWPORT.0, VIEWPORT.1);
        assert!((x - MENU_MARGIN).abs() < 0.5);
        assert!((y - (2.0 + MENU_GAP)).abs() < 0.5);
    }

    #[test]
    fn field_menu_prefers_the_press_point_above() {
        let (x, y) =
            place_context_menu(None, (120.0, 400.0), WIDTH, HEIGHT, VIEWPORT.0, VIEWPORT.1);
        assert!((x - 120.0).abs() < 0.5);
        assert!((y - (400.0 - MENU_GAP - HEIGHT)).abs() < 0.5);

        // Near the top the panel flips below the press point.
        let (_, y) = place_context_menu(None, (120.0, 10.0), WIDTH, HEIGHT, VIEWPORT.0, VIEWPORT.1);
        assert!((y - (10.0 + MENU_GAP)).abs() < 0.5);
    }
}
