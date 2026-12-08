//! Chat message list: the virtualized row builder, author grouping, message
//! rows with avatars and timestamps, outbox rows and the history control.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Bounds, Div, ElementId, FontId, ListState, PathBuilder, Pixels, Rgba,
    SharedString, WeakEntity, Window, canvas, div, ease_in_out, list, point, prelude::*, px,
};
use uuid::Uuid;

use super::attachments::{attachment_content_width, attachments_container, media_only};
use super::*;
use crate::client::avatar;
use crate::client::display;
use crate::client::frames::main::view_listener;
use crate::client::net::{ChatHistoryStatus, NetState, PendingMessage};
use crate::client::theme::Theme;
use crate::protocol::chat::{ClientChatMember, ClientMessage};

/// Break a run of same-author messages after this many milliseconds, so a nick
/// is repeated when the conversation resumes after a pause.
pub(super) const MESSAGE_GROUP_WINDOW_MS: u64 = 5 * 60 * 1_000;

/// Line box of message text relative to its font size. The default is the
/// golden ratio (1.618), which leaves almost a whole line between wrapped
/// lines; 1.2 keeps the leading at a fifth of a line.
const MESSAGE_LINE_HEIGHT: f32 = 1.2;

/// Whether `message` begins a new author run: the first message always does,
/// as does a switch of author or a pause longer than the group window.
pub(super) fn starts_message_group(
    previous: Option<&ClientMessage>,
    message: &ClientMessage,
) -> bool {
    previous.is_none_or(|previous| {
        previous.uuid != message.uuid
            || message.sent_at.saturating_sub(previous.sent_at) > MESSAGE_GROUP_WINDOW_MS
    })
}

pub(super) fn message_list(
    theme: &Theme,
    chat_uuid: Uuid,
    messages: &Arc<Vec<ClientMessage>>,
    pending: &[PendingMessage],
    members: &[ClientChatMember],
    history: &ChatHistoryStatus,
    list_state: &ListState,
    server_index: Option<usize>,
    own_uuid: Option<Uuid>,
    max_message_width: f32,
    media_max_width: f32,
    message_font_size: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &Arc<NetState>,
    view: WeakEntity<MainView>,
) -> gpui::AnyElement {
    // The list owns the scroll container: only rows inside the viewport (plus
    // a small overdraw) are built and laid out, so a long history costs the
    // same per frame as a short one.
    let theme = theme.clone();
    let messages = messages.clone();
    let pending = pending.to_vec();
    let history = history.clone();
    let audio_state = audio_state.cloned();
    let slider_bounds = slider_bounds.clone();
    let net = net.clone();
    let members = members.to_vec();
    let gap = theme.metrics.small_spacing;
    // Message rows are separated by half the small gap: the nick and the
    // avatar already break a run, so the old full gap read as a blank line.
    let row_gap = (gap * 0.5).max(2.0);
    let horizontal_padding = theme.metrics.spacing;
    let vertical_padding = theme.metrics.small_spacing;

    // Nothing to show yet: keep the plain centered hint (with the history
    // control, so a retry stays reachable) instead of an empty virtual list.
    if messages.is_empty() && pending.is_empty() {
        let text = if history.loading {
            "Загрузка истории…"
        } else if history.error.is_some() {
            "Не удалось загрузить историю"
        } else {
            "Пока нет сообщений"
        };
        return div()
            .id("message-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(vertical_padding))
            .px(px(horizontal_padding))
            .py(px(vertical_padding))
            .child(history_control(&theme, &history, &view))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_muted.rgba())
                    .child(text),
            )
            .into_any_element();
    }

    // Item 0 is the history control; the view's sync keeps that offset in
    // step with prepended pages.
    let last_index = messages.len().saturating_sub(1);
    let view = view.clone();
    list(list_state.clone(), move |ix, window, _cx| {
        let row = if ix == 0 {
            history_control(&theme, &history, &view).into_any_element()
        } else if ix <= messages.len() {
            let index = ix - 1;
            let message = &messages[index];
            let previous = index
                .checked_sub(1)
                .and_then(|previous| messages.get(previous));
            let starts_group = starts_message_group(previous, message);
            let row = message_row(
                &theme,
                message,
                &members,
                server_index,
                own_uuid,
                starts_group,
                max_message_width,
                media_max_width,
                message_font_size,
                audio_state.as_ref(),
                &slider_bounds,
                net.as_ref(),
                &view,
                window,
            );
            // Only the newest received message fades in. Older rows keep their
            // plain element, so loading a page or opening a chat does not
            // animate the whole history at once. Own messages are skipped
            // while the outbox row is on screen to avoid a blink on echo.
            if index == last_index && own_uuid != Some(message.uuid) {
                fade_in_row(row, format!("message-{}-{}", chat_uuid, message.uuid))
                    .into_any_element()
            } else {
                row.into_any_element()
            }
        } else {
            let pending_index = ix - 1 - messages.len();
            let message = &pending[pending_index];
            fade_in_row(
                pending_row(
                    &theme,
                    message,
                    server_index,
                    max_message_width,
                    media_max_width,
                    message_font_size,
                    audio_state.as_ref(),
                    &slider_bounds,
                    net.as_ref(),
                    &view,
                    window,
                ),
                format!("pending-{}-{}", chat_uuid, message.client_msg_id),
            )
            .into_any_element()
        };

        // The list lays items out back to back; spacing lives on the wrapper
        // instead of a flex gap. `w_full` keeps the list row as wide as the
        // viewport so own messages still align to the right edge.
        div().w_full().pb(px(row_gap)).child(row).into_any_element()
    })
    .flex_1()
    .min_h(px(0.0))
    .px(px(horizontal_padding))
    .py(px(vertical_padding))
    .into_any_element()
}

