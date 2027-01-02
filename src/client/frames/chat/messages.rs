//! Chat message list: the virtualized row builder, author grouping, message
//! rows with avatars and timestamps, outbox rows and the history control.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Bounds, DispatchPhase, Div, ElementId, FontId, FontStyle,
    FontWeight, Hsla, ListState, LongPressEvent, MouseButton, MouseDownEvent, PathBuilder, Pixels,
    Rgba, SharedString, StyledText, TextRun, TouchPhase, UnderlineStyle, WeakEntity, Window,
    canvas, div, ease_in_out, list, point, prelude::*, px, rgba,
};
use uuid::Uuid;

use super::attachments::{attachment_content_width, attachments_container, media_only};
use super::message_selection::{self, MessageTextLayout, SelectableMessageText};
use super::*;
use crate::client::avatar;
use crate::client::display;
use crate::client::formatting;
use crate::client::frames::main::{accepts_long_press, view_listener};
use crate::client::links::{Link, LinkKind};
use crate::client::net::{ChatHistoryStatus, NetState, PendingMessage};
use crate::client::theme::{Theme, fade, mix};
use crate::client::widgets::kit::{Button, ButtonSize, ButtonVariant};
use crate::protocol::chat::{ClientChat, ClientChatMember, ClientMessage};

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

#[allow(clippy::too_many_arguments)]
pub(super) fn message_list(
    theme: &Theme,
    chat_uuid: Uuid,
    messages: &Arc<Vec<ClientMessage>>,
    pending: &Arc<Vec<PendingMessage>>,
    chats: &Arc<Vec<ClientChat>>,
    history: &ChatHistoryStatus,
    list_state: &ListState,
    server_index: Option<usize>,
    own_uuid: Option<Uuid>,
    max_message_width: f32,
    media_max_width: f32,
    message_font_size: f32,
    audio_state: Option<&Arc<AudioUiState>>,
    slider_bounds: &SliderBounds,
    net: &Arc<NetState>,
    view: WeakEntity<MainView>,
) -> gpui::AnyElement {
    // The list owns the scroll container: only rows inside the viewport (plus
    // a small overdraw) are built and laid out, so a long history costs the
    // same per frame as a short one.
    //
    // A bubble selection outlives a frame, so advance its frame stamp first:
    // this drops one that belongs to another chat or to a row the virtualized
    // list stopped painting.
    message_selection::begin_frame(chat_uuid);
    let theme = theme.clone();
    let messages = messages.clone();
    // The outbox, chat snapshot and audio snapshot are shared handles: the
    // row closure lives as long as the frame's element tree, so it owns one
    // `Arc` bump each instead of copying the vectors every frame.
    let pending = pending.clone();
    let chats = chats.clone();
    let history = history.clone();
    let audio_state = audio_state.cloned();
    let slider_bounds = slider_bounds.clone();
    let net = net.clone();
    // Members come from the frame's chat snapshot; resolving the chat once
    // avoids copying the member list (and its strings) on every frame.
    let chat_position = chats.iter().position(|chat| chat.uuid == chat_uuid);
    let gap = theme.metrics.small_spacing;
    // Message rows are separated by half the small gap: the nick and the
    // avatar already break a run, so the old full gap read as a blank line.
    // A row that starts a new run adds the other half on top, so a change of
    // author (or a pause) reads as a break while a run stays tight.
    let row_gap = (gap * 0.5).max(2.0);
    let group_gap = row_gap;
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
        // Extra space above a row that opens a new author run.
        let mut new_group = false;
        let row = if ix == 0 {
            history_control(&theme, &history, &view).into_any_element()
        } else if ix <= messages.len() {
            let index = ix - 1;
            let message = &messages[index];
            let previous = index
                .checked_sub(1)
                .and_then(|previous| messages.get(previous));
            let starts_group = starts_message_group(previous, message);
            new_group = starts_group && index > 0;
            let members = chat_position
                .and_then(|position| chats.get(position))
                .map(|chat| &chat.members[..])
                .unwrap_or(&[]);
            let row = message_row(
                &theme,
                chat_uuid,
                message,
                members,
                server_index,
                own_uuid,
                starts_group,
                max_message_width,
                media_max_width,
                message_font_size,
                audio_state.as_deref(),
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
                fade_in_row(
                    row,
                    row_element_id(RowIdKind::MessageFade, chat_uuid, message.uuid),
                )
                .into_any_element()
            } else {
                row.into_any_element()
            }
        } else {
            let pending_index = ix - 1 - messages.len();
            // The first outbox row opens a run unless the last confirmed
            // message is also ours.
            new_group = pending_index == 0
                && messages
                    .last()
                    .is_some_and(|last| Some(last.uuid) != own_uuid);
            let message = &pending[pending_index];
            fade_in_row(
                pending_row(
                    &theme,
                    chat_uuid,
                    message,
                    server_index,
                    max_message_width,
                    media_max_width,
                    message_font_size,
                    audio_state.as_deref(),
                    &slider_bounds,
                    net.as_ref(),
                    &view,
                    window,
                ),
                row_element_id(RowIdKind::PendingFade, chat_uuid, message.client_msg_id),
            )
            .into_any_element()
        };

        // The list lays items out back to back; spacing lives on the wrapper
        // instead of a flex gap. `w_full` keeps the list row as wide as the
        // viewport so own messages still align to the right edge.
        div()
            .w_full()
            .when(new_group, |row| row.pt(px(group_gap)))
            .pb(px(row_gap))
            .child(row)
            .into_any_element()
    })
    .flex_1()
    .min_h(px(0.0))
    .px(px(horizontal_padding))
    .py(px(vertical_padding))
    .into_any_element()
}

/// Applies the shared message entrance animation: fade in and rise a few
/// pixels. The element ID keeps the animation from replaying on every frame.
fn fade_in_row(row: Div, id: SharedString) -> impl IntoElement {
    row.with_animation(
        ElementId::Name(id),
        Animation::new(Duration::from_millis(180)).with_easing(ease_in_out),
        |row, progress| row.opacity(progress).mt(px((1.0 - progress) * 8.0)),
    )
}

