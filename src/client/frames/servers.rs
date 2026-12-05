use gpui::{
    App, ClickEvent, Context, IntoElement, PathBuilder, Rgba, Window, canvas, div, point,
    prelude::*, px,
};

use crate::client::config::{ClientConfig, ServerConfig};
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::state::ServerStatus;
use crate::client::theme::Theme;

/// Desktop server rail: online first, offline dimmed at the bottom.
pub fn render_rail(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    statuses: &[ServerStatus],
    selected: Option<usize>,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let mut entries: Vec<(usize, &ServerConfig, ServerStatus)> = config
        .servers
        .iter()
        .enumerate()
        .map(|(index, server)| {
            let status = statuses
                .get(index)
                .copied()
                .unwrap_or(ServerStatus::Offline);
            (index, server, status)
        })
        .collect();

    entries.sort_by(|a, b| {
        a.2.sort_rank()
            .cmp(&b.2.sort_rank())
            .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut rail = div()
        .flex()
        .flex_col()
        .items_center()
        .flex_shrink_0()
        .w(px(layout.server_rail_width))
        .h_full()
        .py(px(theme.metrics.spacing))
        .gap(px(theme.metrics.small_spacing))
        .bg(theme.colors.rail.rgba())
        .border_r_1()
        .border_color(theme.colors.divider.rgba());

    for (index, server, status) in entries {
        rail = rail.child(server_badge(
            index,
            server,
            status,
            selected == Some(index),
            theme,
            cx,
        ));
    }

    rail = rail.child(
        div()
            .id("add-server")
            .flex()
            .items_center()
            .justify_center()
            .size(px(theme.metrics.avatar_size))
            .rounded_full()
            .border_1()
            .border_color(theme.colors.divider.rgba())
            .text_color(theme.colors.text_muted.rgba())
            .hover(|style| style.bg(theme.colors.hover.rgba()))
            .on_click(cx.listener(MainView::open_server_dialog))
            .child("+"),
    );

    rail
}

/// A readable, distinct badge label. Hostnames use their first letter; numeric
/// hosts (IPs, IPv6) would all show the same digit, so they show the port.
fn badge_label(server: &ServerConfig) -> String {
    let host = server.host.trim();
    match host.chars().find(|ch| ch.is_alphabetic()) {
        Some(ch) => ch.to_uppercase().collect(),
        None => server.port.to_string(),
    }
}

/// Mobile server picker shown under the "Chats" header.
pub fn render_mobile_menu(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    statuses: &[ServerStatus],
    selected: Option<usize>,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let width = (layout.width - theme.metrics.spacing * 2.0).clamp(180.0, 340.0);

    let mut menu = div()
        .id("mobile-server-dropdown")
        .absolute()
        .top(px(theme.metrics.top_bar_height
            + theme.metrics.chat_header_height
            + 4.0))
        .right(px(theme.metrics.spacing))
        .w(px(width))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .p(px(4.0))
        .rounded(px(theme.metrics.corner_radius))
        .bg(theme.colors.chat_list.rgba())
        .border_1()
        .border_color(theme.colors.divider.rgba())
        .occlude();

    if config.servers.is_empty() {
        menu = menu.child(
            div()
                .px(px(theme.metrics.small_spacing + 2.0))
                .py(px(6.0))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("No servers yet"),
        );
    }

    for (index, server) in config.servers.iter().enumerate() {
        let status = statuses
            .get(index)
            .copied()
            .unwrap_or(ServerStatus::Offline);
        menu = menu.child(server_menu_row(
            index,
            server,
            status,
            selected == Some(index),
            theme,
            cx,
        ));
    }

    if !config.servers.is_empty() {
        menu = menu.child(
            div()
                .id("mobile-add-server")
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .px(px(theme.metrics.small_spacing + 2.0))
                .py(px(6.0))
                .rounded(px(4.0))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(cx.listener(MainView::open_server_dialog))
                .child("+")
                .child("Add server"),
        );
    }

    menu
}

fn server_menu_row(
    index: usize,
    server: &ServerConfig,
    status: ServerStatus,
    selected: bool,
    theme: &Theme,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let dot = match status {
        ServerStatus::Online => theme.colors.success.rgba(),
        ServerStatus::Connecting => theme.colors.warning.rgba(),
        ServerStatus::Error => theme.colors.danger.rgba(),
        ServerStatus::Offline => theme.colors.text_muted.rgba(),
    };
    let background = if selected {
        theme.colors.selected.rgba()
    } else {
        theme.colors.chat_list.rgba()
    };
    let hover = theme.colors.hover.rgba();
    let view = cx.entity();
    let edit_view = cx.entity();

    div()
        .id(("mobile-server-row", index))
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .px(px(theme.metrics.small_spacing + 2.0))
        .py(px(6.0))
        .rounded(px(4.0))
        .bg(background)
        .hover(move |style| style.bg(hover))
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| view.select_server(index, cx));
        })
        .child(div().size(px(8.0)).rounded_full().bg(dot))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme.metrics.font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(server.name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child(server.address()),
                ),
        )
        .when(selected, |this| {
            this.child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.accent.rgba())
                    .child("active"),
            )
        })
        .child(
            div()
                .id(("mobile-server-edit", index))
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.0))
                .rounded(px(4.0))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .hover(move |style| style.bg(theme.colors.hover.rgba()))
                .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    let _ = edit_view.update(cx, |view, cx| {
                        view.open_server_edit(index, window, cx);
                    });
                })
                .child(pencil_icon(theme.colors.text_muted.rgba(), 14.0)),
        )
}