/// Applies the shared message entrance animation: fade in and rise a few
/// pixels. The element ID keeps the animation from replaying on every frame.
fn fade_in_row(row: Div, id: String) -> impl IntoElement {
    row.with_animation(
        ElementId::Name(id.into()),
        Animation::new(Duration::from_millis(180)).with_easing(ease_in_out),
        |row, progress| row.opacity(progress).mt(px((1.0 - progress) * 8.0)),
    )
}

/// Identity of one `wrapped_text_width` result: shaping depends on the text,
/// the pixel size, the wrap width and the resolved font, and on nothing else.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct WrappedWidthKey {
    text: SharedString,
    font_size_bits: u32,
    max_width_bits: u32,
    font_id: FontId,
}

impl WrappedWidthKey {
    pub(super) fn new(text: SharedString, font_size: f32, max_width: f32, font_id: FontId) -> Self {
        Self {
            text,
            font_size_bits: font_size.to_bits(),
            max_width_bits: max_width.to_bits(),
            font_id,
        }
    }
}

/// Upper bound on the memoized widths. The visible list is a few dozen rows
/// at most; the extra room absorbs scrolling and a couple of layout widths,
/// and a full clear is cheap when it does happen.
pub(super) const WRAPPED_WIDTH_CACHE_CAPACITY: usize = 512;

/// Memoizes converged wrapped widths across frames. `shape_text` shapes the
/// whole paragraph on every call (the text system's own layout cache does not
/// survive a frame for an element that is rebuilt), and every visible row is
/// measured once or twice, so without this the same strings were shaped again
/// on each frame of scrolling, typing or animation.
#[derive(Default)]
pub(super) struct WrappedWidthCache {
    widths: HashMap<WrappedWidthKey, f32>,
}

impl WrappedWidthCache {
    pub(super) fn get(&self, key: &WrappedWidthKey) -> Option<f32> {
        self.widths.get(key).copied()
    }

    pub(super) fn insert(&mut self, key: WrappedWidthKey, width: f32) {
        if self.widths.len() >= WRAPPED_WIDTH_CACHE_CAPACITY {
            self.widths.clear();
        }
        self.widths.insert(key, width);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.widths.len()
    }
}

thread_local! {
    static WRAPPED_WIDTHS: RefCell<WrappedWidthCache> =
        RefCell::new(WrappedWidthCache::default());
}

/// Width of the widest visual row of `text` when wrapped to `max_width`.
///
/// `WrappedLineLayout` reports the wrap width for a wrapped paragraph, which
/// makes the bubble as wide as the available space even when every row is
/// short. The row ends are the glyph positions recorded at each wrap boundary,
/// the same values gpui uses for painting and hit testing.
fn wrapped_text_width(window: &Window, text: &str, font_size: f32, max_width: f32) -> f32 {
    if text.is_empty() || max_width <= 0.0 {
        return 0.0;
    }

    let font_size = px(font_size.max(1.0));
    let style = window.text_style();
    let run = style.to_run(text.len());
    let font_id = window.text_system().resolve_font(&run.font);
    let key = WrappedWidthKey::new(
        SharedString::from(text.to_string()),
        f32::from(font_size),
        max_width,
        font_id,
    );
    if let Some(width) = WRAPPED_WIDTHS.with(|cache| cache.borrow().get(&key)) {
        return width;
    }

    let width = measure_wrapped_text_width(window, text, &run, font_size, max_width);

    WRAPPED_WIDTHS.with(|cache| cache.borrow_mut().insert(key, width));
    width
}

