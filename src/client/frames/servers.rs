//! Server settings dialog.
//!
//! The old desktop rail and mobile dropdown were removed from the shell; the
//! same actions now live here: pick the active server, edit it, or add one.

use gpui::{App, ClickEvent, Context, IntoElement, Window, div, prelude::*, px};

use crate::client::config::{ClientConfig, ServerConfig};
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::state::ServerStatus;
use crate::client::theme::Theme;
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{
    Badge, BadgeTone, Button, ButtonSize, ButtonVariant, IconButton, KitStyle, ListRow, Modal,
};

/// Full-window dimming overlay with the server list.
pub fn settings_overlay(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    statuses: &[ServerStatus],
    selected: Option<usize>,
    appear: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in.
    let panel_width = (420.0_f32.min((layout.width - 32.0).max(280.0))).max(220.0);
    let kit = KitStyle::from_theme(theme);

    let mut list = div().flex().flex_col().gap(px(2.0));

    if config.servers.is_empty() {
        list = list.child(
            div()
                .px(px(kit.small_spacing + 2.0))
                .py(px(6.0))
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
                .child("No servers yet"),
        );
    }

    for (index, server) in config.servers.iter().enumerate() {
        let status = statuses
            .get(index)
            .copied()
            .unwrap_or(ServerStatus::Offline);
        list = list.child(server_row(
            index,
            server,
            status,
            selected == Some(index),
            kit,
            cx,
        ));
    }

    list = list.child(
        Button::from_kit_variant(
            "server-settings-add",
            kit,
            "Add server",
            ButtonVariant::Ghost,
        )
        .size(ButtonSize::Sm)
        .leading(icon(Icon::Plus, kit.accent, 14.0))
        .on_click(cx.listener(MainView::open_server_dialog)),
    );

    Modal::with_kit(
        "server-settings-overlay",
        "server-settings-close",
        kit,
        panel_width,
        appear,
    )
    .title("Servers")
    .on_backdrop(cx.listener(MainView::dismiss_text_input))
    .child(
        div()
            .id("server-settings-list")
            .max_h(px((layout.height * 0.55).max(180.0)))
            .overflow_y_scroll()
            .child(list),
    )
    .footer(
        Button::from_kit_variant("server-settings-done", kit, "Done", ButtonVariant::Primary)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(MainView::close_server_settings)),
    )
}

fn server_row(
    index: usize,
    server: &ServerConfig,
    status: ServerStatus,
    selected: bool,
    kit: KitStyle,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let dot = match status {
        ServerStatus::Online => kit.success,
        ServerStatus::Connecting => kit.warning,
        ServerStatus::Error => kit.danger,
        ServerStatus::Offline => kit.text_muted,
    };
    let view = cx.entity();
    let edit_view = cx.entity();
    let transfer_view = cx.entity();

    let mut trailing = div().flex().items_center().gap(px(kit.small_spacing / 2.0));
    if selected {
        trailing = trailing.child(Badge::with_kit(kit, "active").tone(BadgeTone::Accent));
    }
    trailing = trailing
        .child(
            IconButton::with_kit(("server-settings-transfer", index), kit)
                .size(26.0)
                .child(icon(Icon::Qr, kit.text_muted, 14.0))
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    let _ = transfer_view.update(cx, |view, cx| {
                        view.open_account_transfer(index, window, cx);
                    });
                }),
        )
        .child(
            IconButton::with_kit(("server-settings-edit", index), kit)
                .size(26.0)
                .child(icon(Icon::Pencil, kit.text_muted, 14.0))
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    let _ = edit_view.update(cx, |view, cx| {
                        view.open_server_edit(index, window, cx);
                    });
                }),
        );

    ListRow::with_kit(("server-settings-row", index), kit, server.name.clone())
        .subtitle(server.address())
        .leading(div().size(px(8.0)).rounded_full().bg(dot))
        .trailing(trailing)
        .selected(selected)
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| view.select_server(index, cx));
        })
}
