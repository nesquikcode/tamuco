//! Inline text selection of one chat message bubble.
//!
//! Messages are painted read-only, so there is no caret, but Android users
//! still expect a long press to select the word under the finger, a drag to
//! grow the selection, and a context menu to copy it. This module owns that
//! selection: a single app-wide slot (one bubble is selected at a time), the
//! word/range math, the byte index hit-testing against the painted
//! [`TextLayout`], and the element that paints the highlight behind the glyphs.
//!
//! The selection stores byte offsets into the trimmed text the bubble paints,
//! so every slice is UTF-8 safe. It is cleared when the chat changes, the menu
//! closes, another bubble is pressed or the virtualized row stops being
//! painted for a couple of frames (scrolled out of the viewport).

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, Element, ElementId, GlobalElementId, Hitbox,
    HitboxBehavior, InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, Rgba, SharedString, StyledText, TextLayout, Window, fill, point,
    px, size,
};
use uuid::Uuid;

use crate::client::widgets::text_edit;

/// Shared slot the painted text layout is written to during prepaint. The
/// bubble's gesture canvas reads it to map a finger position to a character.
pub(crate) type MessageTextLayout = Rc<RefCell<Option<TextLayout>>>;

/// Creates an empty layout slot for one message row build.
pub(crate) fn layout_slot() -> MessageTextLayout {
    Rc::new(RefCell::new(None))
}

/// One message bubble's selection, in byte offsets into `text`.
struct Selection {
    chat: Uuid,
    message: Uuid,
    /// Exact text the offsets index into (the trimmed message text).
    text: SharedString,
    /// Where the long press started.
    anchor: usize,
    /// Current drag end.
    head: usize,
    /// Window position of the press, used to tell one gesture from another.
    start_x: f32,
    start_y: f32,
    /// Frame stamp of the last time the row painted the selection, so a row
    /// scrolled out of the virtualized list is dropped without a permanent
    /// per-message layout.
    painted_frame: u64,
}

impl Selection {
    /// Ordered selection range; collapsed when the press landed on whitespace.
    fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

#[derive(Default)]
struct SelectionStore {
    selection: Option<Selection>,
    frame: u64,
}

thread_local! {
    static STORE: RefCell<SelectionStore> = RefCell::new(SelectionStore::default());
}

/// Starts a new render pass. Returns the frame number the painted rows stamp.
/// A selection that was not painted for two passes belonged to a row the
/// virtualized list dropped, so it is discarded here.
pub(crate) fn begin_frame(chat: Uuid) -> u64 {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        store.frame = store.frame.wrapping_add(1);
        let frame = store.frame;
        if let Some(selection) = store.selection.as_ref()
            && (selection.chat != chat || selection.painted_frame + 2 < frame)
        {
            store.selection = None;
        }
        frame
    })
}

/// Starts (or replaces) the selection for `message`. `range` is clamped and
/// snapped to UTF-8 character boundaries. A collapsed range is kept so a press
/// on whitespace can still be grown by dragging.
pub(crate) fn begin(
    chat: Uuid,
    message: Uuid,
    text: SharedString,
    range: Range<usize>,
    start_x: f32,
    start_y: f32,
) {
    let start = snap_boundary(&text, range.start);
    let end = snap_boundary(&text, range.end).max(start);
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        store.selection = Some(Selection {
            chat,
            message,
            text,
            anchor: start,
            head: end,
            start_x,
            start_y,
            painted_frame: store.frame,
        });
    });
}

/// Extends the active selection for `message` to the character at `byte`.
/// Returns whether the range changed. A drag that belongs to a different press
/// (different start point) or another message is ignored.
pub(crate) fn extend_to(chat: Uuid, message: Uuid, x: f32, y: f32, byte: usize) -> bool {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let Some(selection) = store.selection.as_mut() else {
            return false;
        };
        if selection.chat != chat
            || selection.message != message
            || (selection.start_x - x).abs() > 0.5
            || (selection.start_y - y).abs() > 0.5
        {
            return false;
        }
        let head = snap_boundary(&selection.text, byte);
        if selection.head == head {
            return false;
        }
        selection.head = head;
        true
    })
}