fn measure_wrapped_text_width(
    window: &Window,
    text: &str,
    run: &gpui::TextRun,
    font_size: Pixels,
    max_width: f32,
) -> f32 {
    let mut width = max_width;

    // Re-shaping at the measured width can break a row differently, so shrink
    // until the widest row stops moving. Widths never grow, so this converges.
    for _ in 0..4 {
        let Ok(lines) = window.text_system().shape_text(
            SharedString::from(text.to_string()),
            font_size,
            std::slice::from_ref(run),
            Some(px(width)),
            None,
        ) else {
            return width;
        };

        let mut widest = 0.0_f32;
        for line in &lines {
            let runs = line.runs();
            let mut row_start = 0.0_f32;
            for boundary in line.wrap_boundaries() {
                let Some(run) = runs.get(boundary.run_ix) else {
                    continue;
                };
                let Some(glyph) = run.glyphs.get(boundary.glyph_ix) else {
                    continue;
                };
                let row_end = f32::from(glyph.position.x);
                widest = widest.max(row_end - row_start);
                row_start = row_end;
            }
            widest = widest.max(f32::from(line.unwrapped_layout.width) - row_start);
        }

        if widest <= 0.0 {
            return width;
        }
        if widest >= width - 0.5 {
            return width;
        }
        width = widest;
    }

    width
}

fn pending_row(
    theme: &Theme,
    message: &PendingMessage,
    server_index: Option<usize>,
    max_message_width: f32,
    media_max_width: f32,
    message_font_size: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &NetState,
    view: &WeakEntity<MainView>,
    window: &Window,
) -> Div {
    let avatar_size = message_avatar_size(theme);
    let avatar_gap = theme.metrics.small_spacing;
    let bubble_max_width = (max_message_width - avatar_size - avatar_gap).max(96.0);
    let text_padding = (theme.metrics.spacing - 2.0).max(4.0);
    let mut bubble = div()
        .flex()
        .flex_col()
        .gap(px((text_padding * 0.75).max(4.0)))
        .max_w(px(bubble_max_width))
        .rounded(px(theme.metrics.corner_radius))
        .bg(theme.colors.message_own.rgba());

    let attachment_max_width = media_max_width.min(bubble_max_width - 4.0).max(64.0);
    let attachment_width = attachment_content_width(&message.attachments, attachment_max_width);
    let text = message.content.text.trim();
    let text_width = if text.is_empty() {
        0.0
    } else {
        wrapped_text_width(
            window,
            text,
            message_font_size,
            (bubble_max_width - text_padding * 2.0).max(32.0),
        )
    };
    let bubble_width = (text_width + text_padding * 2.0).max(attachment_width + 4.0);
    if bubble_width > 1.0 {
        bubble = bubble.w(px((bubble_width + 1.0).ceil()));
    }

    if !text.is_empty() {
        bubble = bubble.child(
            div()
                .px(px(text_padding))
                .pt(px(text_padding))
                .pb(px(0.0))
                .min_w(px(0.0))
                .line_height(px(message_font_size * MESSAGE_LINE_HEIGHT))
                .text_size(px(message_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(text.to_string()),
        );
    }

    if !message.attachments.is_empty() {
        bubble = bubble.child(attachments_container(
            theme,
            &message.attachments,
            server_index,
            attachment_max_width,
            window,
            audio_state,
            slider_bounds,
            None,
            net,
            view,
        ));
    }

    let status_top_padding = if text.is_empty() && message.attachments.is_empty() {
        text_padding
    } else {
        0.0
    };
    bubble = bubble.child(
        div()
            .px(px(text_padding))
            .pt(px(status_top_padding))
            .pb(px(text_padding))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(pending_spinner(
                theme,
                12.0,
                format!("pending-spinner-{}", message.client_msg_id),
            ))
            .child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_secondary.rgba())
                    .child("Отправка…"),
            ),
    );

    let mut content = div()
        .flex()
        .flex_col()
        .min_w(px(0.0))
        .items_end()
        .gap(px(2.0));
    content = content.child(bubble);

    // Pending messages are always ours: no avatar and no nick, so the row is
    // just the bubble pushed to the right edge.
    div()
        .flex()
        .w_full()
        .items_start()
        .justify_end()
        .child(content)
}

