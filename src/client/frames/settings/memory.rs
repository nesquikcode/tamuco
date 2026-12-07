//! Memory page: automatic attachment download threshold presets.

use gpui::{Context, Div, div, prelude::*, px};

use crate::client::config::ClientConfig;
use crate::client::frames::main::MainView;
use crate::client::theme::Theme;

pub(super) fn memory_body(
    config: &ClientConfig,
    theme: &Theme,
    error: Option<&str>,
    cx: &mut Context<MainView>,
) -> Div {
    const PRESETS: [u32; 7] = [0, 1, 5, 10, 25, 50, 100];
    let current = config.memory.auto_download_max_mb;

    let mut presets = div()
        .flex()
        .flex_wrap()
        .gap(px(theme.metrics.small_spacing));

    for mb in PRESETS {
        let selected = current == mb;
        let bg = if selected {
            theme.colors.accent.rgba()
        } else {
            theme.colors.input.rgba()
        };
        let hover = if selected {
            theme.colors.accent_hover.rgba()
        } else {
            theme.colors.hover.rgba()
        };
        presets = presets.child(
            div()
                .id(("auto-download-preset", mb as usize))
                .px(px(theme.metrics.spacing))
                .py(px(5.0))
                .rounded(px(4.0))
                .bg(bg)
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
                    view.set_auto_download_max_mb(mb, window, cx);
                }))
                .child(if mb == 0 {
                    "Off".to_string()
                } else {
                    format!("{mb} MB")
                }),
        );
    }

    let body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Automatic downloads"),
        )
        .child(presets)
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(
                    "Attachments up to this size download in the background. \
                     Off downloads nothing until you tap it.",
                ),
        );

    match error {
        Some(error) => body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .child(error.to_string()),
        ),
        None => body,
    }
}