/// Kinds of per-row element name that are formatted from UUIDs. Every one of
/// them used to format two UUIDs again on each frame the row was built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum RowIdKind {
    MessageFade,
    PendingFade,
    MessageText,
    PendingText,
    PendingSpinner,
}

/// Upper bound on the memoized row element ids. The visible list holds a few
/// dozen rows; clearing only costs one format per id, never a visual change.
pub(super) const ROW_ID_CACHE_CAPACITY: usize = 256;

thread_local! {
    static ROW_ELEMENT_IDS: RefCell<HashMap<(RowIdKind, Uuid, Uuid), SharedString>> =
        RefCell::new(HashMap::new());
}

/// Stable element name of a row part, formatted once per message and reused on
/// every frame so the name and its animation identity stay identical across
/// frames without formatting UUIDs per row per frame.
pub(super) fn row_element_id(kind: RowIdKind, chat: Uuid, message: Uuid) -> SharedString {
    ROW_ELEMENT_IDS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(id) = cache.get(&(kind, chat, message)) {
            return id.clone();
        }
        if cache.len() >= ROW_ID_CACHE_CAPACITY {
            cache.clear();
        }
        let id: SharedString = match kind {
            RowIdKind::MessageFade => format!("message-{chat}-{message}").into(),
            RowIdKind::PendingFade => format!("pending-{chat}-{message}").into(),
            RowIdKind::MessageText => format!("message-text-{message}").into(),
            RowIdKind::PendingText => format!("pending-text-{message}").into(),
            RowIdKind::PendingSpinner => format!("pending-spinner-{message}").into(),
        };
        cache.insert((kind, chat, message), id.clone());
        id
    })
}

/// Test-only: number of memoized row element ids held on this thread.
#[cfg(test)]
pub(super) fn row_id_cache_len() -> usize {
    ROW_ELEMENT_IDS.with(|cache| cache.borrow().len())
}

/// Measured geometry of a wrapped paragraph.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct WrappedText {
    /// Width of the widest visual row.
    pub widest: f32,
    /// Number of visual rows at that width.
    pub rows: usize,
    /// Width of the final visual row, which the timestamp may share.
    pub last_row: f32,
}

/// Identity of one `wrapped_text_metrics` result: shaping depends on the text,
/// the pixel size, the wrap width, the resolved font and the run formatting
/// (bold and mono faces advance differently), and on nothing else.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct WrappedWidthKey {
    text: SharedString,
    font_size_bits: u32,
    max_width_bits: u32,
    font_id: FontId,
    /// Fingerprint of the run list handed to shaping; `0` for plain text.
    formatting_hash: u64,
}

impl WrappedWidthKey {
    pub(super) fn new(
        text: SharedString,
        font_size: f32,
        max_width: f32,
        font_id: FontId,
        formatting_hash: u64,
    ) -> Self {
        Self {
            text,
            font_size_bits: font_size.to_bits(),
            max_width_bits: max_width.to_bits(),
            font_id,
            formatting_hash,
        }
    }

    fn probe(&self) -> WrappedWidthProbe<'_> {
        WrappedWidthProbe {
            text: self.text.as_ref(),
            font_size_bits: self.font_size_bits,
            max_width_bits: self.max_width_bits,
            font_id: self.font_id,
            formatting_hash: self.formatting_hash,
        }
    }
}

/// Borrowed view of a width identity. Looking a row up with this borrows the
/// row text instead of allocating a `SharedString` for the key first, so a
/// cache hit costs no allocation at all.
#[derive(Clone, Copy)]
struct WrappedWidthProbe<'a> {
    text: &'a str,
    font_size_bits: u32,
    max_width_bits: u32,
    font_id: FontId,
    formatting_hash: u64,
}

