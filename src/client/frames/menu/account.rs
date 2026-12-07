//! Account card at the top of the settings drawer.
//!
//! Shows the avatar (or its initial fallback), the nickname and the handle,
//! plus the small back button that closes the drawer.

use gpui::{
    Context, Div, FontWeight, IntoElement, PathBuilder, Rgba, canvas, div, point, prelude::*, px,
};

use crate::client::avatar;
use crate::client::config::ClientConfig;
use crate::client::frames::chatlist;
use crate::client::frames::main::MainView;
use crate::client::theme::Theme;

pub(super) fn card(
    config: &ClientConfig,
    theme: &Theme,
    server_index: Option<usize>,
    cx: &mut Context<MainView>,
) -> Div {
    let (nickname, handle, avatar_path) = chatlist::account_identity(config, server_index);
    let initial = nickname
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    let has_avatar = avatar_path.is_some();

    div()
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
        )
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
