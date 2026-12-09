//! Builder and render entry point of the text field: content types, styling
//! state and the mouse handlers that map a pointer to a character index.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    App, Bounds, DispatchPhase, ElementId, IntoElement, LongPressEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, RenderOnce, SharedString, StyledText, TextLayout,
    TextRun, Window, canvas, div, prelude::*, px,
};

use crate::client::frames::main::accepts_long_press;
use crate::client::theme::Theme;
use crate::client::widgets::text_edit::TextCursor;

use super::element::WrappedTextField;
use super::layout::{caret, caret_id, cursor_index, line_ranges, text_line, wrapped_cursor_index};

type FieldHandler = Box<dyn Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static>;
type DragHandler = Box<dyn Fn(usize, &MouseMoveEvent, &mut Window, &mut App) + 'static>;
type LongPressHandler = Box<dyn Fn(usize, &LongPressEvent, &mut Window, &mut App) + 'static>;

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
    /// Optional per-range styling. Empty leaves the text on the inherited style.
    runs: Vec<TextRun>,
    on_activate: Option<FieldHandler>,
    on_drag: Option<DragHandler>,
    on_context: Option<FieldHandler>,
    on_long_press: Option<LongPressHandler>,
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
            runs: Vec::new(),
            on_activate: None,
            on_drag: None,
            on_context: None,
            on_long_press: None,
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

    /// Paints the value with the given styled runs. Their lengths must sum to
    /// the value length; the caller builds them from the same text and spans.
    pub fn runs(mut self, runs: Vec<TextRun>) -> Self {
        self.runs = runs;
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

    /// Called once when a touch stays inside the platform's touch slop for the
    /// long-press duration, with the character index under the press point.
    /// A pan cancels the press before this runs; the release does not also tap.
    pub fn on_long_press<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &LongPressEvent, &mut Window, &mut App) + 'static,
    {
        self.on_long_press = Some(Box::new(handler));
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
            runs,
            on_activate,
            on_drag,
            on_context,
            on_long_press,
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

        // Long presses arrive as window gesture events, not through the div's
        // mouse handlers: a touch only becomes one after the platform's hold
        // timeout, and a pan cancels it first. The canvas exists only to
        // register the listener during paint; it paints nothing.
        if let Some(on_long_press) = on_long_press {
            let value = value.clone();
            let bounds = text_bounds.clone();
            let wrapped_layout = wrapped_layout.clone();
            let handler: Rc<LongPressHandler> = Rc::new(on_long_press);
            area = area.child(
                canvas(
                    |_, _, _| (),
                    move |canvas_bounds, _, window, _| {
                        let handler = handler.clone();
                        let value = value.clone();
                        let bounds = bounds.clone();
                        let wrapped_layout = wrapped_layout.clone();
                        window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble
                                || !accepts_long_press(
                                    event.phase,
                                    canvas_bounds.contains(&event.start_position),
                                )
                            {
                                return;
                            }
                            let index = {
                                let layout = wrapped_layout.borrow();
                                match layout.as_ref() {
                                    Some(layout) => {
                                        wrapped_cursor_index(layout, &value, event.start_position)
                                    }
                                    None => cursor_index(
                                        window,
                                        &value,
                                        masked,
                                        font_size,
                                        multiline,
                                        bounds.get(),
                                        event.start_position,
                                    ),
                                }
                            };
                            // Claim the gesture so its release does not
                            // also arrive as a tap.
                            window.prevent_default();
                            handler(index, event, window, cx);
                        });
                    },
                )
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full(),
            );
        }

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
                let text = if runs.is_empty() {
                    StyledText::new(value.clone())
                } else {
                    StyledText::new(value.clone()).with_runs(runs)
                };
                area = area.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .text_size(px(font_size))
                        .text_color(text_color)
                        .child(WrappedTextField {
                            text,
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