impl WrappedWidthProbe<'_> {
    fn hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.text.hash(&mut hasher);
        self.font_size_bits.hash(&mut hasher);
        self.max_width_bits.hash(&mut hasher);
        self.font_id.hash(&mut hasher);
        self.formatting_hash.hash(&mut hasher);
        hasher.finish()
    }

    fn matches(&self, key: &WrappedWidthKey) -> bool {
        key.font_size_bits == self.font_size_bits
            && key.max_width_bits == self.max_width_bits
            && key.font_id == self.font_id
            && key.formatting_hash == self.formatting_hash
            && key.text.as_ref() == self.text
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
///
/// Buckets are keyed by the hash of the identity so the lookup can compare
/// borrow-checked fields; two different texts that collide share a bucket and
/// are told apart by [`WrappedWidthProbe::matches`].
#[derive(Default)]
pub(super) struct WrappedWidthCache {
    entries: HashMap<u64, Vec<(WrappedWidthKey, WrappedText)>>,
    len: usize,
}

impl WrappedWidthCache {
    fn lookup(&self, probe: &WrappedWidthProbe<'_>) -> Option<WrappedText> {
        let bucket = self.entries.get(&probe.hash())?;
        bucket
            .iter()
            .find(|(key, _)| probe.matches(key))
            .map(|(_, text)| *text)
    }

    #[cfg(test)]
    pub(super) fn get(&self, key: &WrappedWidthKey) -> Option<WrappedText> {
        self.lookup(&key.probe())
    }

    pub(super) fn insert(&mut self, key: WrappedWidthKey, text: WrappedText) {
        if self.len >= WRAPPED_WIDTH_CACHE_CAPACITY {
            self.entries.clear();
            self.len = 0;
        }
        let bucket = self.entries.entry(key.probe().hash()).or_default();
        if let Some(entry) = bucket.iter_mut().find(|(existing, _)| *existing == key) {
            entry.1 = text;
            return;
        }
        bucket.push((key, text));
        self.len += 1;
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.len
    }
}

/// Test-only access to the bucket layout. A real 64-bit hash collision cannot
/// be produced in a test, so these helpers place two distinct identities into
/// one bucket the way a collision would and read them back through the same
/// bucket scan `lookup` uses.
#[cfg(test)]
impl WrappedWidthCache {
    /// Number of hash buckets holding entries. Smaller than `len()` only when
    /// two identities share a bucket.
    pub(super) fn bucket_count(&self) -> usize {
        self.entries.len()
    }

    /// Appends `key` to the bucket `template` hashes to, bypassing the hash of
    /// `key` itself. `key` must not already be in the cache.
    pub(super) fn push_into_bucket_of(
        &mut self,
        template: &WrappedWidthKey,
        key: WrappedWidthKey,
        text: WrappedText,
    ) {
        self.entries
            .entry(template.probe().hash())
            .or_default()
            .push((key, text));
        self.len += 1;
    }

    /// Scans the bucket `template` hashes to for `key`, the lookup a colliding
    /// identity would take.
    pub(super) fn bucket_get(
        &self,
        template: &WrappedWidthKey,
        key: &WrappedWidthKey,
    ) -> Option<WrappedText> {
        let probe = key.probe();
        self.entries
            .get(&template.probe().hash())?
            .iter()
            .find(|(stored, _)| probe.matches(stored))
            .map(|(_, text)| *text)
    }
}

thread_local! {
    static WRAPPED_WIDTHS: RefCell<WrappedWidthCache> =
        RefCell::new(WrappedWidthCache::default());
}

/// Geometry of `text` when wrapped to `max_width`.
///
/// `WrappedLineLayout` reports the wrap width for a wrapped paragraph, which
/// makes the bubble as wide as the available space even when every row is
/// short. The row ends are the glyph positions recorded at each wrap boundary,
/// the same values gpui uses for painting and hit testing. The row count and
/// the last row's width let the message timestamp share that row when it fits.
///
/// `runs` must be the exact run list the bubble paints, so a bold or mono span
/// wraps at the width it will actually occupy, together with its run
/// fingerprint (`runs_fingerprint`, computed once when the runs are built).
/// `None` keeps the previous single-run path used by the nick, the timestamp
/// and other plain labels.
fn wrapped_text_metrics(
    window: &Window,
    text: &str,
    font_size: f32,
    max_width: f32,
    runs: Option<(&[TextRun], u64)>,
) -> WrappedText {
    if text.is_empty() || max_width <= 0.0 {
        return WrappedText::default();
    }

    let font_size = font_size.max(1.0);
    let style = window.text_style();
    let plain = style.to_run(text.len());
    let (run_slice, formatting_hash) = match runs {
        Some((runs, fingerprint)) => (runs, fingerprint),
        None => (std::slice::from_ref(&plain), 0),
    };
    let font_id = window.text_system().resolve_font(&plain.font);
    // Probe the cache with borrowed text so a hit allocates nothing; the
    // key's `SharedString` is created only when the row has to be measured.
    let probe = WrappedWidthProbe {
        text,
        font_size_bits: font_size.to_bits(),
        max_width_bits: max_width.to_bits(),
        font_id,
        formatting_hash,
    };
    if let Some(metrics) = WRAPPED_WIDTHS.with(|cache| cache.borrow().lookup(&probe)) {
        return metrics;
    }

    let shared = SharedString::from(text);
    let metrics = measure_wrapped_text(window, &shared, run_slice, px(font_size), max_width);
    let key = WrappedWidthKey::new(shared, font_size, max_width, font_id, formatting_hash);

    WRAPPED_WIDTHS.with(|cache| cache.borrow_mut().insert(key, metrics));
    metrics
}

/// Fingerprint of the shaping-relevant run fields: length and the resolved
/// faces. The colour and underline do not move a glyph, so they are left out
/// to keep the cache warm across hover/link changes.
fn runs_fingerprint(runs: &[TextRun]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for run in runs {
        run.len.hash(&mut hasher);
        run.font.family.hash(&mut hasher);
        run.font.weight.hash(&mut hasher);
        run.font.style.hash(&mut hasher);
    }
    hasher.finish()
}

fn measure_wrapped_text(
    window: &Window,
    text: &SharedString,
    runs: &[TextRun],
    font_size: Pixels,
    max_width: f32,
) -> WrappedText {
    let mut width = max_width;
    let mut metrics = WrappedText {
        widest: width,
        rows: 1,
        last_row: width,
    };

    // Re-shaping at the measured width can break a row differently, so shrink
    // until the widest row stops moving. Widths never grow, so this converges.
    for _ in 0..4 {
        let Ok(lines) =
            window
                .text_system()
                .shape_text(text.clone(), font_size, runs, Some(px(width)), None)
        else {
            return metrics;
        };

        let mut widest = 0.0_f32;
        let mut rows = 0_usize;
        let mut last_row = 0.0_f32;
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
                rows += 1;
            }
            last_row = f32::from(line.unwrapped_layout.width) - row_start;
            widest = widest.max(last_row);
            rows += 1;
        }

        if widest <= 0.0 {
            return metrics;
        }
        metrics = WrappedText {
            widest,
            rows,
            last_row,
        };
        if widest >= width - 0.5 {
            metrics.widest = width;
            return metrics;
        }
        width = widest;
    }

    metrics
}