/// Small rotating arc shown while a message waits for the server echo.
///
/// The rotation is driven by an animation with an fps cap rather than by
/// `request_animation_frame` on every paint: an unconfirmed message can stay in
/// the outbox for as long as the server is unreachable, and an uncapped
/// spinner would then repaint the whole view at the display refresh rate
/// forever.
fn pending_spinner(theme: &Theme, size: f32, id: String) -> impl IntoElement {
    let track = theme.colors.text_secondary.rgba();
    let spinner = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let phase = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| (elapsed.as_millis() % 800) as f32 / 800.0)
                .unwrap_or(0.0);
            paint_spinner(bounds, phase, track, window);
        },
    )
    .size(px(size));

    spinner.with_animation(
        ElementId::Name(id.into()),
        Animation::new(Duration::from_millis(800))
            .repeat()
            .with_max_fps(20.0),
        |spinner, _| spinner,
    )
}

fn paint_spinner(bounds: Bounds<Pixels>, phase: f32, color: Rgba, window: &mut Window) {
    let diameter = f32::from(bounds.size.width).min(f32::from(bounds.size.height));
    let thickness = 2.0;
    let radius = (diameter - thickness) / 2.0 - 1.0;
    if radius <= 0.0 {
        return;
    }

    let center = bounds.center();
    let center_x = f32::from(center.x);
    let center_y = f32::from(center.y);
    let radii = point(px(radius), px(radius));
    let start_angle = -std::f32::consts::FRAC_PI_2 + phase * std::f32::consts::TAU;
    let sweep = std::f32::consts::TAU * 0.35;
    let end_angle = start_angle + sweep;

    let mut builder = PathBuilder::stroke(px(thickness));
    builder.move_to(point(
        px(center_x + radius * start_angle.cos()),
        px(center_y + radius * start_angle.sin()),
    ));
    builder.arc_to(
        radii,
        px(0.0),
        false,
        true,
        point(
            px(center_x + radius * end_angle.cos()),
            px(center_y + radius * end_angle.sin()),
        ),
    );
    if let Ok(path) = builder.build() {
        window.paint_path(path, with_alpha(color, 0.9));
    }
}

fn history_control(theme: &Theme, history: &ChatHistoryStatus, view: &WeakEntity<MainView>) -> Div {
    let row = div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(theme.metrics.small_spacing))
        .min_h(px(24.0))
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_muted.rgba());

    if history.loading {
        return row.child("Загрузка истории…");
    }
    if history.error.is_some() {
        return row.child("История не загрузилась").child(
            div()
                .id("history-retry")
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(theme.colors.input.rgba())
                .text_color(theme.colors.text_secondary.rgba())
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(view_listener(view, |view, _: &gpui::ClickEvent, _, cx| {
                    view.retry_history(cx);
                }))
                .child("Повторить"),
        );
    }
    if history.has_more {
        return row.child(
            div()
                .id("history-older")
                .px(px(10.0))
                .py(px(3.0))
                .rounded(px(theme.metrics.corner_radius))
                .bg(theme.colors.input.rgba())
                .text_color(theme.colors.text_secondary.rgba())
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(view_listener(view, |view, _: &gpui::ClickEvent, _, cx| {
                    view.load_older_history(cx);
                }))
                .child("Загрузить ещё"),
        );
    }
    if history.loaded {
        return row.child("Начало истории");
    }

    div().h(px(0.0))
}

/// Local wall-clock time of a message as `HH:MM`. Conversion failures
/// (for example a timestamp that does not fit in `i64`) hide the label.
pub(super) fn message_time_label(sent_at: u64) -> String {
    let Ok(millis) = i64::try_from(sent_at) else {
        return String::new();
    };
    let Ok(timestamp) = jiff::Timestamp::from_millisecond(millis) else {
        return String::new();
    };
    timestamp
        .to_zoned_datetime(system_time_zone().clone())
        .strftime("%H:%M")
        .to_string()
}

