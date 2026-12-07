//! Reusable text field.
//!
//! The field owns only presentation. It reports the character index under the
//! pointer through `on_activate` (left click), `on_drag` (selection drag) and
//! `on_context` (right click), while the owning view stores the editable
//! [`TextCursor`] and applies the editing commands. Taps never toggle the IME:
//! a field that is already focused must not close the keyboard when it is
//! tapped again.
//!
//! Multi-line fields let the text system wrap the value to the field width
//! while hard line breaks (`\n`) start new paragraphs, so manual breaks
//! (Shift+Enter on desktop, IME Enter on Android) and automatic wrapping stay
//! visible, selectable and hit-testable.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId,
    IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, RenderOnce,
    Rgba, SharedString, StyledText, TextLayout, Window, canvas, div, fill, point, prelude::*, px,
    size,
};

use crate::client::theme::Theme;
use crate::client::widgets::text_edit::TextCursor;

type FieldHandler = Box<dyn Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static>;
type DragHandler = Box<dyn Fn(usize, &MouseMoveEvent, &mut Window, &mut App) + 'static>;

/// Content kinds a field accepts. Used by the view when routing a paste and by
/// the widget to pick the pointer cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentTypes(u8);

impl ContentTypes {
    pub const TEXT: Self = Self(0b0001);
    pub const FILES: Self = Self(0b0010);

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl Default for ContentTypes {
    fn default() -> Self {
        Self::TEXT
    }
}

/// A styled text field shared by the dialogs and the message input.
#[derive(IntoElement)]
pub struct TextField {
    id: ElementId,
    caret_prefix: SharedString,
    theme: Theme,
    value: SharedString,
    placeholder: SharedString,
    focused: bool,
    masked: bool,
    editing: Option<TextCursor>,
    content_types: ContentTypes,
    height: f32,
    max_height: Option<f32>,
    font_size: f32,
    padding: f32,
    radius: f32,
    grow: bool,
    multiline: bool,
    on_activate: Option<FieldHandler>,
    on_drag: Option<DragHandler>,
    on_context: Option<FieldHandler>,
}

impl TextField {
    /// Builds a field sized by the theme's dialog defaults.
    pub fn new(
        id: impl Into<SharedString>,
        theme: &Theme,
        value: impl Into<SharedString>,
        placeholder: impl Into<SharedString>,
    ) -> Self {
        let id: SharedString = id.into();
        Self {
            id: ElementId::Name(id.clone()),
            caret_prefix: format!("{id}-caret").into(),
            theme: theme.clone(),
            value: value.into(),
            placeholder: placeholder.into(),
            focused: false,
            masked: false,
            editing: None,
            content_types: ContentTypes::default(),
            height: 36.0,
            max_height: None,
            font_size: theme.metrics.font_size,
            padding: theme.metrics.spacing,
            radius: 6.0,
            grow: false,
            multiline: false,
            on_activate: None,
            on_drag: None,
            on_context: None,
        }
    }

    /// Shows the caret and the focused border.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Caret and selection to draw while focused.
    pub fn editing(mut self, cursor: TextCursor) -> Self {
        self.editing = Some(cursor);
        self
    }

    /// Declares the kinds of data the field accepts.
    pub fn content_types(mut self, content_types: ContentTypes) -> Self {
        self.content_types = content_types;
        self
    }

    /// Renders the value as bullets (recovery password).
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// Fixed height of a single-line field; minimum height when multi-line.
    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// Caps the growing height of a multi-line field (content is clipped when
    /// it is exceeded).
    pub fn max_height(mut self, max_height: f32) -> Self {
        self.max_height = Some(max_height);
        self
    }

    pub fn font_size(mut self, font_size: f32) -> Self {
        self.font_size = font_size;
        self
    }

    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    /// Fills the remaining width (the message input).
    pub fn grow(mut self) -> Self {
        self.grow = true;
        self
    }

    /// Allows several visual lines; `\n` starts a new one.
    pub fn multiline(mut self) -> Self {
        self.multiline = true;
        self
    }

    /// Called on a left mouse-down with the character index under the pointer.
    pub fn on_activate<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static,
    {
        self.on_activate = Some(Box::new(handler));
        self
    }

    /// Called while the left button is held and the pointer moves over the
    /// field. The view extends the selection from the click anchor.
    pub fn on_drag<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &MouseMoveEvent, &mut Window, &mut App) + 'static,
    {
        self.on_drag = Some(Box::new(handler));
        self
    }