fn pending_row(
    theme: &Theme,
    chat_uuid: Uuid,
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
    // Half a line box, matching the message rows below: the inset from every
    // bubble edge and the gap between the text and the status line.
    let edge = (message_font_size * MESSAGE_LINE_HEIGHT * 0.5).max(4.0);
    let bubble_radius = theme.radius() + 4.0;
    let own_text = theme.colors.message_own_text.rgba();
    let mut bubble = div()
        .flex()
        .flex_col()
        .gap(px(edge))
        .max_w(px(bubble_max_width))
        .rounded(px(bubble_radius))
        .bg(theme.colors.message_own.rgba());

    let attachment_max_width = media_max_width.min(bubble_max_width - 4.0).max(64.0);
    let attachment_width = attachment_content_width(&message.attachments, attachment_max_width);
    let raw_text = message.content.text.as_str();
    let text = raw_text.trim();
    let text_start = raw_text.len() - raw_text.trim_start().len();
    let spans = if message.formatting.is_empty() {
        Vec::new()
    } else {
        formatting::parse_slice(
            &message.formatting,
            raw_text,
            text_start..text_start + text.len(),
        )
    };
    // The optimistic bubble paints the author's formatting exactly like the
    // echoed row will; links still style and open.
    let prepared = prepare_text(text, true, theme, &spans, window);
    let text_width = wrapped_text_metrics(
        window,
        text,
        message_font_size,
        (bubble_max_width - edge * 2.0).max(32.0),
        prepared.metrics_runs(),
    )
    .widest;
    // The status row (spinner, gap and label) sits under the text and must not
    // paint outside the bubble when the message itself is only a word long.
    let status_width = wrapped_text_metrics(
        window,
        "Отправка…",
        theme.metrics.small_font_size,
        bubble_max_width,
        None,
    )
    .widest
        + 18.0;
    let bubble_width = (text_width + edge * 2.0)
        .max(attachment_width + 4.0)
        .max(status_width + edge * 2.0);
    if bubble_width > 1.0 {
        bubble = bubble.w(px((bubble_width + 1.0).ceil()));
    }

    if !text.is_empty() {
        let text_layout = message_selection::layout_slot();
        bubble = bubble.child(
            div()
                .px(px(edge))
                .pt(px(edge))
                .pb(px(0.0))
                .min_w(px(0.0))
                .line_height(px(message_font_size * MESSAGE_LINE_HEIGHT))
                .text_size(px(message_font_size))
                .text_color(own_text)
                .child(message_text(
                    SharedString::from(text),
                    ElementId::Name(row_element_id(
                        RowIdKind::PendingText,
                        chat_uuid,
                        message.client_msg_id,
                    )),
                    chat_uuid,
                    message.client_msg_id,
                    prepared,
                    text_layout,
                    own_text.alpha(0.32),
                    view,
                )),
        );
    }

    if !message.attachments.is_empty() {
        bubble = bubble.child(attachments_container(
            theme,
            &message.attachments,
            server_index,
            attachment_max_width,
            audio_state,
            slider_bounds,
            None,
            net,
            view,
        ));
    }

    let status_top_padding = if text.is_empty() && message.attachments.is_empty() {
        edge
    } else {
        0.0
    };
    bubble = bubble.child(
        div()
            .px(px(edge))
            .pt(px(status_top_padding))
            .pb(px(edge))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(pending_spinner(
                theme,
                12.0,
                row_element_id(RowIdKind::PendingSpinner, chat_uuid, message.client_msg_id),
            ))
            .child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(fade(own_text, 0.78))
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
fn pending_spinner(theme: &Theme, size: f32, id: SharedString) -> impl IntoElement {
    let track = fade(theme.colors.message_own_text.rgba(), 0.78);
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
        ElementId::Name(id),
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

/// Footer shown under the message list, derived from the history flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryFooter {
    /// Nothing to say yet: the list renders an empty spacer.
    Nothing,
    Loading,
    Failed,
    HasMore,
    /// At the retention cap the list starts mid-history: say so instead of
    /// claiming the conversation begins here.
    Capped,
    Start,
}

/// Picks the history footer for one chat's status. The order is the priority:
/// a failed load never claims the conversation starts here, and a capped list
/// that still has older pages keeps the load-more control.
pub(super) fn history_footer(history: &ChatHistoryStatus) -> HistoryFooter {
    if history.loading {
        return HistoryFooter::Loading;
    }
    if history.error.is_some() {
        return HistoryFooter::Failed;
    }
    if history.has_more {
        return HistoryFooter::HasMore;
    }
    if history.capped {
        return HistoryFooter::Capped;
    }
    if history.loaded {
        return HistoryFooter::Start;
    }
    HistoryFooter::Nothing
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

    match history_footer(history) {
        HistoryFooter::Loading => row.child("Загрузка истории…"),
        HistoryFooter::Failed => row.child("История не загрузилась").child(
            Button::new("history-retry", theme, "Повторить")
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Secondary)
                .on_click(view_listener(view, |view, _: &gpui::ClickEvent, _, cx| {
                    view.retry_history(cx);
                })),
        ),
        HistoryFooter::HasMore => row.child(
            Button::new("history-older", theme, "Загрузить ещё")
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Secondary)
                .on_click(view_listener(view, |view, _: &gpui::ClickEvent, _, cx| {
                    view.load_older_history(cx);
                })),
        ),
        HistoryFooter::Capped => row.child("Показана последняя часть истории"),
        HistoryFooter::Start => row.child("Начало истории"),
        HistoryFooter::Nothing => div().h(px(0.0)),
    }
}

/// Upper bound on the memoized time labels. A visible list holds a few dozen
/// distinct timestamps; the extra room absorbs scrolling, and a full clear
/// only costs one reformat per label.
const TIME_LABEL_CACHE_CAPACITY: usize = 256;

thread_local! {
    static TIME_LABELS: RefCell<HashMap<u64, SharedString>> = RefCell::new(HashMap::new());
}

/// Local wall-clock time of a message as `HH:MM`. Conversion failures
/// (for example a timestamp that does not fit in `i64`) hide the label.
///
/// The formatted label is memoized per timestamp: a visible row asks for the
/// same `sent_at` on every frame, and formatting through `jiff` (with a time
/// zone conversion) costs far more than a cache hit.
pub(super) fn message_time_label(sent_at: u64) -> SharedString {
    TIME_LABELS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(label) = cache.get(&sent_at) {
            return label.clone();
        }
        let label = format_time_label(sent_at);
        if cache.len() >= TIME_LABEL_CACHE_CAPACITY {
            cache.clear();
        }
        cache.insert(sent_at, label.clone());
        label
    })
}

fn format_time_label(sent_at: u64) -> SharedString {
    let Ok(millis) = i64::try_from(sent_at) else {
        return SharedString::default();
    };
    let Ok(timestamp) = jiff::Timestamp::from_millisecond(millis) else {
        return SharedString::default();
    };
    let label = timestamp
        .to_zoned_datetime(system_time_zone().clone())
        .strftime("%H:%M")
        .to_string();
    SharedString::from(label)
}

