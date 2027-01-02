//! Bottom section of the settings drawer: release channel and installer.
//!
//! Shows the Stable/Dev toggle, then the updater status: the install button
//! when a release is available, progress text while downloading, and a retry
//! row when the check failed.

use gpui::{Context, Div, div, prelude::*, px};

use crate::client::config::UpdateChannel;
use crate::client::frames::main::MainView;
use crate::client::update::{self, UpdateStatus};
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{
    Button, ButtonSize, ButtonVariant, KitStyle, ProgressBar, SegmentedControl, SettingRow,
    change_handler,
};

/// A tap on the error line retries the check.
pub(super) fn updates_section(kit: KitStyle, cx: &mut Context<MainView>) -> Div {
    let status = update::status();
    let channel = update::channel();
    let mut section = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(kit.small_spacing))
        .border_t_1()
        .border_color(kit.divider)
        .child(update_channel_row(kit, channel, cx));

    section = match &status {
        UpdateStatus::Available(_) => section.child(
            Button::from_kit_variant("menu-update", kit, "Обновить", ButtonVariant::Primary)
                .size(ButtonSize::Md)
                .full_width()
                .leading(icon(Icon::Download, kit.on_accent, 18.0))
                .on_click(cx.listener(MainView::download_update)),
        ),
        UpdateStatus::Downloading { progress } => {
            let label = match progress {
                Some(progress) => format!("Загрузка… {}%", (progress * 100.0).round() as u32),
                None => "Загрузка…".to_string(),
            };
            let mut column = div()
                .flex()
                .flex_col()
                .gap(px(kit.small_spacing / 2.0))
                .px(px(kit.small_spacing))
                .py(px(4.0))
                .child(status_line(kit, &label, kit.text_secondary));
            if let Some(progress) = progress {
                column = column.child(ProgressBar::with_kit(kit, *progress));
            }
            section.child(column)
        }
        UpdateStatus::Installing => {
            section.child(status_line(kit, "Установка…", kit.text_secondary))
        }
        UpdateStatus::Checking => {
            section.child(status_line(kit, "Проверка обновлений…", kit.text_muted))
        }
        UpdateStatus::UpToDate => section.child(status_line(kit, "Обновлений нет", kit.text_muted)),
        UpdateStatus::Failed(reason) => section.child(
            div()
                .id("menu-update-retry")
                .flex()
                .items_center()
                .gap(px(kit.small_spacing))
                .px(px(kit.small_spacing))
                .py(px(4.0))
                .rounded(px(kit.control_radius))
                .cursor_pointer()
                .text_size(px(kit.small_font_size))
                .text_color(kit.danger)
                .hover(move |style| style.bg(kit.hover))
                .on_click(cx.listener(MainView::retry_update_check))
                .child(icon(Icon::Refresh, kit.danger, 14.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(format!("Не удалось проверить: {reason}")),
                ),
        ),
        UpdateStatus::Unsupported => section.child(status_line(
            kit,
            "Для этого устройства нет установщика",
            kit.text_muted,
        )),
        UpdateStatus::Idle => section,
    };

    section
}

fn status_line(kit: KitStyle, label: &str, color: gpui::Rgba) -> Div {
    div()
        .px(px(kit.small_spacing))
        .py(px(4.0))
        .text_size(px(kit.small_font_size))
        .text_color(color)
        .child(label.to_string())
}

fn update_channel_row(kit: KitStyle, current: UpdateChannel, cx: &mut Context<MainView>) -> Div {
    let control = SegmentedControl::with_kit("update-channel", kit, current)
        .option(UpdateChannel::Stable, "Release")
        .option(UpdateChannel::Dev, "Dev")
        .on_select(change_handler(
            cx,
            |view, channel: UpdateChannel, _window, cx| {
                view.set_update_channel(channel, cx);
            },
        ));

    div()
        .px(px(kit.small_spacing))
        .child(SettingRow::with_kit(kit, "Обновления").trailing(div().w(px(160.0)).child(control)))
}