/// System time zone resolved once. `TimeZone::system()` runs a platform
/// heuristic (it may stat the zoneinfo database), and the message list would
/// otherwise repeat it for every visible row on every frame.
fn system_time_zone() -> &'static jiff::tz::TimeZone {
    static ZONE: std::sync::OnceLock<jiff::tz::TimeZone> = std::sync::OnceLock::new();
    ZONE.get_or_init(jiff::tz::TimeZone::system)
}

fn message_row(
    theme: &Theme,
    message: &ClientMessage,
    members: &[ClientChatMember],
    server_index: Option<usize>,
    own_uuid: Option<Uuid>,
    starts_group: bool,
    max_message_width: f32,
    media_max_width: f32,
    message_font_size: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &NetState,
    view: &WeakEntity<MainView>,
    window: &Window,
) -> Div {
    let author = display::user_name(Some(&message.author.text), message.uuid);
    let own = own_uuid == Some(message.uuid);
    let avatar_size = message_avatar_size(theme);
    let avatar_gap = theme.metrics.small_spacing;
    // The avatar column is reserved on every row of a run, so bubbles stay
    // aligned whether or not the avatar is painted on this particular row.
    let bubble_max_width = (max_message_width - avatar_size - avatar_gap).max(96.0);
    let text_padding = (theme.metrics.spacing - 2.0).max(4.0);
    // Nick, text and timestamp read as one block, but the rows need a visible
    // gap: the line boxes alone left only their own leading (one or two
    // pixels), which looked tighter than the text's inset from the bubble
    // edge. Most of the horizontal inset, with the line leading on top of it,
    // lands on the same optical distance.
    let block_gap = (text_padding * 0.75).max(4.0);

    let mut bubble = div()
        .flex()
        .flex_col()
        .gap(px(block_gap))
        .max_w(px(bubble_max_width))
        .rounded(px(theme.metrics.corner_radius))
        .bg(if own {
            theme.colors.message_own.rgba()
        } else {
            theme.colors.message_other.rgba()
        });

    // A wrapped paragraph always reports its wrap width, so laying the bubble
    // out from the text's intrinsic width gives every long message the full
    // bubble width and leaves a gap after the last short row. Measure the real
    // row widths instead and give the bubble exactly that width. Every media
    // tile is sized independently by its own aspect ratio.
    let attachment_max_width = media_max_width.min(bubble_max_width - 4.0).max(64.0);
    let attachment_width = attachment_content_width(&message.attachments, attachment_max_width);
    let text = message.content.text.trim();
    let text_width = if text.is_empty() {
        0.0
    } else {
        wrapped_text_width(
            window,
            text,
            message_font_size,
            (bubble_max_width - text_padding * 2.0).max(32.0),
        )
    };
    let time_font_size = (theme.metrics.small_font_size * 0.85).max(9.0);
    let time_label = message_time_label(message.sent_at);
    // A message that carries nothing but photos/videos has no text line, so the
    // timestamp is painted over its last tile instead of taking a row under the
    // media. Any other message keeps the usual timestamp row.
    let overlay_time =
        (media_only(&message.attachments) && !time_label.is_empty()).then_some(time_label.as_str());
    // Everything but an overlay keeps a separate timestamp row under the text,
    // pushed to the bottom-right corner of the bubble.
    let has_time_row = !time_label.is_empty() && overlay_time.is_none();
    // Reserve room for the timestamp even when the message itself is short,
    // so it never wraps or gets clipped at the bubble edge. An overlaid
    // timestamp does not widen the bubble.
    let time_width = if time_label.is_empty() || overlay_time.is_some() {
        0.0
    } else {
        wrapped_text_width(
            window,
            "00:00",
            time_font_size,
            (bubble_max_width - text_padding * 2.0).max(32.0),
        )
    };
    let bubble_width = (text_width + text_padding * 2.0)
        .max(attachment_width + 4.0)
        .max(time_width + text_padding * 2.0);
    if bubble_width > 1.0 {
        bubble = bubble.w(px((bubble_width + 1.0).ceil()));
    }

    // The author's nickname sits inside the bubble, above the text, in the
    // same small face as the timestamp. Only the first message of a run
    // carries it, and own messages never do. Its top inset matches the
    // horizontal one, so the nick does not hug the rounded corner.
    if starts_group && !own {
        bubble = bubble.child(
            div()
                .px(px(text_padding))
                .pt(px(text_padding))
                .pb(px(0.0))
                .line_height(px(time_font_size))
                .text_size(px(time_font_size))
                .text_color(avatar::user_colors(message.uuid).nick)
                .child(author),
        );
    }

    if !text.is_empty() {
        // With a nick above it the text starts right under the nick; the line
        // box already supplies half of the visual leading. Without a nick the
        // text keeps the same inset from the top edge as from the sides. The
        // bottom edge only pads when no timestamp row follows.
        let top_padding = if starts_group && !own {
            0.0
        } else {
            text_padding
        };
        let bottom_padding = if has_time_row || !message.attachments.is_empty() {
            0.0
        } else {
            text_padding
        };
        bubble = bubble.child(
            div()
                .px(px(text_padding))
                .pt(px(top_padding))
                .pb(px(bottom_padding))
                .min_w(px(0.0))
                .line_height(px(message_font_size * MESSAGE_LINE_HEIGHT))
                .text_size(px(message_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(text.to_string()),
        );
    }

    // A message that carries nothing but photos/videos has no text line, so the
    // timestamp is painted over its last tile instead of taking a row under the
    // media. Any other message keeps the usual timestamp row.
    if !message.attachments.is_empty() {
        bubble = bubble.child(attachments_container(
            theme,
            &message.attachments,
            server_index,
            attachment_max_width,
            window,
            audio_state,
            slider_bounds,
            overlay_time,
            net,
            view,
        ));
    }

    if has_time_row {
        // A timestamp alone in the bubble still keeps the same inset on top;
        // under a nick/text/media the row gap already supplies it.
        let top_padding =
            if !text.is_empty() || !message.attachments.is_empty() || (starts_group && !own) {
                0.0
            } else {
                text_padding
            };
        bubble = bubble.child(
            div()
                .flex()
                .justify_end()
                .px(px(text_padding))
                .pt(px(top_padding))
                .pb(px(text_padding))
                .line_height(px(time_font_size))
                .text_size(px(time_font_size))
                .text_color(if own {
                    // Own bubbles sit on the accent colour; white keeps the
                    // timestamp readable there.
                    theme.colors.text_primary.rgba()
                } else {
                    // Lighter than `text_muted`: at the small timestamp size
                    // the muted tone disappeared on the dark bubbles.
                    theme.colors.text_secondary.rgba()
                })
                .child(time_label),
        );
    }

    let mut content = div()
        .flex()
        .flex_col()
        .min_w(px(0.0))
        .gap(px(2.0))
        .when(own, |column| column.items_end())
        .when(!own, |column| column.items_start());
    content = content.child(bubble);

    // Own messages have no avatar and no nick; other-author runs paint one
    // avatar per run, aligned with the first bubble. Later rows of a run keep
    // the same slot empty so their bubbles end on the same edge.
    let avatar = if own {
        None
    } else if starts_group {
        Some(member_avatar(
            theme,
            net,
            members,
            message.uuid,
            &message.author.text,
            avatar_size,
        ))
    } else {
        Some(div().size(px(avatar_size)).flex_shrink_0())
    };

    let mut row = div()
        .flex()
        .w_full()
        .items_start()
        .gap(px(avatar_gap))
        .when(own, |row| row.justify_end())
        .when(!own, |row| row.justify_start());
    match avatar {
        Some(avatar) if !own => row = row.child(avatar).child(content),
        _ => row = row.child(content),
    }
    row
}

/// Side length of the avatar shown next to a message. Smaller than the chat
/// header avatar so a run of messages does not dominate the pane.
fn message_avatar_size(theme: &Theme) -> f32 {
    (theme.metrics.avatar_size * 0.7).max(24.0)
}

/// Round avatar of one chat member. Falls back to the first letter of the nick
/// when the avatar is not downloaded or cannot be decoded.
fn member_avatar(
    theme: &Theme,
    net: &NetState,
    members: &[ClientChatMember],
    uuid: Uuid,
    name: &str,
    size: f32,
) -> Div {
    let path = members
        .iter()
        .find(|member| member.uuid == uuid)
        .and_then(|member| member.avatar_sha256.as_deref())
        .and_then(|sha256| net.cached_file(sha256));
    let fallback = name
        .trim()
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    let colors = avatar::user_colors(uuid);

    let mut avatar = div()
        .flex_shrink_0()
        .size(px(size))
        .rounded(px(size / 2.0))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(colors.avatar)
        .text_size(px(theme.metrics.small_font_size))
        .text_color(avatar::initial_text_color());
    if let Some(path) = path {
        avatar = avatar.child(avatar::element(&path));
    } else {
        avatar = avatar.child(fallback);
    }
    avatar
}
