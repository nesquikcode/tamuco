//! Outer drawer shell: the sliding panel, the tap-to-close scrim, and the
//! order of the sections inside the panel.

use gpui::{Context, IntoElement, Rgba, div, prelude::*, px};

use crate::client::config::ClientConfig;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::theme::Theme;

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
    let panel_width = (layout.width * 0.84)
        .clamp(260.0, 360.0)
        .min((layout.width - 24.0).max(0.0))
        .max(200.0);
    let offset = (1.0 - progress) * panel_width;

    let card = card(config, theme, server_index, cx);
    let options = options(theme, cx);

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
