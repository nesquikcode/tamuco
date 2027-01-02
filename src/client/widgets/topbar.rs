use gpui::{Context, FontWeight, IntoElement, WindowControlArea, div, prelude::*, px};

use crate::client::frames::main::MainView;
#[cfg(not(target_os = "android"))]
use crate::client::platform::toggle_maximize;
use crate::client::theme::Theme;
#[cfg(all(feature = "desktop", not(target_os = "android")))]
use crate::client::widgets::button::top_bar_button;
#[cfg(not(target_os = "android"))]
use crate::client::widgets::button::top_bar_icon_button;
// `Icon` is used on every target: the window-control buttons are desktop-only,
// but the menu button next to the title is part of the common bar.
use crate::client::widgets::icons::{Icon, icon};

/// Hand-drawn top bar: a drag region on the left, window controls on the
/// right. Compact mode is one of the window control buttons (desktop only).
/// On mobile and in the Android build the window controls are not compiled:
/// the layout switches to the desktop shell in landscape and on tablets, but
/// there is no OS window to manage there either.
pub fn render(
    theme: &Theme,
    maximized: bool,
    mobile: bool,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let title = theme.colors.text_primary.rgba();

    #[cfg(target_os = "android")]
    let _ = (maximized, mobile);

    let bar = div()
        .flex()
        .items_center()
        .h(px(theme.metrics.top_bar_height))
        .bg(theme.colors.top_bar.rgba())
        .child(
            div()
                .flex()
                .flex_1()
                .items_center()
                .h_full()
                .min_w(px(0.0))
                .child(
                    div()
                        .id("title-area")
                        .window_control_area(WindowControlArea::Drag)
                        .flex()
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
                .child(menu_button(theme, cx))
                .child(
                    div()
                        .window_control_area(WindowControlArea::Drag)
                        .flex_1()
                        .h_full(),
                ),
        );

    #[cfg(not(target_os = "android"))]
    let bar = if !mobile {
        bar.child(
            div()
                .flex()
                .items_center()
                .pr(px(theme.metrics.small_spacing))
                .child(compact_control(theme, cx))
                .child(
                    top_bar_icon_button("window-minimize", Icon::Minimize, theme, false, 38.0)
                        .on_click(|_, window, _| window.minimize_window()),
                )
                .child(
                    top_bar_icon_button(
                        "window-maximize",
                        if maximized {
                            Icon::Restore
                        } else {
                            Icon::Maximize
                        },
                        theme,
                        false,
                        38.0,
                    )
                    .on_click(|_, window, _| toggle_maximize(window)),
                )
                .child(
                    top_bar_icon_button("window-close", Icon::Close, theme, true, 38.0)
                        .on_click(|_, window, _| window.remove_window()),
                ),
        )
    } else {
        bar
    };

    bar
}

/// Menu button directly to the right of the title.
fn menu_button(theme: &Theme, cx: &mut Context<MainView>) -> impl IntoElement {
    div()
        .id("menu-toggle")
        .flex()
        .items_center()
        .justify_center()
        .w(px(32.0))
        .h_full()
        .flex_shrink_0()
        .rounded(px(theme.control_radius()))
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .on_click(cx.listener(MainView::toggle_menu))
        .child(icon(Icon::Menu, theme.colors.text_secondary.rgba(), 18.0))
}

/// The compact toggle button; it only exists on desktop builds.
#[cfg(all(feature = "desktop", not(target_os = "android")))]
fn compact_control(theme: &Theme, cx: &mut Context<MainView>) -> impl IntoElement {
    top_bar_button("compact", "Compact", theme, 96.0)
        .on_click(cx.listener(MainView::toggle_compact))
}

/// Placeholder used by mobile builds, where there is no compact window.
#[cfg(all(not(feature = "desktop"), not(target_os = "android")))]
fn compact_control(_theme: &Theme, _cx: &mut Context<MainView>) -> impl IntoElement {
    div()
}
