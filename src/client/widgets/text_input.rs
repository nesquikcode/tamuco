//! Reusable single-line text field.
//!
//! The field owns only presentation. Tapping it calls the view-supplied
//! `on_activate` handler, which focuses the invisible key anchor and opens the
//! software keyboard. Taps never toggle the IME: a field that is already
//! focused must not close the keyboard when it is tapped again.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, ElementId, IntoElement, MouseButton, MouseDownEvent, RenderOnce,
    SharedString, Window, div, prelude::*, px,
};

use crate::client::theme::Theme;

type Activate = Box<dyn Fn(&MouseDownEvent, &mut Window, &mut App) + 'static>;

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
    height: f32,
    font_size: f32,
    padding: f32,
    radius: f32,
    grow: bool,
    on_activate: Option<Activate>,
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
            height: 36.0,
            font_size: theme.metrics.font_size,
            padding: theme.metrics.spacing,
            radius: 6.0,
            grow: false,
            on_activate: None,
        }
    }

    /// Shows the caret and the focused border.
    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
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

    /// Called on a left mouse-down on the field. Focus and keyboard handling
    /// live in the view, not in the field.
    pub fn on_activate<F>(mut self, handler: F) -> Self
    where
        F: Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    {
        self.on_activate = Some(Box::new(handler));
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
            height,
            font_size,
            padding,
            radius,
            grow,
            on_activate,
        } = self;

        let empty = value.is_empty();
        let shown: SharedString = if empty {
            placeholder
        } else if masked {
            "*".repeat(value.chars().count()).into()
        } else {
            value
        };
        let text_color = if empty {
            theme.colors.text_muted.rgba()
        } else {
            theme.colors.text_primary.rgba()
        };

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
            .cursor_text();

        if grow {
            field = field.flex_1().min_w(px(0.0));
        }

        let text = div().min_w(px(0.0)).truncate().child(shown);
        let mut row = div().flex().items_center().min_w(px(0.0)).overflow_hidden();

        // The caret goes before the placeholder and after real text, so an
        // empty field looks like a normal focused input.
        row = match (focused, empty) {
            (true, true) => row.child(caret(&theme, font_size, caret_id)).child(text),
            (true, false) => row.child(text).child(caret(&theme, font_size, caret_id)),
            (false, _) => row.child(text),
        };

        field = field.child(row);

        if let Some(on_activate) = on_activate {
            field = field.on_mouse_down(MouseButton::Left, move |event, window, cx| {
                // Keep the dialog backdrop or chat pane from treating this as a
                // tap outside the field.
                cx.stop_propagation();
                on_activate(event, window, cx);
            });
        }

        field
    }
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
