//! Active-chat frame: module root with the shared public types and the
//! high-level frame entry points. The message list, the attachment tiles and
//! the message composer live in the `messages`, `attachments` and `composer`
//! submodules.

mod attachments;
mod composer;
mod messages;
#[cfg(test)]
mod tests;

pub use composer::{
    AttachmentThumbnail, PendingAttachment, pending_attachment, sync_upload_animations,
};

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Div, ListState, Rgba, div, prelude::*, px};
use uuid::Uuid;

use crate::client::frames::chatlist;
use crate::client::frames::main::MainView;
use crate::client::net::{ChatHistoryStatus, NetState, PendingMessage};
use crate::client::theme::Theme;
use crate::client::widgets::text_edit::TextCursor;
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
    messages: &Arc<Vec<ClientMessage>>,
    pending: &[PendingMessage],
    history: &ChatHistoryStatus,
    list_state: &ListState,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    draft: &str,
    cursor: TextCursor,
    focused: bool,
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
            &chat.members,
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
            cursor,
            focused,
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
                .border_color(theme.colors.divider.rgba())
                .text_color(theme.colors.text_secondary.rgba())
                .child("No chat selected"),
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
                        .child("Welcome to Tamuco"),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child("Select a chat to start messaging"),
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
        .border_color(theme.colors.divider.rgba());

    if mobile {
        header = header.child(
            div()
                .id("chat-back")
                .flex()
                .items_center()
                .justify_center()
                .size(px(32.0))
                .flex_shrink_0()
                .rounded_full()
                .text_size(px(theme.metrics.title_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(cx.listener(MainView::back_to_chat_list))
                .child("←"),
        );
    }

    header
        .child(chatlist::chat_avatar(chat, net, theme, avatar_size))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .justify_center()
                .gap(px(1.0))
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

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.1} ГБ", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} МБ", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} КБ", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} Б")
    }
}