/// System time zone resolved once. `TimeZone::system()` runs a platform
/// heuristic (it may stat the zoneinfo database), and the message list would
/// otherwise repeat it for every visible row on every frame.
fn system_time_zone() -> &'static jiff::tz::TimeZone {
    static ZONE: std::sync::OnceLock<jiff::tz::TimeZone> = std::sync::OnceLock::new();
    ZONE.get_or_init(jiff::tz::TimeZone::system)
}

/// Where the timestamp of a text bubble goes relative to its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TimePlacement {
    /// No timestamp row: the label is missing or painted over the media.
    None,
    /// On the only text row, right of the text.
    Inline,
    /// On the free tail of the last wrapped row.
    LastRow,
    /// On its own row under the last text row.
    Below,
}

/// Picks the timestamp placement for a message with `metrics`-measured text.
///
/// A short message keeps the label on its only row when the row plus the
/// one-and-a-half-character gap and the label still fit the bubble. A wrapped
/// paragraph tries the tail of its last row the same way, and falls back to a
/// timestamp row under the text when every row is full. Attachments and
/// media-only messages keep their own timestamp row or overlay.
#[allow(clippy::too_many_arguments)]
pub(super) fn time_placement(
    has_time_row: bool,
    has_attachments: bool,
    text_empty: bool,
    metrics: WrappedText,
    text_column_width: f32,
    inner_max_width: f32,
    time_gap: f32,
    time_width: f32,
) -> TimePlacement {
    if !has_time_row {
        return TimePlacement::None;
    }
    if has_attachments || text_empty {
        return TimePlacement::Below;
    }
    if metrics.rows == 1 && metrics.widest + time_gap + time_width <= inner_max_width {
        return TimePlacement::Inline;
    }
    if metrics.rows > 1 && metrics.last_row + time_gap + time_width <= text_column_width {
        return TimePlacement::LastRow;
    }
    TimePlacement::Below
}

/// Timestamp label of one message, styled for the bubble it sits in.
fn message_time_label_div(
    color: Rgba,
    font_size: f32,
    line_height: f32,
    label: SharedString,
) -> Div {
    div()
        .flex_shrink_0()
        .line_height(px(line_height))
        .text_size(px(font_size))
        .text_color(color)
        .child(label)
}

/// Runs and link targets for one text child, built once so that the width
/// measurement and the painted `StyledText` shape the very same list.
///
/// An empty `runs` list is the plain-text sentinel: the child is a bare string
/// and the measurement keeps the single inherited run, so rows without links
/// or formatting pay nothing extra.
struct PreparedText {
    runs: Vec<TextRun>,
    links: Vec<Link>,
    /// Shaping fingerprint of `runs`, hashed once here so measuring the same
    /// styled row on each frame does not rehash its runs again.
    runs_fingerprint: u64,
}

impl PreparedText {
    /// The run list and its fingerprint for `wrapped_text_metrics`, if this
    /// text is styled at all.
    fn metrics_runs(&self) -> Option<(&[TextRun], u64)> {
        (!self.runs.is_empty()).then_some((self.runs.as_slice(), self.runs_fingerprint))
    }
}

/// Builds the styled runs of `text` from the parsed formatting `spans` and the
/// detected links. Link colour and underline win over the author colour;
/// bold, italic and mono still apply inside a link.
fn prepare_text(
    text: &str,
    own: bool,
    theme: &Theme,
    spans: &[formatting::Span],
    window: &Window,
) -> PreparedText {
    let links = crate::client::links::scan(text);
    if spans.is_empty() && links.is_empty() {
        return PreparedText {
            runs: Vec::new(),
            links,
            runs_fingerprint: 0,
        };
    }

    let base = window.text_style();
    let text_color: Hsla = theme.colors.text_primary.rgba().into();
    // The accent can vanish on our own accent-coloured bubble, so links there
    // mix the accent toward the bubble's text token; with the underline they
    // still read as links in every dark and light preset.
    let link_color: Hsla = if own {
        mix(
            theme.colors.accent.rgba(),
            theme.colors.message_own_text.rgba(),
            0.5,
        )
        .into()
    } else {
        theme.colors.accent.rgba().into()
    };
    let underline = Some(UnderlineStyle {
        thickness: px(1.0),
        color: Some(link_color),
        wavy: false,
    });

    // Every span and link edge splits the text, so each run has one attribute
    // set for its whole length and the lengths still sum to `text.len()`.
    let mut boundaries = Vec::with_capacity(spans.len() * 2 + links.len() * 2 + 2);
    boundaries.push(0);
    boundaries.push(text.len());
    for span in spans {
        boundaries.push(span.range.start);
        boundaries.push(span.range.end);
    }
    for link in &links {
        boundaries.push(link.range.start);
        boundaries.push(link.range.end);
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut runs = Vec::with_capacity(boundaries.len().saturating_sub(1));
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end {
            continue;
        }
        let mut run = base.to_run(end - start);
        run.color = text_color;
        // The spans are canonical and non-overlapping, so at most one covers
        // this segment; the boundary split guarantees it covers it fully.
        if let Some(span) = spans
            .iter()
            .find(|span| span.range.start <= start && end <= span.range.end)
        {
            apply_attributes(&mut run, &span.attrs);
            if let Some(color) = span.attrs.color {
                run.color = rgba(color.to_packed()).into();
            }
        }
        if links
            .iter()
            .any(|link| link.range.start <= start && end <= link.range.end)
        {
            run.color = link_color;
            run.underline = underline;
        }
        runs.push(run);
    }

    let runs_fingerprint = runs_fingerprint(&runs);
    PreparedText {
        runs,
        links,
        runs_fingerprint,
    }
}

/// Applies bold, italic and mono to a run. The family is left alone unless the
/// span is mono, so ordinary text keeps the inherited face.
fn apply_attributes(run: &mut TextRun, attrs: &formatting::Attributes) {
    if attrs.bold {
        run.font.weight = FontWeight::BOLD;
    }
    if attrs.italic {
        run.font.style = FontStyle::Italic;
    }
    if attrs.mono {
        run.font.family = SharedString::from(MONO_FONT_FAMILY);
    }
    // TODO: `attrs.size` is parsed, clamped and round-tripped, but gpui 0.3.12
    // `TextRun` carries no font size and the bubble sets one size for the whole
    // text column, so a `Size` span cannot be painted yet. When the renderer
    // gains per-run sizes, apply `attrs.size` here.
}