fn server_badge(
    index: usize,
    server: &ServerConfig,
    status: ServerStatus,
    selected: bool,
    theme: &Theme,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let label = badge_label(server);
    let online = status.is_online();

    let background = if selected {
        theme.colors.accent.rgba()
    } else {
        theme.colors.selected.rgba()
    };
    let border = if selected {
        theme.colors.accent.rgba()
    } else if online {
        theme.colors.success.rgba()
    } else {
        theme.colors.divider.rgba()
    };
    let text = if selected {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_secondary.rgba()
    };
    let hover_background = if selected {
        theme.colors.accent_hover.rgba()
    } else {
        theme.colors.hover.rgba()
    };
    let hover_border = theme.colors.accent.rgba();
    let text_size = if label.len() > 2 {
        theme.metrics.small_font_size
    } else {
        theme.metrics.font_size
    };
    let opacity = if selected { 1.0 } else { status.opacity() };
    let dot = match status {
        ServerStatus::Online => theme.colors.success.rgba(),
        ServerStatus::Connecting => theme.colors.warning.rgba(),
        ServerStatus::Error => theme.colors.danger.rgba(),
        ServerStatus::Offline => theme.colors.text_muted.rgba(),
    };
    let dot_border = theme.colors.rail.rgba();
    let view = cx.entity();

    div()
        .id(("server-badge", index))
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .size(px(theme.metrics.avatar_size))
        .rounded_full()
        .border_1()
        .border_color(border)
        .bg(background)
        .text_color(text)
        .text_size(px(text_size))
        .opacity(opacity)
        .hover(move |style| {
            style
                .bg(hover_background)
                .border_color(hover_border)
                .opacity(1.0)
        })
        .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| view.select_server(index, cx));
        })
        .child(label)
        .child(
            div()
                .absolute()
                .bottom(px(0.0))
                .right(px(0.0))
                .size(px(10.0))
                .rounded_full()
                .bg(dot)
                .border_2()
                .border_color(dot_border),
        )
}

/// Hand-drawn pencil for the mobile server edit action. Android's system font
/// does not include the Unicode pencil glyph, which rendered as tofu.
fn pencil_icon(color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let thickness = px((size * 0.16).max(1.4));

            let mut pencil = PathBuilder::stroke(thickness);
            pencil.move_to(point(px(left + width * 0.20), px(top + height * 0.80)));
            pencil.line_to(point(px(left + width * 0.76), px(top + height * 0.24)));
            if let Ok(path) = pencil.build() {
                window.paint_path(path, color);
            }

            let mut underline = PathBuilder::stroke(thickness);
            underline.move_to(point(px(left + width * 0.22), px(top + height * 0.90)));
            underline.line_to(point(px(left + width * 0.78), px(top + height * 0.90)));
            if let Ok(path) = underline.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(size))
}
