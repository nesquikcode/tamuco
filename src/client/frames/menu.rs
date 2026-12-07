//! Left-side settings drawer.
//!
//! Opened by the three-bar button next to the "Tamuco" title. The drawer
//! carries the account card and the settings shortcuts; picking an entry
//! closes the drawer and opens the matching dialog.

use gpui::{
    Context, Div, FontWeight, IntoElement, PathBuilder, Rgba, Stateful, canvas, div, point,
    prelude::*, px,
};

use crate::client::avatar;
use crate::client::config::{ClientConfig, UpdateChannel};
use crate::client::frames::chatlist;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::theme::Theme;
use crate::client::update::{self, UpdateStatus};

pub fn render(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    server_index: Option<usize>,
    progress: f32,
    debug_overlay_open: bool,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    #[cfg(not(feature = "debug-overlay"))]
    let _ = debug_overlay_open;
    let progress = progress.clamp(0.0, 1.0);
    let panel_width = (layout.width * 0.84)
        .clamp(260.0, 360.0)
        .min((layout.width - 24.0).max(0.0))
        .max(200.0);
    let offset = (1.0 - progress) * panel_width;

    let (nickname, handle, avatar_path) = chatlist::account_identity(config, server_index);
    let initial = nickname
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    let has_avatar = avatar_path.is_some();

    let card = div()
        .relative()
        .flex()
        .items_center()
        .gap(px(theme.metrics.spacing))
        .px(px(theme.metrics.spacing))
        .py(px(theme.metrics.spacing + 2.0))
        .pr(px(theme.metrics.spacing + 36.0))
        .border_b_1()
        .border_color(theme.colors.divider.rgba())
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(54.0))
                .flex_shrink_0()
                .rounded_full()
                .overflow_hidden()
                .bg(theme.colors.input.rgba())
                .text_size(px(theme.metrics.title_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .when_some(avatar_path, |this, path| this.child(avatar::element(&path)))
                .when(!has_avatar, |this| this.child(initial)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(2.0))
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme.metrics.title_font_size))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme.colors.text_primary.rgba())
                        .child(nickname),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_secondary.rgba())
                        .opacity(0.55)
                        .child(handle),
                ),
        )
        .child(
            div()
                .id("menu-back")
                .absolute()
                .top(px(theme.metrics.small_spacing))
                .right(px(theme.metrics.small_spacing))
                .flex()
                .items_center()
                .justify_center()
                .size(px(30.0))
                .rounded(px(4.0))
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(cx.listener(MainView::close_menu))
                .child(back_icon(theme.colors.text_secondary.rgba(), 18.0)),
        );

    let options = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(theme.metrics.small_spacing))
        .child(
            div()
                .px(px(theme.metrics.small_spacing))
                .py(px(6.0))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Settings"),
        )
        .child(
            option_row("menu-profile", "Profile settings", MenuIcon::Profile, theme)
                .on_click(cx.listener(MainView::menu_open_profile)),
        )
        .child(
            option_row("menu-servers", "Server settings", MenuIcon::Server, theme)
                .on_click(cx.listener(MainView::menu_open_servers)),
        )
        .child(
            option_row(
                "menu-appearance",
                "Theme & appearance",
                MenuIcon::Appearance,
                theme,
            )
            .on_click(cx.listener(MainView::menu_open_appearance)),
        )
        .child(
            option_row("menu-memory", "Memory", MenuIcon::Memory, theme)
                .on_click(cx.listener(MainView::menu_open_memory)),
        );

    let panel = div()
        .id("settings-drawer")
        .absolute()
        .top(px(0.0))
        .left(px(-offset))
        .w(px(panel_width))
        .h_full()
        .flex()
        .flex_col()
        .bg(theme.colors.chat_list.rgba())
        .occlude()
        // `border_r_1()` would be a second quad over the whole panel for a
        // 1 px line (see chatlist.rs); the line is drawn as its own child.
        .child(
            div()
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .w(px(1.0))
                .h_full()
                .bg(theme.colors.divider.rgba()),
        )
        .child(card)
        .child(options)
        // Update channel and installer live at the bottom of the options list;
        // the dev Debug section, when compiled in, stays below them.
        .child(div().flex_1())
        .child(updates_section(theme, cx));

    #[cfg(feature = "debug-overlay")]
    let panel = panel.child(crate::client::debug_overlay::drawer_section(
        theme,
        debug_overlay_open,
        cx,
    ));

    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .overflow_hidden()
        .occlude()
        .child(
            // The panel is opaque and covers `panel_width - offset` pixels from
            // the left, so dimming the rest of the screen is enough: a
            // full-size scrim spent a whole screen of blended pixels to darken
            // the area the panel then painted over.
            div()
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .h_full()
                .left(px(panel_width - offset))
                .bg(Rgba {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.45 * progress,
                })
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(MainView::menu_backdrop),
                ),
        )
        .child(panel)
}

