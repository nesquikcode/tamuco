//! Builder and render entry point of the text field: content types, styling
//! state and the mouse handlers that map a pointer to a character index.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    App, Bounds, DispatchPhase, ElementId, IntoElement, LongPressEvent, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, RenderOnce, Rgba, SharedString, StyledText,
    TextLayout, TextRun, TouchPhase, Window, canvas, div, prelude::*, px, rgba,
};

use crate::client::theme::Theme;
use crate::client::widgets::text_edit::TextCursor;

use super::element::WrappedTextField;
use super::layout::{caret, caret_id, cursor_index, line_ranges, text_line, wrapped_cursor_index};
use super::scroll::TextScroll;

type FieldHandler = Rc<dyn Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static>;
type DragHandler = Rc<dyn Fn(usize, &MouseMoveEvent, &mut Window, &mut App) + 'static>;
type LongPressHandler = Rc<dyn Fn(usize, &LongPressEvent, &mut Window, &mut App) + 'static>;

/// What one sample of a touch long-press means for the field's selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TouchSelectAction {
    /// The press was recognized inside the field: select the word (or place
    /// the caret) and open the field's menu.
    Begin,
    /// The held finger moved: extend the selection from its anchor.
    Extend,
    /// The finger lifted or the platform cancelled the gesture.
    End,
    /// A sample that does not belong to this field.
    Ignore,
}

/// Classifies a long-press sample.
///
/// The gesture recognizer only emits `Moved`/`Ended` samples while a long press
/// it already recognized stays claimed, and every sample repeats the press'
/// start position. A sample whose start lies inside the field therefore belongs
/// to the field's own gesture; no flag has to survive the redraw that selecting
/// the word triggers.
fn touch_select_action(phase: TouchPhase, started_inside: bool) -> TouchSelectAction {
    if !started_inside {
        return TouchSelectAction::Ignore;
    }
    match phase {
        TouchPhase::Started => TouchSelectAction::Begin,
        TouchPhase::Moved => TouchSelectAction::Extend,
        TouchPhase::Ended | TouchPhase::Cancelled => TouchSelectAction::End,
    }
}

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

/// Theme values a field paints with, copied when the field is built. A field
/// is rebuilt every frame, so holding only these values avoids cloning the
/// whole theme (name, every color string) for each field on each frame.
#[derive(Clone, Copy)]
struct FieldStyle {
    text_primary: Rgba,
    text_muted: Rgba,
    selected: Rgba,
    input: Rgba,
    /// Focus outline, from the semantic `focus_ring` token.
    focus_ring: Rgba,
    /// Resting outline of a filled field, style-aware through [`Theme::border`].
    border: Rgba,
}

impl FieldStyle {
    fn from_theme(theme: &Theme) -> Self {
        Self {
            text_primary: theme.colors.text_primary.rgba(),
            text_muted: theme.colors.text_muted.rgba(),
            selected: theme.colors.selected.rgba(),
            input: theme.colors.input.rgba(),
            focus_ring: theme.focus_ring(),
            border: theme.border(),
        }
    }
}

/// A styled text field shared by the dialogs and the message input.
#[derive(IntoElement)]
pub struct TextField {
    id: ElementId,
    caret_prefix: SharedString,
    style: FieldStyle,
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
    /// Draws the field without its filled plate; used by the composer so the
    /// input blends into the chat background. Dialog fields keep the plate.
    bare: bool,
    /// Optional per-range styling. Empty leaves the text on the inherited style.
    runs: Vec<TextRun>,
    /// Optional vertical scroll state for a field that outgrows `max_height`.
    scroll: Option<Rc<TextScroll>>,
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
            style: FieldStyle::from_theme(theme),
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
            bare: false,
            runs: Vec::new(),
            scroll: None,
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

    /// Drops the filled plate and the resting border: the field becomes
    /// transparent and only outlines itself in the accent colour while focused.
    pub fn bare(mut self) -> Self {
        self.bare = true;
        self
    }

    /// Paints the value with the given styled runs. Their lengths must sum to
    /// the value length; the caller builds them from the same text and spans.
    pub fn runs(mut self, runs: Vec<TextRun>) -> Self {
        self.runs = runs;
        self
    }

    /// Lets the content scroll vertically once it exceeds `max_height`.
    ///
    /// The handle must live in the owning view: the builder is recreated every
    /// frame, so it cannot hold the offset itself. The field follows the
    /// bottom while typing and stops doing so when the user scrolls up.
    pub fn scroll(mut self, scroll: Rc<TextScroll>) -> Self {
        self.scroll = Some(scroll);
        self
    }

    /// Called on a left mouse-down with the character index under the pointer.
    pub fn on_activate<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static,
    {
        self.on_activate = Some(Rc::new(handler));
        self
    }