/// Whether a drag starting at `(x, y)` belongs to this message's selection.
pub(crate) fn owns_drag(chat: Uuid, message: Uuid, x: f32, y: f32) -> bool {
    STORE.with(|store| {
        let store = store.borrow();
        let Some(selection) = store.selection.as_ref() else {
            return false;
        };
        selection.chat == chat
            && selection.message == message
            && (selection.start_x - x).abs() <= 0.5
            && (selection.start_y - y).abs() <= 0.5
    })
}

/// The ordered byte range the row should paint, if it owns the selection.
pub(crate) fn range_for(chat: Uuid, message: Uuid, text: &str) -> Option<Range<usize>> {
    STORE.with(|store| {
        let store = store.borrow();
        let selection = store.selection.as_ref()?;
        if selection.chat != chat || selection.message != message || selection.text.as_str() != text
        {
            return None;
        }
        let range = selection.range();
        (!range.is_empty()).then_some(range)
    })
}

/// The selected slice, provided it belongs to the text a message menu acts on.
/// Used by the menu's Copy command so a grown selection wins over the payload
/// captured when the menu opened.
pub(crate) fn selected_text_for(text: &str) -> Option<String> {
    STORE.with(|store| {
        let store = store.borrow();
        let selection = store.selection.as_ref()?;
        if selection.text.as_str() != text {
            return None;
        }
        let range = selection.range();
        (!range.is_empty()).then(|| selection.text.as_str()[range].to_string())
    })
}

/// Drops the selection when it belongs to another message than the one being
/// tapped. Returns whether anything was cleared.
pub(crate) fn clear_if_other(chat: Uuid, message: Uuid) -> bool {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let same = store
            .selection
            .as_ref()
            .is_some_and(|selection| selection.chat == chat && selection.message == message);
        if same {
            return false;
        }
        store.selection.take().is_some()
    })
}

/// Drops the selection. Returns whether one was present.
pub(crate) fn clear() -> bool {
    STORE.with(|store| store.borrow_mut().selection.take().is_some())
}

/// Stamps a painted row so [`begin_frame`] can keep its selection alive.
pub(crate) fn mark_painted(chat: Uuid, message: Uuid) {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let frame = store.frame;
        if let Some(selection) = store.selection.as_mut()
            && selection.chat == chat
            && selection.message == message
        {
            selection.painted_frame = frame;
        }
    });
}

