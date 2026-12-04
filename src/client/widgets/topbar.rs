use gpui::{Context, FontWeight, IntoElement, WindowControlArea, div, prelude::*, px};

use crate::client::frames::main::MainView;
use crate::client::platform::toggle_maximize;
use crate::client::theme::Theme;
#[cfg(feature = "desktop")]
use crate::client::widgets::button::top_bar_button;
use crate::client::widgets::button::{WindowIcon, top_bar_icon_button};

/// Hand-drawn top bar: a drag region on the left, window controls on the
/// right. Compact mode is one of the window control buttons (desktop only).
pub fn render(theme: &Theme, maximized: bool, cx: &mut Context<MainView>) -> impl IntoElement {
    let title = theme.colors.text_primary.rgba();

    div()
        .flex()
        .items_center()
        .h(px(theme.metrics.top_bar_height))
        .bg(theme.colors.top_bar.rgba())
        .child(
            div()
                .id("title-area")
                .window_control_area(WindowControlArea::Drag)
                .flex()
                .flex_1()
                .items_center()
                .h_full()
                .px(px(theme.metrics.spacing))
                .child(
                    div()
                        .text_size(px(theme.metrics.title_font_size))
                        .font_weight(FontWeight::BOLD)
                        .text_color(title)
                        .child("Tamuco"),
                ),
        )
        .child(
            div()
                .flex()
                .items_center()
                .pr(px(theme.metrics.small_spacing))
                .child(compact_control(theme, cx))
                .child(
                    top_bar_icon_button(
                        "window-minimize",
                        WindowIcon::Minimize,
                        theme,
                        false,
                        38.0,
                    )
                    .on_click(|_, window, _| window.minimize_window()),
                )
                .child(
                    top_bar_icon_button(
                        "window-maximize",
                        if maximized {
                            WindowIcon::Restore
                        } else {
                            WindowIcon::Maximize
                        },
                        theme,
                        false,
                        38.0,
                    )
                    .on_click(|_, window, _| toggle_maximize(window)),
                )
                .child(
                    top_bar_icon_button("window-close", WindowIcon::Close, theme, true, 38.0)
                        .on_click(|_, window, _| window.remove_window()),
                ),
        )
}

/// The compact toggle button; it only exists on desktop builds.
#[cfg(feature = "desktop")]
fn compact_control(theme: &Theme, cx: &mut Context<MainView>) -> impl IntoElement {
    top_bar_button("compact", "Compact", theme, 96.0)
        .on_click(cx.listener(MainView::toggle_compact))
}

/// Placeholder used by mobile builds, where there is no compact window.
#[cfg(not(feature = "desktop"))]
fn compact_control(_theme: &Theme, _cx: &mut Context<MainView>) -> impl IntoElement {
    div()
}