/// Family of the bundled monospace face used for `Mono` spans.
const MONO_FONT_FAMILY: &str = "Lilex";

/// Text child of a bubble: links are underlined and painted in the link colour,
/// a completed tap on one opens it in the system browser (or routes a
/// `tamuco://` target through the main view), and the author's
/// bold/italic/mono/colour spans are painted in place. The same layout is
/// exposed to the row so a long press can map the finger to a word and paint
/// the selection highlight under the glyphs.
fn message_text(
    text: SharedString,
    id: ElementId,
    chat_uuid: Uuid,
    message_uuid: Uuid,
    prepared: PreparedText,
    layout_out: MessageTextLayout,
    selection_color: Rgba,
    view: &WeakEntity<MainView>,
) -> AnyElement {
    // The row shares one `SharedString` of the text between the styled element,
    // the copy payload and the selection element; cloning the handle costs no
    // allocation, so a row allocates its text payload once per frame.
    let styled = if prepared.runs.is_empty() {
        StyledText::new(text.clone())
    } else {
        StyledText::new(text.clone()).with_runs(prepared.runs)
    };
    let tap_view = view.clone();
    let tap_layout = layout_out.clone();
    let tap_text = text.clone();
    let mut element = SelectableMessageText::new(
        id,
        chat_uuid,
        message_uuid,
        text,
        styled,
        selection_color,
        layout_out,
    );
    element = element.multi_tap(move |range, x, y, window, cx| {
        let anchor = message_selection::selection_rect_at(&tap_layout, range)
            .filter(|rect| rect.2 > 0.5 && rect.3 > 0.5);
        let payload = tap_text.clone();
        let _ = tap_view.update(cx, |main, cx| {
            main.open_message_context(payload, x, y, anchor, cx);
        });
        window.refresh();
    });
    if !prepared.links.is_empty() {
        let ranges = prepared
            .links
            .iter()
            .map(|link| link.range.clone())
            .collect();
        let links = prepared.links;
        let view = view.clone();
        element = element.links(ranges, move |index, window, cx| {
            let Some(link) = links.get(index) else {
                return;
            };
            match &link.kind {
                LinkKind::Web => cx.open_url(&link.target()),
                LinkKind::Tamuco(target) => {
                    let target = target.clone();
                    let _ = view.update(cx, |main, cx| {
                        main.open_tamuco_link(target, window, cx);
                    });
                }
            }
        });
    }
    element.into_any_element()
}