/// Bottom section of the drawer: release channel and, when one exists, the
/// installer button. A tap on the error line retries the check.
fn updates_section(theme: &Theme, cx: &mut Context<MainView>) -> Div {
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

#[derive(Clone, Copy)]
enum MenuIcon {
    Profile,
    Server,
    Appearance,
    Memory,
}

fn option_row(
    id: &'static str,
    label: &'static str,
    icon: MenuIcon,
    theme: &Theme,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(theme.metrics.spacing))
        .h(px(44.0))
        .px(px(theme.metrics.small_spacing + 2.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .text_size(px(theme.metrics.font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .hover(|style| {
            style
                .bg(theme.colors.hover.rgba())
                .text_color(theme.colors.text_primary.rgba())
        })
        .child(menu_icon(icon, theme.colors.text_secondary.rgba(), 20.0))
        .child(label)
}

fn menu_icon(icon: MenuIcon, color: Rgba, size: f32) -> Div {
    match icon {
        MenuIcon::Profile => div()
            .flex_shrink_0()
            .relative()
            .size(px(size))
            .child(
                div()
                    .absolute()
                    .top(px(size * 0.12))
                    .left(px(size * 0.32))
                    .size(px(size * 0.36))
                    .rounded_full()
                    .bg(color),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(size * 0.10))
                    .left(px(size * 0.16))
                    .w(px(size * 0.68))
                    .h(px(size * 0.36))
                    .rounded_full()
                    .bg(color),
            ),
        MenuIcon::Server => div()
            .flex_shrink_0()
            .relative()
            .size(px(size))
            .child(
                div()
                    .absolute()
                    .top(px(size * 0.10))
                    .left(px(size * 0.14))
                    .w(px(size * 0.72))
                    .h(px(size * 0.32))
                    .rounded(px(size * 0.10))
                    .border_1()
                    .border_color(color),
            )
            .child(
                div()
                    .absolute()
                    .top(px(size * 0.58))
                    .left(px(size * 0.14))
                    .w(px(size * 0.72))
                    .h(px(size * 0.32))
                    .rounded(px(size * 0.10))
                    .border_1()
                    .border_color(color),
            ),
        // A gear: ring with four teeth and a hollow center.
        MenuIcon::Appearance => {
            let ring = size * 0.58;
            let ring_offset = (size - ring) / 2.0;
            let tooth = size * 0.12;
            let tooth_offset = (size - tooth) / 2.0;
            let long = size * 0.34;
            let long_offset = (size - long) / 2.0;
            div()
                .flex_shrink_0()
                .relative()
                .size(px(size))
                .child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(tooth_offset))
                        .w(px(tooth))
                        .h(px(long))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .bottom(px(0.0))
                        .left(px(tooth_offset))
                        .w(px(tooth))
                        .h(px(long))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(tooth_offset))
                        .w(px(long))
                        .h(px(tooth))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(0.0))
                        .top(px(tooth_offset))
                        .w(px(long))
                        .h(px(tooth))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(ring_offset))
                        .left(px(ring_offset))
                        .size(px(ring))
                        .rounded_full()
                        .border_1()
                        .border_color(color),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(long_offset))
                        .left(px(long_offset))
                        .size(px(long))
                        .rounded_full()
                        .bg(color),
                )
        }
        // A memory chip: square body with pins on both sides.
        MenuIcon::Memory => {
            let pin = size * 0.10;
            let body = size * 0.52;
            let body_offset = (size - body) / 2.0;
            let pin_offset = (size - pin) / 2.0;
            div()
                .flex_shrink_0()
                .relative()
                .size(px(size))
                .child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(pin_offset))
                        .w(px(pin))
                        .h(px(size * 0.16))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .bottom(px(0.0))
                        .left(px(pin_offset))
                        .w(px(pin))
                        .h(px(size * 0.16))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .left(px(0.0))
                        .top(px(pin_offset))
                        .h(px(pin))
                        .w(px(size * 0.16))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(0.0))
                        .top(px(pin_offset))
                        .h(px(pin))
                        .w(px(size * 0.16))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(body_offset))
                        .left(px(body_offset))
                        .size(px(body))
                        .rounded(px(size * 0.10))
                        .border_1()
                        .border_color(color),
                )
        }
    }
}

fn back_icon(color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let thickness = px((size * 0.12).max(1.5));

            let mut arrow = PathBuilder::stroke(thickness);
            arrow.move_to(point(px(left + width * 0.64), px(top + height * 0.50)));
            arrow.line_to(point(px(left + width * 0.34), px(top + height * 0.50)));
            arrow.move_to(point(px(left + width * 0.34), px(top + height * 0.50)));
            arrow.line_to(point(px(left + width * 0.50), px(top + height * 0.32)));
            arrow.move_to(point(px(left + width * 0.34), px(top + height * 0.50)));
            arrow.line_to(point(px(left + width * 0.50), px(top + height * 0.68)));
            if let Ok(path) = arrow.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
}
