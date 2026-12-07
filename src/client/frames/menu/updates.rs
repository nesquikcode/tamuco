//! Bottom section of the settings drawer: release channel and installer.
//!
//! Shows the Stable/Dev toggle, then the updater status: the install button
//! when a release is available, progress text while downloading, and a retry
//! row when the check failed.

use gpui::{Context, Div, IntoElement, PathBuilder, Rgba, canvas, div, point, prelude::*, px};

use crate::client::config::UpdateChannel;
use crate::client::frames::main::MainView;
use crate::client::theme::Theme;
use crate::client::update::{self, UpdateStatus};

/// A tap on the error line retries the check.
pub(super) fn updates_section(theme: &Theme, cx: &mut Context<MainView>) -> Div {
    let status = update::status();
    let channel = update::channel();
    let mut section = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(theme.metrics.small_spacing))
        .border_t_1()
        .border_color(theme.colors.divider.rgba())
        .child(update_channel_row(theme, channel, cx));

    section = match &status {
        UpdateStatus::Available(_) => section.child(
            div()
                .id("menu-update")
                .flex()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .h(px(44.0))
                .mt(px(2.0))
                // The section's padding alone would let the accent fill run
                // to its own edge; one more `small_spacing` puts the button
                // on the same content column as the channel row, the status
                // lines and the retry row above/below it.
                .mx(px(theme.metrics.small_spacing))
                .rounded(px(4.0))
                .bg(theme.colors.accent.rgba())
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_primary.rgba())
                .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
                .on_click(cx.listener(MainView::download_update))
                .child(update_icon(theme.colors.text_primary.rgba(), 18.0))
                .child("Обновить"),
        ),
        UpdateStatus::Downloading { progress } => {
            let label = match progress {
                Some(progress) => format!("Загрузка… {}%", (progress * 100.0).round() as u32),
                None => "Загрузка…".to_string(),
            };
            section.child(status_line(
                theme,
                &label,
                theme.colors.text_secondary.rgba(),
            ))
        }
        UpdateStatus::Installing => section.child(status_line(
            theme,
            "Установка…",
            theme.colors.text_secondary.rgba(),
        )),
        UpdateStatus::Checking => section.child(status_line(
            theme,
            "Проверка обновлений…",
            theme.colors.text_muted.rgba(),
        )),
        UpdateStatus::UpToDate => section.child(status_line(
            theme,
            "Обновлений нет",
            theme.colors.text_muted.rgba(),
        )),
        UpdateStatus::Failed(reason) => section.child(
            div()
                .id("menu-update-retry")
                .px(px(theme.metrics.small_spacing))
                .py(px(4.0))
                .rounded(px(4.0))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(cx.listener(MainView::retry_update_check))
                .child(format!("Не удалось проверить: {reason}")),
        ),
        UpdateStatus::Unsupported => section.child(status_line(
            theme,
            "Для этого устройства нет установщика",
            theme.colors.text_muted.rgba(),
        )),
        UpdateStatus::Idle => section,
    };

    section
}

fn status_line(theme: &Theme, label: &str, color: Rgba) -> Div {
    div()
        .px(px(theme.metrics.small_spacing))
        .py(px(4.0))
        .text_size(px(theme.metrics.small_font_size))
        .text_color(color)
        .child(label.to_string())
}

fn update_channel_row(theme: &Theme, current: UpdateChannel, cx: &mut Context<MainView>) -> Div {
    let mut row = div()
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .h(px(40.0))
        .px(px(theme.metrics.small_spacing))
        .child(
            div()
                .flex_1()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Обновления"),
        );

    for (channel, label) in [
        (UpdateChannel::Stable, "Release"),
        (UpdateChannel::Dev, "Dev"),
    ] {
        let selected = current == channel;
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
        row = row.child(
            div()
                .id(match channel {
                    UpdateChannel::Stable => "update-channel-stable",
                    UpdateChannel::Dev => "update-channel-dev",
                })
                .px(px(theme.metrics.small_spacing + 2.0))
                .py(px(5.0))
                .rounded(px(4.0))
                .bg(bg)
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                    view.set_update_channel(channel, cx);
                }))
                .child(label),
        );
    }

    row
}

/// Hand-drawn download arrow above a tray.
fn update_icon(color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let center = left + width * 0.5;
            let thickness = px((size * 0.11).max(1.5));

            let mut arrow = PathBuilder::stroke(thickness);
            arrow.move_to(point(px(center), px(top + height * 0.12)));
            arrow.line_to(point(px(center), px(top + height * 0.64)));
            arrow.move_to(point(px(center), px(top + height * 0.64)));
            arrow.line_to(point(px(center - width * 0.22), px(top + height * 0.40)));
            arrow.move_to(point(px(center), px(top + height * 0.64)));
            arrow.line_to(point(px(center + width * 0.22), px(top + height * 0.40)));
            arrow.move_to(point(px(left + width * 0.14), px(top + height * 0.62)));
            arrow.line_to(point(px(left + width * 0.14), px(top + height * 0.88)));
            arrow.line_to(point(px(left + width * 0.86), px(top + height * 0.88)));
            arrow.line_to(point(px(left + width * 0.86), px(top + height * 0.62)));
            if let Ok(path) = arrow.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
}
