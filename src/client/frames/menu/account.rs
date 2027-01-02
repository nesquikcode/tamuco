//! Account card at the top of the settings drawer.
//!
//! Shows the avatar (or its initial fallback), the nickname and the handle,
//! plus the small back button that closes the drawer.

use gpui::{Context, Div, FontWeight, div, prelude::*, px};

use crate::client::avatar;
use crate::client::config::ClientConfig;
use crate::client::frames::chatlist;
use crate::client::frames::main::MainView;
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{IconButton, KitStyle};

pub(super) fn card(
    config: &ClientConfig,
    kit: KitStyle,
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
        .gap(px(kit.spacing))
        .px(px(kit.spacing))
        .py(px(kit.spacing + 2.0))
        .pr(px(kit.spacing + 36.0))
        .border_b_1()
        .border_color(kit.divider)
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(54.0))
                .flex_shrink_0()
                .rounded_full()
                .overflow_hidden()
                .bg(kit.input)
                .text_size(px(kit.title_font_size))
                .text_color(kit.text_primary)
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
                        .text_size(px(kit.title_font_size))
                        .font_weight(FontWeight::BOLD)
                        .text_color(kit.text_primary)
                        .child(nickname),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_secondary)
                        .opacity(0.55)
                        .child(handle),
                ),
        )
        .child(
            div()
                .absolute()
                .top(px(kit.small_spacing))
                .right(px(kit.small_spacing))
                .child(
                    IconButton::with_kit("menu-back", kit)
                        .size(30.0)
                        .child(icon(Icon::Back, kit.text_secondary, 18.0))
                        .on_click(cx.listener(MainView::close_menu)),
                ),
        )
}