    /// Called while the left button is held and the pointer moves over the
    /// field. The view extends the selection from the click anchor. A finger
    /// that pans after a long press drives the same handler (the field feeds it
    /// a synthetic left-button move), so touch and mouse selection agree.
    pub fn on_drag<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &MouseMoveEvent, &mut Window, &mut App) + 'static,
    {
        self.on_drag = Some(Rc::new(handler));
        self
    }

    /// Called on a right mouse-down with the character index under the pointer.
    pub fn on_context<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static,
    {
        self.on_context = Some(Rc::new(handler));
        self
    }

    /// Called once when a touch stays inside the platform's touch slop for the
    /// long-press duration, with the character index under the press point.
    /// A pan cancels the press before this runs; the release does not also tap.
    pub fn on_long_press<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &LongPressEvent, &mut Window, &mut App) + 'static,
    {
        self.on_long_press = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for TextField {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            caret_prefix,
            style,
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
            bare,
            runs,
            scroll,
            on_activate,
            on_drag,
            on_context,
            on_long_press,
        } = self;

        let empty = value.is_empty();
        let placeholder_color = style.text_muted;
        let text_color = if empty {
            placeholder_color
        } else {
            style.text_primary
        };
        let selection_color = style.selected;
        let line_height = font_size + 4.0;

        // A bare field paints no plate and only outlines itself while focused,
        // so the composer input blends into the chat background.
        let background = if bare { rgba(0x00000000) } else { style.input };
        let outline = if bare {
            if focused {
                style.focus_ring
            } else {
                rgba(0x00000000)
            }
        } else if focused {
            style.focus_ring
        } else {
            style.border
        };

        let mut field = div()
            .id(id)
            .flex()
            .px(px(padding))
            .rounded(px(radius))
            .bg(background)
            .border_1()
            .border_color(outline)
            .text_size(px(font_size))
            .text_color(text_color)
            .overflow_hidden()
            .when(content_types.contains(ContentTypes::TEXT), |field| {
                field.cursor_text()
            })
            .when(!content_types.contains(ContentTypes::TEXT), |field| {
                field.cursor_pointer()
            });

        // Height of the area that stays visible when the content is taller
        // than `max_height`; also the height the scroll element clips to.
        let mut viewport: Option<f32> = None;
        if multiline {
            // Center the first line inside the minimum height, so a short
            // draft sits in the middle of a pill-shaped field; every extra
            // line then grows the field by one line and keeps the top fixed.
            let vertical_padding = ((height - line_height) / 2.0).max(2.0);
            viewport =
                max_height.map(|max_height| (max_height - vertical_padding * 2.0).max(line_height));
            field = field
                .items_start()
                .flex_col()
                .min_h(px(height))
                .py(px(vertical_padding));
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
        // register the listeners during paint; it paints nothing.
        if on_long_press.is_some() {
            let value = value.clone();
            let bounds = text_bounds.clone();
            let wrapped_layout = wrapped_layout.clone();
            let press = on_long_press.clone();
            let drag = on_drag.clone();
            area = area.child(
                canvas(
                    |_, _, _| (),
                    move |canvas_bounds, _, window, _| {
                        let press = press.clone();
                        let drag = drag.clone();
                        let value = value.clone();
                        let bounds = bounds.clone();
                        let wrapped_layout = wrapped_layout.clone();
                        window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
                            if phase != DispatchPhase::Bubble {
                                return;
                            }
                            let started_inside = canvas_bounds.contains(&event.start_position);
                            match touch_select_action(event.phase, started_inside) {
                                TouchSelectAction::Begin => {
                                    let Some(press) = press.as_ref() else {
                                        return;
                                    };
                                    let index = field_index(
                                        window,
                                        &wrapped_layout,
                                        &value,
                                        masked,
                                        font_size,
                                        multiline,
                                        bounds.get(),
                                        event.start_position,
                                    );
                                    // Claim the gesture so its release does
                                    // not also arrive as a tap.
                                    window.prevent_default();
                                    press(index, event, window, cx);
                                }
                                TouchSelectAction::Extend => {
                                    let Some(drag) = drag.as_ref() else {
                                        return;
                                    };
                                    let index = field_index(
                                        window,
                                        &wrapped_layout,
                                        &value,
                                        masked,
                                        font_size,
                                        multiline,
                                        bounds.get(),
                                        event.position,
                                    );
                                    // Feed the desktop drag handler a synthetic
                                    // left-button move so a finger pan extends
                                    // the selection through the same view logic
                                    // as a mouse drag.
                                    let moved = MouseMoveEvent {
                                        position: event.position,
                                        pressed_button: Some(MouseButton::Left),
                                        modifiers: Modifiers::default(),
                                    };
                                    drag(index, &moved, window, cx);
                                }
                                TouchSelectAction::End | TouchSelectAction::Ignore => {}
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

        if empty {
            let mut row = div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .h(px(line_height))
                .min_w(px(0.0))
                .whitespace_nowrap();
            if focused {
                row = row.child(caret(
                    style.text_primary,
                    font_size,
                    caret_id(&caret_prefix, 0),
                ));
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
                            caret_color: style.text_primary,
                            scroll: scroll.clone(),
                            viewport,
                            layout_out: wrapped_layout.clone(),
                        }),
                );
            } else if multiline {
                for (line_ix, line) in line_ranges(&chars).into_iter().enumerate() {
                    // Only the focused line needs a caret, and its element id
                    // is formatted only then: unfocused fields in a list (the
                    // theme editor) build no caret ids per frame.
                    let caret_at = (focused && cursor.cursor >= line.0 && cursor.cursor <= line.1)
                        .then(|| (cursor.cursor, caret_id(&caret_prefix, line_ix)));
                    area = area.child(text_line(
                        style.text_primary,
                        font_size,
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
                let caret_at = focused.then(|| (cursor.cursor, caret_id(&caret_prefix, 0)));
                area = area.child(text_line(
                    style.text_primary,
                    font_size,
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
                let index = field_index(
                    window,
                    &wrapped_layout,
                    &value,
                    masked,
                    font_size,
                    multiline,
                    bounds.get(),
                    event.position,
                );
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
                let index = field_index(
                    window,
                    &wrapped_layout,
                    &value,
                    masked,
                    font_size,
                    multiline,
                    bounds.get(),
                    event.position,
                );
                on_drag(index, event, window, cx);
            });
        }

        if let Some(on_context) = on_context {
            let value = value.clone();
            let bounds = text_bounds;
            let wrapped_layout = wrapped_layout.clone();
            field = field.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let index = field_index(
                    window,
                    &wrapped_layout,
                    &value,
                    masked,
                    font_size,
                    multiline,
                    bounds.get(),
                    event.position,
                );
                on_context(index, event, window, cx);
            });
        }

        if let Some(scroll) = scroll {
            let line_height = px(font_size + 4.0);
            field = field.on_scroll(move |event, window, cx| {
                // Only consume the gesture when the content overflows; short
                // drafts leave wheel and pan events to their surroundings.
                if !scroll.can_scroll() {
                    return;
                }
                let delta = event.delta.pixel_delta(line_height);
                let dy = f32::from(delta.y);
                if dy == 0.0 {
                    return;
                }
                // Scroll deltas point in the direction the pointer moves the
                // content; the offset grows as content slides up.
                scroll.scroll_by(-dy);
                let view = window.current_view();
                cx.notify(view);
            });
        }

        field
    }
}

/// Character index under a window-space point.
///
/// Uses the wrapped layout painted by [`WrappedTextField`] when it is ready and
/// falls back to the per-line measured advance otherwise, so the index stays
/// correct before the first prepaint.
#[allow(clippy::too_many_arguments)]
fn field_index(
    window: &mut Window,
    wrapped_layout: &RefCell<Option<TextLayout>>,
    value: &str,
    masked: bool,
    font_size: f32,
    multiline: bool,
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
) -> usize {
    let layout = wrapped_layout.borrow();
    match layout.as_ref() {
        Some(layout) => wrapped_cursor_index(layout, value, position),
        None => cursor_index(
            window, value, masked, font_size, multiline, bounds, position,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_press_begins_selection_only_inside_the_field() {
        assert_eq!(
            touch_select_action(TouchPhase::Started, true),
            TouchSelectAction::Begin
        );
        assert_eq!(
            touch_select_action(TouchPhase::Started, false),
            TouchSelectAction::Ignore
        );
    }

    #[test]
    fn a_held_finger_extends_the_selection() {
        assert_eq!(
            touch_select_action(TouchPhase::Moved, true),
            TouchSelectAction::Extend
        );
        // A move whose press started elsewhere belongs to another element.
        assert_eq!(
            touch_select_action(TouchPhase::Moved, false),
            TouchSelectAction::Ignore
        );
    }

    #[test]
    fn release_and_cancel_end_the_selection() {
        assert_eq!(
            touch_select_action(TouchPhase::Ended, true),
            TouchSelectAction::End
        );
        assert_eq!(
            touch_select_action(TouchPhase::Cancelled, true),
            TouchSelectAction::End
        );
        assert_eq!(
            touch_select_action(TouchPhase::Ended, false),
            TouchSelectAction::Ignore
        );
    }
}