/// Clips `byte` into `text` and walks back to the nearest character boundary.
fn snap_boundary(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

/// Character index of a byte offset, snapped to a character boundary.
fn byte_to_char(text: &str, byte: usize) -> usize {
    text[..snap_boundary(text, byte)].chars().count()
}

/// Character offset back to a byte offset.
fn char_to_byte(text: &str, index: usize) -> usize {
    text.char_indices()
        .nth(index)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

/// Character range of the word under `byte`, converted back to byte offsets.
/// Reuses the composer's word rules so both surfaces select the same units.
pub(crate) fn word_range_bytes(text: &str, byte: usize) -> Range<usize> {
    let chars = text_edit::word_range(text, byte_to_char(text, byte));
    char_to_byte(text, chars.start)..char_to_byte(text, chars.end)
}

/// Long-press selection: a press on a link selects the whole link, any other
/// press selects the word under the finger (an empty range on whitespace or
/// punctuation, which makes the menu fall back to the whole message).
pub(crate) fn word_or_link_range(text: &str, links: &[Range<usize>], byte: usize) -> Range<usize> {
    let byte = snap_boundary(text, byte);
    if let Some(link) = links.iter().find(|link| link.contains(&byte)) {
        return link.clone();
    }
    word_range_bytes(text, byte)
}

/// Maps a window position to a byte offset in the painted layout. The layout
/// already reports the character under the point (its glyph starts at or before
/// the x coordinate), so a press on a letter selects that letter's word even
/// near its right edge, and a drag grows the selection smoothly.
pub(crate) fn index_at(layout: &TextLayout, text: &str, position: Point<Pixels>) -> usize {
    let byte = match layout.index_for_position(position) {
        Ok(byte) | Err(byte) => byte,
    };
    snap_boundary(text, byte)
}

/// Grows the live selection to the whole message. A menu opened by a double
/// tap covers the bubble, so the third tap of the same sequence arrives at the
/// menu's backdrop instead of the text; the backdrop calls this to finish the
/// gesture instead of dismissing the menu. Returns `false` when the live
/// selection no longer belongs to `text`.
pub(crate) fn select_all_text(text: &str) -> bool {
    STORE.with(|store| {
        let mut store = store.borrow_mut();
        let Some(selection) = store.selection.as_mut() else {
            return false;
        };
        if selection.text.as_str() != text {
            return false;
        }
        selection.anchor = 0;
        selection.head = selection.text.len();
        true
    })
}

/// [`index_at`] against the shared slot filled during prepaint. Missing layout
/// (the row has not painted yet) maps to the start of the text.
pub(crate) fn index_at_layout(
    layout: &MessageTextLayout,
    text: &str,
    position: Point<Pixels>,
) -> usize {
    let layout = layout.borrow();
    match layout.as_ref() {
        Some(layout) => index_at(layout, text, position),
        None => 0,
    }
}

/// Window rectangle `(x, y, width, height)` of a byte range in a painted
/// layout. A range that crosses a soft wrap or a hard line break spans the full
/// width of the text column between the first and last rows, so one bounding
/// rectangle covers every painted highlight.
pub(crate) fn selection_rect(
    layout: &TextLayout,
    range: Range<usize>,
) -> Option<(f32, f32, f32, f32)> {
    let start = layout.position_for_index(range.start)?;
    let end = layout.position_for_index(range.end)?;
    Some(rect_from_lines(
        start,
        end,
        layout.bounds(),
        layout.line_height(),
    ))
}

/// [`selection_rect`] against the shared layout slot. Used by a gesture that
/// only has the row's slot, not the layout itself.
pub(crate) fn selection_rect_at(
    layout: &MessageTextLayout,
    range: Range<usize>,
) -> Option<(f32, f32, f32, f32)> {
    let layout = layout.borrow();
    let layout = layout.as_ref()?;
    selection_rect(layout, range)
}

/// Bounding rectangle of two positions that start and end a selection.
///
/// On one row the rectangle runs from the start glyph to the end glyph. Across
/// rows it spans the whole text column from the first row's top to the last
/// row's bottom, which is the union of the two line rectangles.
fn rect_from_lines(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> (f32, f32, f32, f32) {
    let line_height = f32::from(line_height);
    let same_row = (f32::from(end.y) - f32::from(start.y)).abs() < 0.5;
    if same_row {
        let left = f32::from(start.x).min(f32::from(end.x));
        let right = f32::from(start.x).max(f32::from(end.x));
        return (
            left,
            f32::from(start.y),
            (right - left).max(0.0),
            line_height,
        );
    }

    let top = f32::from(start.y).min(f32::from(end.y));
    let bottom = f32::from(start.y).max(f32::from(end.y)) + line_height;
    let left = f32::from(bounds.left());
    let right = f32::from(bounds.right());
    (left, top, (right - left).max(0.0), (bottom - top).max(0.0))
}

/// Paints the selection background under the glyphs. Copied from the composer's
/// wrapped field: a selection crossing a soft wrap or hard line break fills the
/// rest of the row and the start of the following rows.
fn paint_selection(layout: &TextLayout, range: Range<usize>, color: Rgba, window: &mut Window) {
    if range.start >= range.end {
        return;
    }
    let (Some(start), Some(end)) = (
        layout.position_for_index(range.start),
        layout.position_for_index(range.end),
    ) else {
        return;
    };

    let bounds = layout.bounds();
    let line_height = layout.line_height();
    if (f32::from(end.y) - f32::from(start.y)).abs() < 0.5 {
        paint_rect(window, start, end.x - start.x, line_height, color);
        return;
    }
    if f32::from(end.y) < f32::from(start.y) {
        return;
    }

    paint_rect(window, start, bounds.right() - start.x, line_height, color);
    let mut y = start.y + line_height;
    while f32::from(y) + 0.5 < f32::from(end.y) {
        paint_rect(
            window,
            point(bounds.left(), y),
            bounds.size.width,
            line_height,
            color,
        );
        y += line_height;
    }
    paint_rect(
        window,
        point(bounds.left(), end.y),
        end.x - bounds.left(),
        line_height,
        color,
    );
}

fn paint_rect(
    window: &mut Window,
    origin: Point<Pixels>,
    width: Pixels,
    height: Pixels,
    color: Rgba,
) {
    if width <= px(0.0) || height <= px(0.0) {
        return;
    }
    window.paint_quad(fill(Bounds::new(origin, size(width, height)), color));
}

/// A message text element that paints the shared selection under the styled
/// runs. The runs, wrapping and link colours are handed in unchanged, so
/// formatting and layout stay identical to a plain [`StyledText`].
pub(crate) struct SelectableMessageText {
    id: ElementId,
    chat: Uuid,
    message: Uuid,
    text: SharedString,
    styled: StyledText,
    selection_color: Rgba,
    /// Byte ranges of links in `text`, in the menu's click order.
    link_ranges: Vec<Range<usize>>,
    on_link_click: Option<Rc<dyn Fn(usize, &mut Window, &mut App)>>,
    /// Called after a double or triple tap selected a range, so the bubble can
    /// show the same menu a long press opens.
    on_multi_tap: Option<Rc<dyn Fn(Range<usize>, f32, f32, &mut Window, &mut App)>>,
    layout_out: MessageTextLayout,
}

impl SelectableMessageText {
    pub(crate) fn new(
        id: ElementId,
        chat: Uuid,
        message: Uuid,
        text: impl Into<SharedString>,
        styled: StyledText,
        selection_color: Rgba,
        layout_out: MessageTextLayout,
    ) -> Self {
        Self {
            id,
            chat,
            message,
            text: text.into(),
            styled,
            selection_color,
            link_ranges: Vec::new(),
            on_link_click: None,
            on_multi_tap: None,
            layout_out,
        }
    }

    /// Makes the given byte ranges open through `callback(index)`. A completed
    /// tap inside a range runs it; drags and long presses never do.
    pub(crate) fn links(
        mut self,
        ranges: Vec<Range<usize>>,
        callback: impl Fn(usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.link_ranges = ranges;
        self.on_link_click = Some(Rc::new(callback));
        self
    }

    /// Runs `callback(range, x, y, window, cx)` after a double or triple tap
    /// selected `range`, so the menu opens for touch selections too.
    pub(crate) fn multi_tap(
        mut self,
        callback: impl Fn(Range<usize>, f32, f32, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_multi_tap = Some(Rc::new(callback));
        self
    }

    /// Registers the link tap handlers against the layout this element painted.
    /// The down index lives in element state so the up event of the same press
    /// can be matched even across the repaint a mouse-down schedules.
    fn register_links(
        &self,
        id: Option<&GlobalElementId>,
        layout: &TextLayout,
        hitbox: &Hitbox,
        window: &mut Window,
    ) {
        if self.link_ranges.is_empty() {
            return;
        }
        let Some(id) = id else {
            return;
        };

        // A pointing hand while the pointer is over a link, like the old
        // InteractiveText path.
        if let Ok(index) = layout.index_for_position(window.mouse_position())
            && self.link_ranges.iter().any(|range| range.contains(&index))
        {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }

        let layout = layout.clone();
        let ranges = self.link_ranges.clone();
        let on_click = self.on_link_click.clone();
        let hitbox = hitbox.clone();
        window.with_element_state::<Rc<Cell<Option<usize>>>, _>(id, |state, window| {
            let mouse_down = state.unwrap_or_default();
            // Register both halves of the press every frame: a touch tap may
            // dispatch its synthetic down and up in the same event, so the up
            // listener must already exist when the down handler records the
            // index. The index itself lives in element state across frames.
            {
                let mouse_down = mouse_down.clone();
                let layout = layout.clone();
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, _| {
                    if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                        return;
                    }
                    if let Ok(down) = layout.index_for_position(event.position) {
                        mouse_down.set(Some(down));
                    }
                });
            }
            {
                let mouse_down = mouse_down.clone();
                let layout = layout.clone();
                let ranges = ranges.clone();
                let on_click = on_click.clone();
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !hitbox.is_hovered(window) {
                        return;
                    }
                    let Some(down) = mouse_down.take() else {
                        return;
                    };
                    // A multi-tap selects text instead of opening the link;
                    // only the first tap of a sequence acts as a click.
                    if event.click_count != 1 {
                        return;
                    }
                    if let Ok(up) = layout.index_for_position(event.position) {
                        for (index, range) in ranges.iter().enumerate() {
                            if range.contains(&down) && range.contains(&up) {
                                if let Some(on_click) = on_click.as_ref() {
                                    on_click(index, window, cx);
                                }
                                break;
                            }
                        }
                    }
                });
            }
            ((), mouse_down)
        });
    }

    /// Double and triple tap selection. A tap that the window recognized as
    /// part of a multi-tap (touch treats consecutive short taps as one gesture)
    /// selects the word or link under the second tap, and the whole message on
    /// the third. The selected range then opens the same menu a long press or
    /// right click shows.
    fn register_taps(&self, layout: &TextLayout, hitbox: &Hitbox, window: &mut Window) {
        let layout = layout.clone();
        let text = self.text.clone();
        let link_ranges = self.link_ranges.clone();
        let chat = self.chat;
        let message = self.message;
        let on_multi_tap = self.on_multi_tap.clone();
        let hitbox = hitbox.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || event.button != MouseButton::Left
                || !hitbox.is_hovered(window)
            {
                return;
            }
            let count = event.click_count;
            if count < 2 {
                return;
            }
            let range = if count >= 3 {
                0..text.len()
            } else {
                let byte = index_at(&layout, text.as_str(), event.position);
                word_or_link_range(text.as_str(), &link_ranges, byte)
            };
            let x = f32::from(event.position.x);
            let y = f32::from(event.position.y);
            let menu_range = range.clone();
            begin(chat, message, text.clone(), range, x, y);
            if let Some(on_multi_tap) = on_multi_tap.as_ref() {
                on_multi_tap(menu_range, x, y, window, cx);
            }
            window.refresh();
        });
    }
}