    /// Called on a right mouse-down with the character index under the pointer.
    pub fn on_context<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static,
    {
        self.on_context = Some(Box::new(handler));
        self
    }
}

impl RenderOnce for TextField {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            caret_prefix,
            theme,
            value,
            placeholder,
            focused,
            masked,
            editing,
            content_types,
            height,
            max_height,
            font_size,
            padding,
            radius,
            grow,
            multiline,
            on_activate,
            on_drag,
            on_context,
        } = self;

        let empty = value.is_empty();
        let placeholder_color = theme.colors.text_muted.rgba();
        let text_color = if empty {
            placeholder_color
        } else {
            theme.colors.text_primary.rgba()
        };
        let selection_color = theme.colors.selected.rgba();
        let line_height = font_size + 4.0;

        let mut field = div()
            .id(id)
            .flex()
            .px(px(padding))
            .rounded(px(radius))
            .bg(theme.colors.input.rgba())
            .border_1()
            .border_color(if focused {
                theme.colors.accent.rgba()
            } else {
                theme.colors.divider.rgba()
            })
            .text_size(px(font_size))
            .text_color(text_color)
            .overflow_hidden()
            .when(content_types.contains(ContentTypes::TEXT), |field| {
                field.cursor_text()
            })
            .when(!content_types.contains(ContentTypes::TEXT), |field| {
                field.cursor_pointer()
            });

        if multiline {
            field = field.items_start().flex_col().min_h(px(height)).py(px(2.0));
            if let Some(max_height) = max_height {
                field = field.max_h(px(max_height));
            }
        } else {
            field = field.items_center().h(px(height));
        }

        if grow {
            field = field.flex_1().min_w(px(0.0));
        }

        let mut area = div()
            .relative()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden();
        if multiline {
            area = area.flex_col();
        } else {
            area = area.items_center();
        }

        let text_bounds: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
        let paint_bounds = text_bounds.clone();
        area = area.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| paint_bounds.set(bounds),
            )
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full(),
        );
        // Filled by [`WrappedTextField`] during prepaint; the pointer handlers
        // use the same wrapped layout to map a click to a character.
        let wrapped_layout: Rc<RefCell<Option<TextLayout>>> = Rc::new(RefCell::new(None));

        if empty {
            let mut row = div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .h(px(line_height))
                .min_w(px(0.0))
                .whitespace_nowrap();
            if focused {
                row = row.child(caret(&theme, font_size, caret_id(&caret_prefix, 0)));
            }
            row = row.child(div().min_w(px(0.0)).whitespace_nowrap().child(placeholder));
            // A multi-line field is taller than one line: center the placeholder
            // row in the free space instead of pinning it to the top edge.
            if multiline {
                area = area.justify_center();
            }
            area = area.child(row);
        } else {
            let mut cursor = editing.unwrap_or_else(|| TextCursor::at_end(&value));
            cursor.clamp(&value);
            let range = cursor.range();
            let chars: Vec<char> = value.chars().collect();

            if multiline && !masked {
                area = area.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .text_size(px(font_size))
                        .text_color(text_color)
                        .child(WrappedTextField {
                            text: StyledText::new(value.clone()),
                            value: value.clone(),
                            cursor,
                            focused,
                            selection_color,
                            caret_color: theme.colors.text_primary.rgba(),
                            layout_out: wrapped_layout.clone(),
                        }),
                );
            } else if multiline {
                for (line_ix, line) in line_ranges(&chars).into_iter().enumerate() {
                    let caret_at = (focused && cursor.cursor >= line.0 && cursor.cursor <= line.1)
                        .then_some(cursor.cursor);
                    area = area.child(text_line(
                        &theme,
                        font_size,
                        caret_id(&caret_prefix, line_ix),
                        masked,
                        text_color,
                        selection_color,
                        &chars,
                        line,
                        range.clone(),
                        caret_at,
                    ));
                }
            } else {
                let caret_at = focused.then_some(cursor.cursor);
                area = area.child(text_line(
                    &theme,
                    font_size,
                    caret_id(&caret_prefix, 0),
                    masked,
                    text_color,
                    selection_color,
                    &chars,
                    (0, chars.len()),
                    range,
                    caret_at,
                ));
            }
        }

        field = field.child(area);

        if let Some(on_activate) = on_activate {
            let value = value.clone();
            let bounds = text_bounds.clone();
            let wrapped_layout = wrapped_layout.clone();
            field = field.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                // Keep the dialog backdrop or chat pane from treating this as a
                // tap outside the field.
                cx.stop_propagation();
                let index = {
                    let layout = wrapped_layout.borrow();
                    match layout.as_ref() {
                        Some(layout) => wrapped_cursor_index(layout, &value, event.position),
                        None => cursor_index(
                            window,
                            &value,
                            masked,
                            font_size,
                            multiline,
                            bounds.get(),
                            event.position,
                        ),
                    }
                };
                on_activate(index, event, window, cx);
            });
        }

        if let Some(on_drag) = on_drag {
            let value = value.clone();
            let bounds = text_bounds.clone();
            let wrapped_layout = wrapped_layout.clone();
            field = field.on_mouse_move(move |event, window, cx| {
                if !event.dragging() {
                    return;
                }
                let index = {
                    let layout = wrapped_layout.borrow();
                    match layout.as_ref() {
                        Some(layout) => wrapped_cursor_index(layout, &value, event.position),
                        None => cursor_index(
                            window,
                            &value,
                            masked,
                            font_size,
                            multiline,
                            bounds.get(),
                            event.position,
                        ),
                    }
                };
                on_drag(index, event, window, cx);
            });
        }

        if let Some(on_context) = on_context {
            let value = value.clone();
            let bounds = text_bounds;
            let wrapped_layout = wrapped_layout.clone();
            field = field.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let index = {
                    let layout = wrapped_layout.borrow();
                    match layout.as_ref() {
                        Some(layout) => wrapped_cursor_index(layout, &value, event.position),
                        None => cursor_index(
                            window,
                            &value,
                            masked,
                            font_size,
                            multiline,
                            bounds.get(),
                            event.position,
                        ),
                    }
                };
                on_context(index, event, window, cx);
            });
        }

        field
    }
}

