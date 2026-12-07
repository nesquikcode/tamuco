//! Server settings dialog.
//!
//! The old desktop rail and mobile dropdown were removed from the shell; the
//! same actions now live here: pick the active server, edit it, or add one.

use gpui::{
    App, ClickEvent, Context, Div, IntoElement, PathBuilder, Rgba, Stateful, Window, canvas, div,
    point, prelude::*, px,
};

use crate::client::config::{ClientConfig, ServerConfig};
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::state::ServerStatus;
use crate::client::theme::Theme;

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
    let panel_width =
        (420.0_f32.min((layout.width - 32.0).max(280.0)) * (0.92 + 0.08 * appear)).max(220.0);
    // The panel is opaque and horizontally centered, so dimming only the strips
    // outside it (plus the corner-radius inset) is enough (drawer pattern).
    let inset = theme.metrics.corner_radius + 1.0;
    let scrim_left = (layout.width - panel_width) / 2.0 - inset;
    let backdrop = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5 * appear,
    };

    let mut list = div().flex().flex_col().gap(px(2.0));

    if config.servers.is_empty() {
        list = list.child(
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
        list = list.child(server_row(
            index,
            server,
            status,
            selected == Some(index),
            theme,
            cx,
        ));
    }

    list = list.child(
        div()
            .id("server-settings-add")
            .flex()
            .items_center()
            .gap(px(theme.metrics.small_spacing))
            .px(px(theme.metrics.small_spacing + 2.0))
            .py(px(8.0))
            .rounded(px(4.0))
            .text_size(px(theme.metrics.small_font_size))
            .text_color(theme.colors.accent.rgba())
            .hover(|style| style.bg(theme.colors.hover.rgba()))
            .on_click(cx.listener(MainView::open_server_dialog))
            .child("+")
            .child("Add server"),
    );

    let panel = div()
        .w(px(panel_width))
        .opacity(appear)
        .mt(px((1.0 - appear) * 14.0))
        .flex()
        .flex_col()
        .gap(px(theme.metrics.spacing))
        .p(px(theme.metrics.spacing + 4.0))
        .rounded(px(theme.metrics.corner_radius))
        .bg(theme.colors.chat_list.rgba())
        .border_1()
        .border_color(theme.colors.divider.rgba())
        .child(
            div().flex().items_center().justify_between().child(
                div()
                    .text_size(px(theme.metrics.title_font_size))
                    .text_color(theme.colors.text_primary.rgba())
                    .child("Servers"),
            ),
        )
        .child(
            div()
                .id("server-settings-scroll")
                .max_h(px((layout.height * 0.55).max(180.0)))
                .overflow_y_scroll()
                .child(list),
        )
        .child(
            div().flex().items_center().justify_end().child(
                div()
                    .id("server-settings-done")
                    .px(px(theme.metrics.spacing + 2.0))
                    .py(px(5.0))
                    .rounded(px(4.0))
                    .bg(theme.colors.accent.rgba())
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_primary.rgba())
                    .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
                    .on_click(cx.listener(MainView::close_server_settings))
                    .child("Done"),
            ),
        );

    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(MainView::dismiss_text_input),
        )
        .child(
            // The panel is opaque and horizontally centered, so dimming only
            // the strips outside it (plus the corner-radius inset) is enough
            // (drawer pattern). The strip is an absolute child behind the
            // scroll container so the centered panel keeps its layout.
            div()
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .h_full()
                .left(px(scrim_left))
                .bg(backdrop),
        )
        .child(
            div()
                .id("server-settings-overlay")
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .py(px(theme.metrics.spacing))
                .child(panel.flex_shrink_0()),
        )
}

fn server_row(
    index: usize,
    server: &ServerConfig,
    status: ServerStatus,
    selected: bool,
    theme: &Theme,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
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
        .id(("server-settings-row", index))
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .px(px(theme.metrics.small_spacing + 2.0))
        .py(px(8.0))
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
                .id(("server-settings-edit", index))
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.0))
                .rounded(px(4.0))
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

/// Hand-drawn pencil for the server edit action. Android's system font does
/// not include the Unicode pencil glyph, which rendered as tofu.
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
