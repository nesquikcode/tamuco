use gpui::{Context, FontWeight, IntoElement, WindowControlArea, div, prelude::*, px};

use crate::client::frames::main::MainView;
#[cfg(not(target_os = "android"))]
use crate::client::platform::toggle_maximize;
use crate::client::theme::Theme;
#[cfg(all(feature = "desktop", not(target_os = "android")))]
use crate::client::widgets::button::top_bar_button;
#[cfg(not(target_os = "android"))]
use crate::client::widgets::button::{WindowIcon, top_bar_icon_button};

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
    } else {
        bar
    };

    bar
}

/// Three-bar settings button directly to the right of the title.
fn menu_button(theme: &Theme, cx: &mut Context<MainView>) -> impl IntoElement {
    let color = theme.colors.text_secondary.rgba();
    let size: f32 = 18.0;
    let thickness = (size * 0.12).max(2.0);
    let width = size * 0.82;
    let left = (size - width) / 2.0;
    let bar = |top: f32| {
        div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .h(px(thickness))
            .rounded(px(thickness / 2.0))
            .bg(color)
    };

    div()
        .id("menu-toggle")
        .flex()
        .items_center()
        .justify_center()
        .w(px(32.0))
        .h_full()
        .flex_shrink_0()
        .rounded(px(4.0))
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .on_click(cx.listener(MainView::toggle_menu))
        .child(
            div()
                .relative()
                .size(px(size))
                .child(bar(size * 0.20))
                .child(bar(size * 0.44))
                .child(bar(size * 0.68)),
        )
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
