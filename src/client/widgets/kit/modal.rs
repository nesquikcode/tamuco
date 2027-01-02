//! Modal overlay shell: full-window scrim plus a centered, scrollable panel.
//!
//! The panel width is a constant supplied by the caller and never animates:
//! animating it re-wrapped every label in the panel on each frame and missed
//! the line-layout cache for all panel text. The appear animation only fades
//! opacity and slides the panel up by at most 14 px. The scrim is one
//! full-window quad in `theme.overlay()` faded by `appear`; the panel paints
//! with `theme.panel_bg()`, `theme.border()` and `theme.radius()`.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, ElementId, IntoElement, MouseButton, MouseDownEvent, SharedString,
    Window, div, prelude::*, px,
};

use crate::client::theme::{Theme, fade};

use super::KitStyle;
use super::button::{Button, ButtonSize, ButtonVariant};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type MouseDownHandler = Rc<dyn Fn(&MouseDownEvent, &mut Window, &mut App)>;

/// Full-window modal shell.
///
/// Both element ids are supplied by the caller so two modals rendered at once
/// (an overlay transitioning out while the next one fades in) never collide:
/// `scroll_id` owns the scroll state of the panel container and `close_id`
/// owns the header close button.
pub struct Modal {
    kit: KitStyle,
    panel_width: f32,
    appear: f32,
    scroll_id: ElementId,
    close_id: ElementId,
    title: Option<SharedString>,
    on_close: Option<ClickHandler>,
    on_backdrop: Option<MouseDownHandler>,
    body: Vec<AnyElement>,
    footer: Vec<AnyElement>,
}

impl Modal {
    /// Creates a modal sized `panel_width` wide (clamped to the window by the
    /// caller) at `appear` progress (`0.0..=1.0`).
    pub fn new(
        scroll_id: impl Into<ElementId>,
        close_id: impl Into<ElementId>,
        theme: &Theme,
        panel_width: f32,
        appear: f32,
    ) -> Self {
        Self::with_kit(
            scroll_id,
            close_id,
            KitStyle::from_theme(theme),
            panel_width,
            appear,
        )
    }

    /// Creates a modal from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(
        scroll_id: impl Into<ElementId>,
        close_id: impl Into<ElementId>,
        kit: KitStyle,
        panel_width: f32,
        appear: f32,
    ) -> Self {
        Self {
            kit,
            panel_width,
            appear: appear.clamp(0.0, 1.0),
            scroll_id: scroll_id.into(),
            close_id: close_id.into(),
            title: None,
            on_close: None,
            on_backdrop: None,
            body: Vec::new(),
            footer: Vec::new(),
        }
    }

    /// Adds a title row. With [`Modal::on_close`] it also shows a ghost close
    /// button on the right of the title.
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Registers the close button handler for the title row.
    pub fn on_close<F>(mut self, handler: F) -> Self
    where
        F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    {
        self.on_close = Some(Rc::new(handler));
        self
    }

    /// Called on a left mouse-down on the scrim/backdrop. The panel stops
    /// propagation on every press inside it, so this handler only sees presses
    /// outside the panel; used to dismiss a text input and clear focus.
    pub fn on_backdrop<F>(mut self, handler: F) -> Self
    where
        F: Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    {
        self.on_backdrop = Some(Rc::new(handler));
        self
    }

    /// Adds a body element.
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.body.push(child.into_any_element());
        self
    }

    /// Adds a footer element below the body.
    pub fn footer(mut self, child: impl IntoElement) -> Self {
        self.footer.push(child.into_any_element());
        self
    }
}

impl IntoElement for Modal {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            kit,
            panel_width,
            appear,
            scroll_id,
            close_id,
            title,
            on_close,
            on_backdrop,
            body,
            footer,
        } = self;

        let scrim = fade(kit.overlay, appear);

        let mut panel = div()
            .w(px(panel_width))
            .flex_shrink_0()
            .opacity(appear)
            .mt(px((1.0 - appear) * 14.0))
            .flex()
            .flex_col()
            .gap(px(kit.spacing))
            .p(px(kit.spacing + 4.0))
            .rounded(px(kit.radius))
            .bg(kit.panel)
            .border_1()
            .border_color(kit.border)
            // Presses inside the panel belong to the panel's controls; they
            // must not bubble to the backdrop (which dismisses text input and
            // collapses focus on the soft keyboard).
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if let Some(title) = title {
            let mut header = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(kit.spacing))
                .child(
                    div()
                        .text_size(px(kit.title_font_size))
                        .text_color(kit.text_primary)
                        .child(title),
                );
            if let Some(handler) = on_close {
                header = header.child(
                    Button::from_kit(close_id, kit, "Закрыть")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .on_click(move |event, window, cx| handler(event, window, cx)),
                );
            }
            panel = panel.child(header);
        }
        for child in body {
            panel = panel.child(child);
        }
        if !footer.is_empty() {
            let mut row = div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(kit.small_spacing));
            for child in footer {
                row = row.child(child);
            }
            panel = panel.child(row);
        }

        let mut root = div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full()
            .occlude();
        if let Some(handler) = on_backdrop {
            root = root.on_mouse_down(gpui::MouseButton::Left, move |event, window, cx| {
                handler(event, window, cx)
            });
        }

        root.child(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .bg(scrim),
        )
        .child(
            div()
                .id(scroll_id)
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .py(px(kit.spacing))
                .child(panel),
        )
        .into_any_element()
    }
}