impl Element for SelectableMessageText {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.styled.request_layout(None, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.styled
            .prepaint(None, inspector_id, bounds, request_layout, window, cx);
        *self.layout_out.borrow_mut() = Some(self.styled.layout().clone());
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled.layout().clone();
        if let Some(range) = range_for(self.chat, self.message, self.text.as_str()) {
            paint_selection(&layout, range, self.selection_color, window);
        }
        mark_painted(self.chat, self.message);
        self.styled.paint(
            None,
            inspector_id,
            bounds,
            request_layout,
            &mut (),
            window,
            cx,
        );
        self.register_links(id, &layout, hitbox, window);
        self.register_taps(&layout, hitbox, window);
    }
}

impl IntoElement for SelectableMessageText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_ranges_keep_multibyte_offsets_valid() {
        let text = "привет, мир!";
        let start = text.find("мир").expect("word present");
        assert_eq!(&text[word_range_bytes(text, start + 1)], "мир");
        // Punctuation and whitespace collapse to an empty range, which makes
        // the menu fall back to copying the whole message.
        assert!(word_range_bytes(text, 0).start == 0);
        let comma = text.find(',').unwrap();
        assert!(word_range_bytes(text, comma).is_empty());

        let text = "a🚀b";
        let b = text.rfind('b').unwrap();
        assert_eq!(&text[word_range_bytes(text, b)], "b");
    }

    #[test]
    fn a_press_on_a_link_selects_the_whole_link() {
        let text = "см. https://example.com/путь тут";
        let links = crate::client::links::scan(text);
        let ranges: Vec<Range<usize>> = links.iter().map(|link| link.range.clone()).collect();
        let inside = text.find("example").unwrap();
        assert_eq!(
            &text[word_or_link_range(text, &ranges, inside)],
            "https://example.com/путь"
        );
        // Outside a link the word rule still applies.
        let word = text.find("тут").unwrap();
        assert_eq!(&text[word_or_link_range(text, &ranges, word)], "тут");
    }

    #[test]
    fn boundary_helpers_never_split_a_character() {
        let text = "aйb";
        assert_eq!(snap_boundary(text, 2), 1);
        assert_eq!(byte_to_char(text, 3), 2);
        assert_eq!(char_to_byte(text, 2), 3);
        assert_eq!(snap_boundary(text, 99), text.len());
    }

    #[test]
    fn a_single_row_selection_rect_runs_between_glyphs() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(100.0)));
        let rect = rect_from_lines(
            point(px(10.0), px(20.0)),
            point(px(60.0), px(20.0)),
            bounds,
            px(18.0),
        );
        assert_eq!(rect, (10.0, 20.0, 50.0, 18.0));
    }

    #[test]
    fn a_wrapped_selection_rect_covers_the_whole_column() {
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(200.0), px(100.0)));
        let rect = rect_from_lines(
            point(px(10.0), px(20.0)),
            point(px(40.0), px(56.0)),
            bounds,
            px(18.0),
        );
        // Two rows down from the start of the first row to the end of the last.
        assert_eq!(rect, (0.0, 20.0, 200.0, 54.0));
    }

    #[test]
    fn the_selection_extends_and_copies_in_source_order() {
        let chat = Uuid::new_v4();
        let message = Uuid::new_v4();
        let text: SharedString = "привет мир".into();
        let word = word_range_bytes(&text, 0);
        begin(chat, message, text.clone(), word, 10.0, 20.0);
        assert_eq!(
            &text.as_str()[range_for(chat, message, &text).unwrap()],
            "привет"
        );
        assert_eq!(selected_text_for(&text).as_deref(), Some("привет"));

        // Dragging past the end grows the selection to the whole message.
        assert!(extend_to(chat, message, 10.0, 20.0, text.len()));
        assert_eq!(selected_text_for(&text).as_deref(), Some("привет мир"));

        // A drag that started at another press must not touch this selection,
        // and another message's tap drops it.
        assert!(!extend_to(chat, message, 11.0, 20.0, 0));
        assert!(clear_if_other(Uuid::new_v4(), Uuid::new_v4()));
        assert!(selected_text_for(&text).is_none());
        assert!(!clear());
    }

    #[test]
    fn a_press_on_whitespace_starts_collapsed_and_can_grow() {
        let chat = Uuid::new_v4();
        let message = Uuid::new_v4();
        let text: SharedString = "привет мир".into();
        let space = text.find(' ').unwrap();
        begin(chat, message, text.clone(), space..space, 3.0, 4.0);
        // A collapsed press paints nothing and leaves the menu to copy the
        // whole message.
        assert!(range_for(chat, message, &text).is_none());
        assert!(selected_text_for(&text).is_none());
        // Dragging out of the whitespace still grows a real selection.
        assert!(extend_to(chat, message, 3.0, 4.0, text.len()));
        assert_eq!(
            &text.as_str()[range_for(chat, message, &text).unwrap()],
            " мир"
        );
    }

    #[test]
    fn a_third_tap_can_grow_the_selection_to_the_whole_message() {
        let chat = Uuid::new_v4();
        let message = Uuid::new_v4();
        let text: SharedString = "привет мир".into();
        let word = word_range_bytes(&text, 0);
        begin(chat, message, text.clone(), word, 10.0, 20.0);
        assert!(select_all_text(text.as_str()));
        assert_eq!(range_for(chat, message, &text), Some(0..text.len()));
        // A stale menu payload for another message leaves the selection alone.
        assert!(!select_all_text("другое"));
        assert_eq!(range_for(chat, message, &text), Some(0..text.len()));
    }

    #[test]
    fn a_new_chat_drops_the_selection() {
        let chat = Uuid::new_v4();
        let text: SharedString = "hello".into();
        begin(chat, Uuid::new_v4(), text.clone(), 0..5, 0.0, 0.0);
        begin_frame(Uuid::new_v4());
        assert!(selected_text_for(&text).is_none());
    }
}
