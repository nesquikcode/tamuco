//! Active-chat frame: module root with the shared public types and the
//! high-level frame entry points. The message list, the attachment tiles and
//! the message composer live in the `messages`, `attachments` and `composer`
//! submodules.

pub(crate) mod attach_sheet;
mod attachments;
mod composer;
pub(crate) mod message_selection;
mod messages;
#[cfg(test)]
mod tests;

pub(crate) use attach_sheet::{AttachSheetDraft, SheetDrag};
pub use composer::{
    AttachmentThumbnail, PendingAttachment, pending_attachment, sync_upload_animations,
};

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Div, ListState, Rgba, div, prelude::*, px};
use uuid::Uuid;

use crate::client::display::format_size;
use crate::client::formatting;
use crate::client::frames::chatlist;
use crate::client::frames::main::MainView;
use crate::client::net::{ChatHistoryStatus, NetState, PendingMessage};
use crate::client::theme::{Theme, readable_on};
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{ButtonVariant, IconButton};
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::TextScroll;
use crate::protocol::chat::{ClientChat, ClientMessage};

/// Shared slider geometry: `(left, width)` in window pixels, written by the
/// slider canvas during paint and read by its click handler.
pub type SliderBounds = Rc<Cell<(f32, f32)>>;

/// Snapshot of the chat audio player for the current frame.
#[derive(Clone, Debug)]
pub struct AudioUiState {
    pub server_index: usize,
    pub sha256: String,
    pub position: Duration,
    pub duration: Duration,
    pub playing: bool,
}

/// Active-chat frame: header, message list and the input row.
pub fn render(
    theme: &Theme,
    chat: &ClientChat,
    chats: &Arc<Vec<ClientChat>>,
    messages: &Arc<Vec<ClientMessage>>,
    pending: &Arc<Vec<PendingMessage>>,
    history: &ChatHistoryStatus,
    list_state: &ListState,
    audio_state: Option<&Arc<AudioUiState>>,
    slider_bounds: &SliderBounds,
    draft: &str,
    spans: &[formatting::Span],
    cursor: TextCursor,
    focused: bool,
    scroll: &Rc<TextScroll>,
    attachments: &[PendingAttachment],
    server_index: Option<usize>,
    own_uuid: Option<Uuid>,
    max_message_width: f32,
    media_max_width: f32,
    error: Option<&str>,
    net: &Arc<NetState>,
    mobile: bool,
    cx: &mut Context<MainView>,
) -> Div {
    let can_send = !draft.trim().is_empty() || !attachments.is_empty();
    // Android renders the default font size too large for chat bubbles, so the
    // message text is scaled down a little (but never below a readable floor).
    let message_font_size = if mobile {
        (theme.metrics.font_size * 0.85).max(14.0)
    } else {
        theme.metrics.font_size
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .min_w(px(0.0))
        .bg(theme.colors.chat.rgba())
        .child(header(theme, chat, net.as_ref(), mobile, cx))
        .child(messages::message_list(
            theme,
            chat.uuid,
            messages,
            pending,
            chats,
            history,
            list_state,
            server_index,
            own_uuid,
            max_message_width,
            media_max_width,
            message_font_size,
            audio_state,
            slider_bounds,
            net,
            cx.weak_entity(),
        ))
        .child(composer::input_area(
            theme,
            draft,
            spans,
            cursor,
            focused,
            scroll,
            attachments,
            server_index,
            can_send,
            error,
            net.as_ref(),
            cx,
        ))
}

/// Empty active-chat frame shown while no chat is selected.
pub fn render_empty(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .min_w(px(0.0))
        .bg(theme.colors.chat.rgba())
        .child(
            div()
                .flex()
                .items_center()
                .h(px(chat_header_height(theme)))
                .px(px(theme.metrics.spacing))
                .border_b_1()
                .border_color(theme.border())
                .text_color(theme.colors.text_secondary.rgba())
                .child("Чат не выбран"),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(theme.metrics.small_spacing))
                .child(
                    div()
                        .text_size(px(theme.metrics.title_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child("Добро пожаловать в Tamuco"),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child("Выберите чат, чтобы начать переписку"),
                ),
        )
}

/// Height of the active-chat bar. The theme metric was sized for a desktop
/// title bar and is too tall on phones, especially after `ui_scale`; 80% keeps
/// the avatar, name and member count readable while giving messages more room.
fn chat_header_height(theme: &Theme) -> f32 {
    (theme.metrics.chat_header_height * 0.8).max(24.0)
}

fn header(
    theme: &Theme,
    chat: &ClientChat,
    net: &NetState,
    mobile: bool,
    cx: &mut Context<MainView>,
) -> Div {
    let header_height = chat_header_height(theme);
    let avatar_size = (header_height - 14.0).max(24.0);
    let members = chat.members.len();

    let mut header = div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(theme.metrics.spacing))
        .h(px(header_height))
        .px(px(theme.metrics.spacing))
        .border_b_1()
        .border_color(theme.border());

    if mobile {
        header = header.child(
            IconButton::new("chat-back", theme)
                .variant(ButtonVariant::Ghost)
                .size(32.0)
                .on_click(cx.listener(MainView::back_to_chat_list))
                .child(icon(Icon::Back, theme.colors.text_secondary.rgba(), 20.0)),
        );
    }

    header
        .child(
            div()
                .id("chat-info-avatar")
                .flex_shrink_0()
                .cursor_pointer()
                .on_click(cx.listener(MainView::open_chat_info))
                .child(chatlist::chat_avatar(chat, net, theme, avatar_size)),
        )
        .child(
            div()
                .id("chat-info-title")
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .justify_center()
                .gap(px(1.0))
                .cursor_pointer()
                .on_click(cx.listener(MainView::open_chat_info))
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme.metrics.title_font_size))
                        .line_height(px(theme.metrics.title_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(chat.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .line_height(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child(members_label(members)),
                ),
        )
        // Settings entry point: opens the chat panel on its notification tab.
        .child(
            IconButton::new("chat-settings-button", theme)
                .variant(ButtonVariant::Ghost)
                .size(32.0)
                .on_click(cx.listener(MainView::open_chat_settings))
                .child(icon(Icon::More, theme.colors.text_secondary.rgba(), 18.0)),
        )
}

fn members_label(count: usize) -> String {
    let word = match (count % 10, count % 100) {
        (1, n) if n != 11 => "участник",
        (2..=4, n) if !(12..=14).contains(&n) => "участника",
        _ => "участников",
    };
    format!("{count} {word}")
}

fn with_alpha(mut color: Rgba, alpha: f32) -> Rgba {
    color.a = alpha;
    color
}

/// Translucent scrim for overlays resting on photos and video. The RGB comes
/// from the theme's `overlay_scrim` token (a dark blue-black in every dark
/// and light preset), while `alpha` sets the opacity for this overlay.
pub(super) fn media_scrim(theme: &Theme, alpha: f32) -> Rgba {
    Rgba {
        a: alpha.clamp(0.0, 1.0),
        ..theme.colors.overlay_scrim.rgba()
    }
}

/// Text or icon colour that stays readable on [`media_scrim`].
pub(super) fn media_ink(theme: &Theme, alpha: f32) -> Rgba {
    readable_on(media_scrim(theme, alpha))
}
