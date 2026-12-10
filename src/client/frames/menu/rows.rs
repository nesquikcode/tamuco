//! Shortcut rows of the settings drawer.
//!
//! Section header, the settings entries and the hand-drawn menu glyphs they
//! carry.

use gpui::{Context, Div, Rgba, Stateful, div, prelude::*, px};

use crate::client::frames::main::MainView;
use crate::client::theme::Theme;

pub(super) fn options(theme: &Theme, cx: &mut Context<MainView>) -> Div {
    div()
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
        )
        .child(
            option_row("menu-plugins", "Плагины", MenuIcon::Plugins, theme)
                .on_click(cx.listener(MainView::menu_open_plugins)),
        )
}

#[derive(Clone, Copy)]
enum MenuIcon {
    Profile,
    Server,
    Appearance,
    Memory,
    Plugins,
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
        // A plug: body with two prongs above and a short cord below.
        MenuIcon::Plugins => {
            let body_w = size * 0.56;
            let body_h = size * 0.48;
            let body_x = (size - body_w) / 2.0;
            let body_y = size * 0.30;
            let prong = size * 0.09;
            div()
                .flex_shrink_0()
                .relative()
                .size(px(size))
                .child(
                    div()
                        .absolute()
                        .top(px(size * 0.10))
                        .left(px(body_x + body_w * 0.18))
                        .w(px(prong))
                        .h(px(size * 0.24))
                        .rounded(px(prong / 2.0))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(size * 0.10))
                        .left(px(body_x + body_w * 0.64))
                        .w(px(prong))
                        .h(px(size * 0.24))
                        .rounded(px(prong / 2.0))
                        .bg(color),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(body_y))
                        .left(px(body_x))
                        .w(px(body_w))
                        .h(px(body_h))
                        .rounded(px(size * 0.12))
                        .border_1()
                        .border_color(color),
                )
                .child(
                    div()
                        .absolute()
                        .bottom(px(size * 0.04))
                        .left(px(size * 0.46))
                        .w(px(size * 0.08))
                        .h(px(size * 0.18))
                        .bg(color),
                )
        }
    }
}
