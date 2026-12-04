//! Compact window root: a small, semi-transparent always-available chat
//! overlay. No top bar, no styling chrome: just the message list and one
//! input row whose right edge carries the "back to normal" button.

use gpui::{
    AnyWindowHandle, ClickEvent, Context, IntoElement, Render, Window, div, prelude::*, px,
};

use crate::client::theme::Theme;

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

        // Semi-transparent backdrop so the desktop shows through.
        let mut backdrop = theme.colors.window_background.rgba();
        backdrop.a = 0.82;

        let accent = theme.colors.accent.rgba();
        let accent_hover = theme.colors.accent_hover.rgba();
        let input_bg = theme.colors.input.rgba();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(backdrop)
            .text_color(theme.colors.text_primary.rgba())
            .text_size(px(theme.metrics.font_size))
            // Message list (empty for now).
            .child(
                div()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_muted.rgba())
                    .child("No chat selected"),
            )
            // Input row with the back button tucked next to the field.
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.metrics.small_spacing))
                    .p(px(theme.metrics.small_spacing))
                    .child(
                        div()
                            .id("compact-input")
                            .flex_1()
                            .h(px(theme.metrics.message_input_height))
                            .px(px(theme.metrics.spacing))
                            .rounded(px(theme.metrics.corner_radius))
                            .bg(input_bg)
                            .text_size(px(theme.metrics.small_font_size))
                            .text_color(theme.colors.text_muted.rgba())
                            .child("Message… (next step)"),
                    )
                    .child(
                        div()
                            .id("compact-back")
                            .px(px(theme.metrics.spacing))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .bg(accent)
                            .hover(|style| style.bg(accent_hover))
                            .text_size(px(theme.metrics.small_font_size))
                            .on_click(cx.listener(CompactView::back_to_main))
                            .child("Full"),
                    ),
            )
    }
}
