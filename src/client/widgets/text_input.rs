//! Reusable single-line text field.
//!
//! The field owns only presentation. It reports the character index under the
//! pointer through `on_activate` (left click) and `on_context` (right click),
//! while the owning view stores the editable [`TextCursor`] and applies the
//! editing commands. Taps never toggle the IME: a field that is already
//! focused must not close the keyboard when it is tapped again.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, Bounds, ElementId, IntoElement, MouseButton, MouseDownEvent,
    Pixels, RenderOnce, SharedString, Window, canvas, div, prelude::*, px,
};

use crate::client::theme::Theme;
use crate::client::widgets::text_edit::TextCursor;

type FieldHandler = Box<dyn Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static>;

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
    caret_id: ElementId,
    theme: Theme,
    value: SharedString,
    placeholder: SharedString,
    focused: bool,
    masked: bool,
    editing: Option<TextCursor>,
    content_types: ContentTypes,
    height: f32,
    font_size: f32,
    padding: f32,
    radius: f32,
    grow: bool,
    on_activate: Option<FieldHandler>,
    on_context: Option<FieldHandler>,
}

impl TextField {
    /// Builds a field sized by the theme's dialog defaults.
    pub fn new(
        id: &'static str,
        theme: &Theme,
        value: impl Into<SharedString>,
        placeholder: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: ElementId::Name(id.into()),
            caret_id: ElementId::Name(format!("{id}-caret").into()),
            theme: theme.clone(),
            value: value.into(),
            placeholder: placeholder.into(),
            focused: false,
            masked: false,
            editing: None,
            content_types: ContentTypes::default(),
            height: 36.0,
            font_size: theme.metrics.font_size,
            padding: theme.metrics.spacing,
            radius: 6.0,
            grow: false,
            on_activate: None,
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

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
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

    /// Called on a left mouse-down with the character index under the pointer.
    pub fn on_activate<F>(mut self, handler: F) -> Self
    where
        F: Fn(usize, &MouseDownEvent, &mut Window, &mut App) + 'static,
    {
        self.on_activate = Some(Box::new(handler));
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
            caret_id,
            theme,
            value,
            placeholder,
            focused,
            masked,
            editing,
            content_types,
            height,
            font_size,
            padding,
            radius,
            grow,
            on_activate,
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

        let mut field = div()
            .id(id)
            .flex()
            .items_center()
            .h(px(height))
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

        if grow {
            field = field.flex_1().min_w(px(0.0));
        }

        let mut row = div()
            .relative()
            .flex()
            .items_center()
            .min_w(px(0.0))
            .overflow_hidden()
            .whitespace_nowrap();

        let text_bounds: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
        let paint_bounds = text_bounds.clone();
        row = row.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, _, _| paint_bounds.set(bounds),
            )
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full(),
        );

        if empty {
            if focused {
                row = row.child(caret(&theme, font_size, caret_id));
            }
            row = row.child(div().min_w(px(0.0)).whitespace_nowrap().child(placeholder));
        } else {
            let mut cursor = editing.unwrap_or_else(|| TextCursor::at_end(&value));
            cursor.clamp(&value);
            let chars: Vec<char> = value.chars().collect();
            let range = cursor.range();
            let before: String = chars[..range.start].iter().collect();
            let selected: String = chars[range.start..range.end].iter().collect();
            let after: String = chars[range.end..].iter().collect();

            if !before.is_empty() {
                row = row.child(plain_segment(masked, &before, text_color));
            }
            if focused && cursor.cursor == range.start {
                row = row.child(caret(&theme, font_size, caret_id.clone()));
            }
            if !selected.is_empty() {
                row = row.child(
                    plain_segment(masked, &selected, text_color)
                        .rounded(px(2.0))
                        .bg(selection_color),
                );
            }
            if focused && range.end > range.start && cursor.cursor == range.end {
                row = row.child(caret(&theme, font_size, caret_id));
            }
            if !after.is_empty() {
                row = row.child(plain_segment(masked, &after, text_color));
            }
        }

        field = field.child(row);

        if let Some(on_activate) = on_activate {
            let value = value.clone();
            let masked = masked;
            let bounds = text_bounds.clone();
            field = field.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                // Keep the dialog backdrop or chat pane from treating this as a
                // tap outside the field.
                cx.stop_propagation();
                let index = cursor_index(window, &value, masked, font_size, bounds.get(), event);
                on_activate(index, event, window, cx);
            });
        }

        if let Some(on_context) = on_context {
            let value = value.clone();
            let masked = masked;
            let bounds = text_bounds;
            field = field.on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let index = cursor_index(window, &value, masked, font_size, bounds.get(), event);
                on_context(index, event, window, cx);
            });
        }

        field
    }
}

fn plain_segment(masked: bool, text: &str, color: gpui::Rgba) -> gpui::Div {
    let shown: SharedString = if masked {
        "*".repeat(text.chars().count()).into()
    } else {
        text.to_string().into()
    };
    div().whitespace_nowrap().text_color(color).child(shown)
}

/// Approximates the character index under `event` using the measured advance
/// of each glyph. Always returns an index inside the value.
fn cursor_index(
    window: &mut Window,
    value: &str,
    masked: bool,
    font_size: f32,
    bounds: Bounds<Pixels>,
    event: &MouseDownEvent,
) -> usize {
    let chars: Vec<char> = value.chars().collect();
    if chars.is_empty() || bounds.size.width <= px(0.0) {
        return 0;
    }
    let style = window.text_style();
    let font_id = window.text_system().resolve_font(&style.font());
    let system = window.text_system();
    let pointer = f32::from(event.position.x) - f32::from(bounds.left());
    if pointer <= 0.0 {
        return 0;
    }
    let mut width = 0.0;
    for (index, ch) in chars.iter().enumerate() {
        let shown = if masked { '*' } else { *ch };
        let advance = system
            .advance(font_id, px(font_size), shown)
            .map(|size| f32::from(size.width))
            .unwrap_or(font_size * 0.6);
        if pointer < width + advance / 2.0 {
            return index;
        }
        width += advance;
        if pointer < width {
            return index + 1;
        }
    }
    chars.len()
}

fn caret(theme: &Theme, font_size: f32, id: ElementId) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .w(px(1.0))
        .h(px(font_size + 4.0))
        .ml(px(1.0))
        .bg(theme.colors.text_primary.rgba())
        .with_animation(
            id,
            Animation::new(Duration::from_millis(1060))
                .repeat()
                .with_max_fps(12.0),
            |caret, delta| caret.opacity(if delta < 0.5 { 1.0 } else { 0.0 }),
        )
}