/// Multi-line body rendered through the text system: soft wraps and hard line
/// breaks come from the same layout that the caret, selection and pointer
/// hit-testing use.
struct WrappedTextField {
    text: StyledText,
    value: SharedString,
    cursor: TextCursor,
    focused: bool,
    selection_color: Rgba,
    caret_color: Rgba,
    /// Kept in sync during prepaint so the field's pointer handlers can map a
    /// click to a character with the exact layout that was painted.
    layout_out: Rc<RefCell<Option<TextLayout>>>,
}

impl Element for WrappedTextField {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.text.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text
            .prepaint(id, inspector_id, bounds, request_layout, window, cx);
        *self.layout_out.borrow_mut() = Some(self.text.layout().clone());
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.text.layout().clone();
        paint_selection(
            &layout,
            &self.value,
            self.cursor.range(),
            self.selection_color,
            window,
        );
        self.text.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
        if self.focused {
            paint_caret(
                &layout,
                &self.value,
                self.cursor.cursor,
                self.caret_color,
                window,
            );
        }
    }
}

impl IntoElement for WrappedTextField {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

/// Paints the selection highlight underneath the glyphs. Selection endpoints
/// are character indices; a selection that crosses a soft wrap or a hard line
/// break fills the rest of the row and the start of the following rows.
fn paint_selection(
    layout: &TextLayout,
    value: &str,
    range: Range<usize>,
    color: Rgba,
    window: &mut Window,
) {
    if range.start >= range.end {
        return;
    }
    let (Some(start), Some(end)) = (
        layout.position_for_index(char_to_byte(value, range.start)),
        layout.position_for_index(char_to_byte(value, range.end)),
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

fn paint_caret(layout: &TextLayout, value: &str, cursor: usize, color: Rgba, window: &mut Window) {
    let Some(position) = layout.position_for_index(char_to_byte(value, cursor)) else {
        return;
    };
    paint_rect(window, position, px(1.0), layout.line_height(), color);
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

/// Maps a wrapped-layout byte index back to the character index the owning
/// view stores in its [`TextCursor`].
fn wrapped_cursor_index(layout: &TextLayout, value: &str, position: Point<Pixels>) -> usize {
    let byte = match layout.index_for_position(position) {
        Ok(byte) | Err(byte) => byte,
    };
    byte_to_char(value, byte)
}

fn char_to_byte(value: &str, index: usize) -> usize {
    value
        .char_indices()
        .nth(index)
        .map(|(byte, _)| byte)
        .unwrap_or(value.len())
}

fn byte_to_char(value: &str, byte: usize) -> usize {
    let mut byte = byte.min(value.len());
    while byte > 0 && !value.is_char_boundary(byte) {
        byte -= 1;
    }
    value[..byte].chars().count()
}

/// The value sliced into `(start, end)` character ranges, excluding the `\n`
/// separators. A trailing newline produces a final empty line.
fn line_ranges(chars: &[char]) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, ch) in chars.iter().enumerate() {
        if *ch == '\n' {
            lines.push((start, index));
            start = index + 1;
        }
    }
    lines.push((start, chars.len()));
    lines
}

/// Renders one visual line with its share of the selection and the caret.
#[allow(clippy::too_many_arguments)]
fn text_line(
    theme: &Theme,
    font_size: f32,
    caret_id: ElementId,
    masked: bool,
    text_color: Rgba,
    selection_color: Rgba,
    chars: &[char],
    line: (usize, usize),
    range: Range<usize>,
    caret_at: Option<usize>,
) -> gpui::Div {
    let (start, end) = line;
    let sel_start = range.start.clamp(start, end);
    let sel_end = range.end.clamp(start, end);

    let mut row = div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .h(px(font_size + 4.0))
        .min_w(px(0.0))
        .whitespace_nowrap();

    if sel_start > start {
        row = row.child(plain_segment(masked, &chars[start..sel_start], text_color));
    }
    if caret_at == Some(sel_start) {
        row = row.child(caret(theme, font_size, caret_id.clone()));
    }
    if sel_end > sel_start {
        row = row.child(
            plain_segment(masked, &chars[sel_start..sel_end], text_color)
                .rounded(px(2.0))
                .bg(selection_color),
        );
    }
    if sel_end > sel_start && caret_at == Some(sel_end) {
        row = row.child(caret(theme, font_size, caret_id));
    }
    if end > sel_end {
        row = row.child(plain_segment(masked, &chars[sel_end..end], text_color));
    }

    row
}

fn plain_segment(masked: bool, text: &[char], color: Rgba) -> gpui::Div {
    let shown: SharedString = if masked {
        "*".repeat(text.len()).into()
    } else {
        text.iter().collect::<String>().into()
    };
    div().whitespace_nowrap().text_color(color).child(shown)
}

fn caret_id(prefix: &SharedString, line: usize) -> ElementId {
    ElementId::Name(format!("{prefix}-{line}").into())
}

/// Approximates the character index under `position` using the measured advance
/// of each glyph. Always returns an index inside the value.
fn cursor_index(
    window: &mut Window,
    value: &str,
    masked: bool,
    font_size: f32,
    multiline: bool,
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
) -> usize {
    let chars: Vec<char> = value.chars().collect();
    if chars.is_empty() || bounds.size.width <= px(0.0) {
        return 0;
    }

    let (start, end) = if multiline {
        let lines = line_ranges(&chars);
        let line_height = font_size + 4.0;
        let y = (f32::from(position.y) - f32::from(bounds.top())).max(0.0);
        let line_ix = ((y / line_height).floor() as usize).min(lines.len() - 1);
        lines[line_ix]
    } else {
        (0, chars.len())
    };

    let pointer = f32::from(position.x) - f32::from(bounds.left());
    if pointer <= 0.0 {
        return start;
    }

    let style = window.text_style();
    let font_id = window.text_system().resolve_font(&style.font());
    let system = window.text_system();
    let mut width = 0.0;
    for (index, ch) in chars[start..end].iter().enumerate() {
        let shown = if masked { '*' } else { *ch };
        let advance = system
            .advance(font_id, px(font_size), shown)
            .map(|size| f32::from(size.width))
            .unwrap_or(font_size * 0.6);
        if pointer < width + advance / 2.0 {
            return start + index;
        }
        width += advance;
        if pointer < width {
            return start + index + 1;
        }
    }
    end
}

fn caret(theme: &Theme, font_size: f32, id: ElementId) -> gpui::AnyElement {
    let caret = div()
        .flex_shrink_0()
        .w(px(1.0))
        .h(px(font_size + 4.0))
        .ml(px(1.0))
        .bg(theme.colors.text_primary.rgba());

    // Blinking schedules a repaint 12 times a second for as long as a field
    // is focused, which redraws the entire view (including the message list)
    // even when nothing else changed. That is far too expensive on Android, so
    // the caret there stays solid and frames are only produced on input.
    if cfg!(target_os = "android") {
        return caret.into_any_element();
    }

    caret
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1060))
                .repeat()
                .with_max_fps(12.0),
            |caret, delta| caret.opacity(if delta < 0.5 { 1.0 } else { 0.0 }),
        )
        .into_any_element()
}
