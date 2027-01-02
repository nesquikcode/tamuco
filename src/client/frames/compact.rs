//! Compact window root: a small, semi-transparent always-available chat
//! overlay. No top bar, no styling chrome: just the message list and one
//! input row whose right edge carries the "back to normal" button.

use gpui::{
    AnyWindowHandle, ClickEvent, Context, IntoElement, Render, Window, div, prelude::*, px,
};

use crate::client::theme::Theme;
use crate::client::widgets::kit::{Button, ButtonSize, ButtonVariant, KitStyle};

pub struct CompactView {
    main_window: AnyWindowHandle,
}

impl CompactView {
    pub fn new(main_window: AnyWindowHandle, _cx: &mut Context<Self>) -> Self {
        Self { main_window }
    }

    fn back_to_main(&mut self, _event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self
            .main_window
            .update(cx, |_, main, _| main.activate_window());
        window.remove_window();
    }
}

impl Render for CompactView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>().clone();
        let kit = KitStyle::from_theme(&theme);

        // Translucent scrim over the desktop: the theme's window background
        // with a fixed alpha so the overlay stays see-through.
        let mut backdrop = theme.colors.window_background.rgba();
        backdrop.a = 0.82;

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(backdrop)
            .text_color(kit.text_primary)
            .text_size(px(kit.font_size))
            // Message list (empty for now).
            .child(
                div()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_muted)
                    .child("No chat selected"),
            )
            // Input row with the back button tucked next to the field.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(kit.small_spacing))
                    .p(px(kit.small_spacing))
                    .child(
                        div()
                            .id("compact-input")
                            .flex_1()
                            .h(px(theme.metrics.message_input_height))
                            .px(px(kit.spacing))
                            .rounded(px(kit.radius))
                            .bg(kit.input)
                            .text_size(px(kit.small_font_size))
                            .text_color(kit.text_muted)
                            .child("Message… (next step)"),
                    )
                    .child(
                        Button::from_kit_variant(
                            "compact-back",
                            kit,
                            "Full",
                            ButtonVariant::Primary,
                        )
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(CompactView::back_to_main)),
                    ),
            )
    }
}