fn message_row(
    theme: &Theme,
    chat_uuid: Uuid,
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
    // Half a line box: the inset from the bubble edge to the nick, text and
    // timestamp, and the gap between the nick and the text.
    let edge = (message_font_size * MESSAGE_LINE_HEIGHT * 0.5).max(4.0);
    let line_height = message_font_size * MESSAGE_LINE_HEIGHT;
    let bubble_radius = theme.radius() + 4.0;
    let inner_max_width = (bubble_max_width - edge * 2.0).max(32.0);

    let mut bubble = div()
        .flex()
        .flex_col()
        .max_w(px(bubble_max_width))
        .rounded(px(bubble_radius))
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
    let raw_text = message.content.text.as_str();
    let text = raw_text.trim();
    let text_start = raw_text.len() - raw_text.trim_start().len();
    // Protocol ranges describe the untrimmed message; clip them onto the
    // trimmed text the row actually lays out.
    let spans = if message.formatting.is_empty() {
        Vec::new()
    } else {
        formatting::parse_slice(
            &message.formatting,
            raw_text,
            text_start..text_start + text.len(),
        )
    };
    let prepared = prepare_text(text, own, theme, &spans, window);
    let time_font_size = (theme.metrics.small_font_size * 0.85).max(9.0);
    let time_line_height = time_font_size;
    let time_label = message_time_label(message.sent_at);
    // A message that carries nothing but photos/videos has no text line, so the
    // timestamp is painted over its last tile instead of taking a row under the
    // media. Any other message keeps the usual timestamp row.
    let overlay_time =
        (media_only(&message.attachments) && !time_label.is_empty()).then_some(time_label.as_str());
    let has_time_row = !time_label.is_empty() && overlay_time.is_none();
    let time_width = if has_time_row {
        // Measure the label the row actually paints, not a guessed "00:00":
        // a proportional face can render the real digits a pixel wider, and
        // that pixel came out of the text column and wrapped the last word.
        wrapped_text_metrics(window, &time_label, time_font_size, bubble_max_width, None).widest
    } else {
        0.0
    };
    // Telegram-style timestamp: right after the last text row when it fits
    // there, flush under the rows when every row is full. A fraction of a
    // character separates it from the text: a wider gap squeezed the last word
    // into the next row (or broke it) on a full line.
    let time_gap = (message_font_size * 0.35).max(3.0);
    let has_attachments = !message.attachments.is_empty();
    let has_nick = starts_group && !own;
    // The nick line already separates the author from the text, so the text
    // keeps only a quarter line under it; the bubble edge insets stay at half a
    // line.
    let text_top = if has_nick {
        (edge * 0.4).max(2.0)
    } else {
        edge
    };
    let nick_width = if has_nick {
        wrapped_text_metrics(window, &author, time_font_size, inner_max_width, None).widest
    } else {
        0.0
    };
    // A nick wider than the text widens the bubble, which re-wraps the text;
    // re-shape at that width so the row geometry matches the final layout.
    let mut metrics = wrapped_text_metrics(
        window,
        text,
        message_font_size,
        inner_max_width,
        prepared.metrics_runs(),
    );
    let mut text_column_width = metrics.widest.max(nick_width);
    if !text.is_empty() && !has_attachments && text_column_width > metrics.widest + 0.5 {
        metrics = wrapped_text_metrics(
            window,
            text,
            message_font_size,
            text_column_width,
            prepared.metrics_runs(),
        );
        text_column_width = metrics.widest.max(nick_width);
    }
    let placement = time_placement(
        has_time_row,
        has_attachments,
        text.is_empty(),
        metrics,
        text_column_width,
        inner_max_width,
        time_gap,
        time_width,
    );
    let time_inline = placement == TimePlacement::Inline;
    let time_on_last_row = placement == TimePlacement::LastRow;
    let time_below = placement == TimePlacement::Below;
    let inline_width = metrics.widest + time_gap + time_width;

    let bubble_width = if has_attachments {
        // Attachment tiles carry their own 2 px inset, so they set the bubble
        // width themselves instead of the text padding. A caption may still be
        // wider than the media, so it keeps its own column width.
        (attachment_width + 4.0)
            .max(nick_width + edge * 2.0)
            .max(if text.is_empty() {
                0.0
            } else {
                text_column_width + edge * 2.0
            })
            .max(if time_below {
                time_width + edge * 2.0
            } else {
                0.0
            })
    } else {
        let content_width = if text.is_empty() {
            time_width.max(nick_width)
        } else if time_inline {
            inline_width.max(text_column_width)
        } else if time_on_last_row || !has_time_row {
            text_column_width
        } else {
            text_column_width.max(time_width)
        };
        content_width + edge * 2.0
    };
    if bubble_width > 1.0 {
        bubble = bubble.w(px((bubble_width + 1.0).ceil()));
    }

    // A long press selects the word under the finger and the menu opens on
    // release; dragging before the release grows the selection. The canvas only
    // registers the window gesture listeners during paint; it paints nothing and
    // has no hitbox, so links and attachment taps keep working. Only text
    // bubbles get it: an attachment-only bubble has nothing to copy.
    let text_layout = message_selection::layout_slot();
    // A translucent highlight reads on both the accent and the neutral bubble:
    // own bubbles use their light text token (own bubbles stay dark in every
    // preset), other bubbles tint the accent.
    let selection_color = if own {
        theme.colors.message_own_text.rgba().alpha(0.32)
    } else {
        theme.colors.accent.rgba().alpha(0.38)
    };
    // One shared text payload per row: the bubble's styled text, the copy
    // payload and the selection element all clone this handle instead of
    // copying the string again on every frame.
    let text_payload: SharedString = SharedString::from(text);
    if !text.is_empty() {
        let message_uuid = message.uuid;
        let view = view.clone();
        let payload = text_payload.clone();
        let selection_text = payload.clone();
        let link_ranges: Vec<std::ops::Range<usize>> = prepared
            .links
            .iter()
            .map(|link| link.range.clone())
            .collect();
        let layout = text_layout.clone();
        bubble = bubble.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let view = view.clone();
                    let payload = payload.clone();
                    let selection_text = selection_text.clone();
                    let link_ranges = link_ranges.clone();
                    let layout = layout.clone();
                    // The right-click listener below needs its own copies: the
                    // long-press closure takes the ones above.
                    let right_view = view.clone();
                    let right_payload = payload.clone();
                    let right_selection = selection_text.clone();
                    let right_links = link_ranges.clone();
                    let right_layout = layout.clone();
                    window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble || !bounds.contains(&event.start_position)
                        {
                            return;
                        }
                        let x = f32::from(event.start_position.x);
                        let y = f32::from(event.start_position.y);
                        match event.phase {
                            TouchPhase::Started => {
                                if !accepts_long_press(
                                    event.phase,
                                    bounds.contains(&event.start_position),
                                ) {
                                    return;
                                }
                                // Claim the gesture so the release is not a tap.
                                window.prevent_default();
                                message_selection::clear_if_other(chat_uuid, message_uuid);
                                let text = selection_text.as_str();
                                let byte = message_selection::index_at_layout(
                                    &layout,
                                    text,
                                    event.start_position,
                                );
                                let range =
                                    message_selection::word_or_link_range(text, &link_ranges, byte);
                                message_selection::begin(
                                    chat_uuid,
                                    message_uuid,
                                    selection_text.clone(),
                                    range.start.min(byte)..range.end.max(byte),
                                    x,
                                    y,
                                );
                                window.refresh();
                            }
                            TouchPhase::Moved => {
                                if message_selection::owns_drag(chat_uuid, message_uuid, x, y) {
                                    let byte = message_selection::index_at_layout(
                                        &layout,
                                        selection_text.as_str(),
                                        event.position,
                                    );
                                    if message_selection::extend_to(
                                        chat_uuid,
                                        message_uuid,
                                        x,
                                        y,
                                        byte,
                                    ) {
                                        window.refresh();
                                    }
                                }
                            }
                            TouchPhase::Ended => {
                                if !message_selection::owns_drag(chat_uuid, message_uuid, x, y) {
                                    return;
                                }
                                // The release can land past the start point, so
                                // take its final position before showing the menu.
                                let byte = message_selection::index_at_layout(
                                    &layout,
                                    selection_text.as_str(),
                                    event.position,
                                );
                                message_selection::extend_to(chat_uuid, message_uuid, x, y, byte);
                                // Anchor the panel over the live selection. A
                                // press on whitespace has no painted range, so
                                // fall back to the word under the finger (or to
                                // the press point if that is empty too).
                                let range = message_selection::range_for(
                                    chat_uuid,
                                    message_uuid,
                                    selection_text.as_str(),
                                )
                                .unwrap_or_else(|| {
                                    message_selection::word_or_link_range(
                                        selection_text.as_str(),
                                        &link_ranges,
                                        byte,
                                    )
                                });
                                let anchor = message_selection::selection_rect_at(&layout, range)
                                    .filter(|rect| rect.2 > 0.5 && rect.3 > 0.5);
                                // The menu acts on the whole trimmed text; the
                                // copy command reads the live selection and
                                // falls back to this payload.
                                let _ = view.update(cx, |view, cx| {
                                    view.open_message_context(payload.clone(), x, y, anchor, cx);
                                });
                            }
                            TouchPhase::Cancelled => {
                                if message_selection::owns_drag(chat_uuid, message_uuid, x, y) {
                                    message_selection::clear();
                                    window.refresh();
                                }
                            }
                        }
                    });
                    // Desktop right click selects the word (or link) under the
                    // pointer and opens the same menu as an Android long press.
                    // With a menu already open the backdrop owns the press, so
                    // it glides the existing panel instead.
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble
                            || event.button != MouseButton::Right
                            || !bounds.contains(&event.position)
                        {
                            return;
                        }
                        let opened = right_view.update(cx, |view, cx| {
                            if view.context_menu_open() {
                                return;
                            }
                            let text = right_selection.as_str();
                            let byte = message_selection::index_at_layout(
                                &right_layout,
                                text,
                                event.position,
                            );
                            let range =
                                message_selection::word_or_link_range(text, &right_links, byte);
                            let x = f32::from(event.position.x);
                            let y = f32::from(event.position.y);
                            message_selection::begin(
                                chat_uuid,
                                message_uuid,
                                right_selection.clone(),
                                range.start.min(byte)..range.end.max(byte),
                                x,
                                y,
                            );
                            let anchor = message_selection::selection_rect_at(&right_layout, range)
                                .filter(|rect| rect.2 > 0.5 && rect.3 > 0.5);
                            view.open_message_context(right_payload.clone(), x, y, anchor, cx);
                        });
                        if opened.is_ok() {
                            window.refresh();
                        }
                    });
                },
            )
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full(),
        );
    }

    // The author's nickname sits inside the bubble, above the text, in the
    // same small face as the timestamp. Only the first message of a run
    // carries it, and own messages never do.
    if starts_group && !own {
        bubble = bubble.child(
            div()
                .px(px(edge))
                .pt(px(edge))
                .pb(px(0.0))
                .line_height(px(time_line_height))
                .text_size(px(time_font_size))
                .text_color(avatar::user_colors(message.uuid).nick)
                .child(author),
        );
    }

    let text_color = if own {
        // Own bubbles carry their own text token so every preset keeps the
        // message readable on the accent-coloured bubble.
        theme.colors.message_own_text.rgba()
    } else {
        theme.colors.text_primary.rgba()
    };
    let time_color = if own {
        fade(theme.colors.message_own_text.rgba(), 0.82)
    } else {
        // Lighter than `text_muted`: at the small timestamp size the muted
        // tone disappeared on dark bubbles.
        theme.colors.text_secondary.rgba()
    };

    if !text.is_empty() && time_inline {
        // A short message keeps the timestamp on its only row. The label is
        // anchored to the right edge and the text reserves exactly that strip;
        // letting the two flex apart could shrink the text below its measured
        // row width and break the last word.
        bubble = bubble.child(
            div()
                .relative()
                .w_full()
                .px(px(edge))
                .pt(px(text_top))
                .pb(px(edge))
                .child(
                    div()
                        .pr(px(time_gap + time_width))
                        .min_w(px(0.0))
                        .line_height(px(line_height))
                        .text_size(px(message_font_size))
                        .text_color(text_color)
                        .child(message_text(
                            text_payload,
                            ElementId::Name(row_element_id(
                                RowIdKind::MessageText,
                                chat_uuid,
                                message.uuid,
                            )),
                            chat_uuid,
                            message.uuid,
                            prepared,
                            text_layout.clone(),
                            selection_color,
                            view,
                        )),
                )
                .child(
                    message_time_label_div(
                        time_color,
                        time_font_size,
                        time_line_height,
                        time_label.clone(),
                    )
                    .absolute()
                    .right(px(edge))
                    .bottom(px(edge)),
                ),
        );
    } else if !text.is_empty() && time_on_last_row {
        // The last wrapped row is short enough: paint the timestamp flush right
        // on that row, aligned to its bottom. Anchoring to the right and bottom
        // edges keeps the label under the bubble's corner even when the row is
        // short (a `left` offset drifted towards the middle) and stays on the
        // real last row if the text wrapped one row more than measured.
        bubble = bubble.child(
            div()
                .relative()
                .px(px(edge))
                .pt(px(text_top))
                .pb(px(edge))
                .child(
                    div()
                        .min_w(px(0.0))
                        .line_height(px(line_height))
                        .text_size(px(message_font_size))
                        .text_color(text_color)
                        .child(message_text(
                            text_payload,
                            ElementId::Name(row_element_id(
                                RowIdKind::MessageText,
                                chat_uuid,
                                message.uuid,
                            )),
                            chat_uuid,
                            message.uuid,
                            prepared,
                            text_layout.clone(),
                            selection_color,
                            view,
                        )),
                )
                .child(
                    message_time_label_div(
                        time_color,
                        time_font_size,
                        time_line_height,
                        time_label.clone(),
                    )
                    .absolute()
                    .right(px(edge))
                    .bottom(px(edge)),
                ),
        );
    } else if !text.is_empty() {
        // The timestamp takes its own row below (or an attachment follows), so
        // the text itself keeps no bottom inset.
        let bottom_padding = if has_time_row || has_attachments {
            0.0
        } else {
            edge
        };
        bubble = bubble.child(
            div()
                .px(px(edge))
                .pt(px(text_top))
                .pb(px(bottom_padding))
                .min_w(px(0.0))
                .line_height(px(line_height))
                .text_size(px(message_font_size))
                .text_color(text_color)
                .child(message_text(
                    text_payload,
                    ElementId::Name(row_element_id(
                        RowIdKind::MessageText,
                        chat_uuid,
                        message.uuid,
                    )),
                    chat_uuid,
                    message.uuid,
                    prepared,
                    text_layout.clone(),
                    selection_color,
                    view,
                )),
        );
    }

    if has_attachments {
        bubble = bubble.child(attachments_container(
            theme,
            &message.attachments,
            server_index,
            attachment_max_width,
            audio_state,
            slider_bounds,
            overlay_time,
            net,
            view,
        ));
    }

    if time_below {
        // Every text row is full: the timestamp goes under them, flush right.
        bubble = bubble.child(
            div()
                .flex()
                .justify_end()
                .px(px(edge))
                .pt(px(edge))
                .pb(px(edge))
                .child(message_time_label_div(
                    time_color,
                    time_font_size,
                    time_line_height,
                    time_label.clone(),
                )),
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
