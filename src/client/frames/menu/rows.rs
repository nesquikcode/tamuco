//! Shortcut rows of the settings drawer.
//!
//! Section header, the settings entries and the vector icons they carry from
//! the shared [`icons`](crate::client::widgets::icons) set.

use gpui::{Context, Div, div, prelude::*, px};

use crate::client::frames::main::MainView;
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{KitStyle, ListRow};

pub(super) fn options(kit: KitStyle, cx: &mut Context<MainView>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(kit.small_spacing))
        .child(
            div()
                .px(px(kit.small_spacing))
                .py(px(6.0))
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
                .child("Settings"),
        )
        .child(
            option_row("menu-profile", "Profile settings", Icon::Profile, kit)
                .on_click(cx.listener(MainView::menu_open_profile)),
        )
        .child(
            option_row("menu-servers", "Server settings", Icon::Server, kit)
                .on_click(cx.listener(MainView::menu_open_servers)),
        )
        .child(
            option_row(
                "menu-appearance",
                "Theme & appearance",
                Icon::Appearance,
                kit,
            )
            .on_click(cx.listener(MainView::menu_open_appearance)),
        )
        .child(
            option_row("menu-memory", "Memory", Icon::Memory, kit)
                .on_click(cx.listener(MainView::menu_open_memory)),
        )
        .child(
            option_row("menu-plugins", "Плагины", Icon::Plugins, kit)
                .on_click(cx.listener(MainView::menu_open_plugins)),
        )
}

fn option_row(id: &'static str, label: &'static str, glyph: Icon, kit: KitStyle) -> ListRow {
    ListRow::with_kit(id, kit, label).leading(icon(glyph, kit.text_secondary, 20.0))
}
