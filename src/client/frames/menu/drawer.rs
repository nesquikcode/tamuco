//! Outer drawer shell: the sliding panel, the tap-to-close scrim, and the
//! order of the sections inside the panel.

use gpui::{Context, IntoElement, div, prelude::*, px};

use crate::client::config::ClientConfig;
use crate::client::frames::main::{MainView, drawer_width};
use crate::client::layout::Layout;
use crate::client::theme::{Theme, fade};
use crate::client::widgets::kit::KitStyle;

use super::account::card;
use super::rows::options;
use super::updates::updates_section;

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
    let panel_width = drawer_width(layout.width);
    let offset = (1.0 - progress) * panel_width;
    let kit = KitStyle::from_theme(theme);

    let card = card(config, kit, server_index, cx);
    let options = options(kit, cx);

    let panel = div()
        .id("settings-drawer")
        .absolute()
        .top(px(0.0))
        .left(px(-offset))
        .w(px(panel_width))
        .h_full()
        .flex()
        .flex_col()
        .bg(kit.panel)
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
                .bg(kit.border),
        )
        .child(card)
        .child(options)
        // Update channel and installer live at the bottom of the options list;
        // the dev Debug section, when compiled in, stays below them.
        .child(div().flex_1())
        .child(updates_section(kit, cx));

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
                .bg(fade(kit.overlay, progress))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(MainView::menu_backdrop),
                ),
        )
        .child(panel)
}
