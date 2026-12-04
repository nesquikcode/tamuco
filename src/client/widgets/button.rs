//! Reusable UI buttons.

use gpui::{Div, Rgba, SharedString, Stateful, div, prelude::*, px};

use crate::client::theme::Theme;

/// Hand-drawn glyphs for the top-bar window controls. Each one is drawn into
/// its own square box so the visible icons share one size (40–50% of the
/// top-bar height) regardless of the font.
pub enum WindowIcon {
    Minimize,
    Maximize,
    /// Two overlapping squares, shown when the window is already maximized.
    Restore,
    Close,
}

/// Text button (used by the compact toggle).
pub fn top_bar_button(
    id: &'static str,
    label: impl Into<SharedString>,
    theme: &Theme,
    width: f32,
) -> Stateful<Div> {
    let label = label.into();
    let text = theme.colors.text_secondary.rgba();
    let text_hover = theme.colors.text_primary.rgba();
    let hover = theme.colors.hover.rgba();

    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .w(px(width))
        .h_full()
        .px(px(theme.metrics.small_spacing))
        .rounded(px(4.0))
        .text_size(px(theme.metrics.small_font_size))
        .text_color(text)
        .hover(|style| style.bg(hover).text_color(text_hover))
        .child(label)
}

/// A top-bar window control drawn as a square icon (minimize, maximize, close).
/// All three get the same `width`, and the icon inside is a square sized to
/// 45% of the top-bar height, centered.
pub fn top_bar_icon_button(
    id: &'static str,
    icon: WindowIcon,
    theme: &Theme,
    danger: bool,
    width: f32,
) -> Stateful<Div> {
    let icon_color = theme.colors.text_secondary.rgba();
    let hover = theme.colors.hover.rgba();
    let danger_hover = theme.colors.danger.rgba();

    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .w(px(width))
        .h_full()
        .px(px(theme.metrics.small_spacing))
        .rounded(px(4.0))
        .hover(|style| {
            if danger {
                style.bg(danger_hover)
            } else {
                style.bg(hover)
            }
        })
        .child(window_icon(icon, icon_color, theme.metrics.top_bar_height))
}

/// Draws one of the window-control glyphs. The outer box is a square sized to
/// 45% of the top-bar height, so all three controls match in size and are
/// centered inside their fixed-width buttons.
pub fn window_icon(icon: WindowIcon, color: Rgba, top_bar_height: f32) -> Div {
    let size = top_bar_height * 0.45;
    match icon {
        // Short horizontal bar at the bottom of the box (Windows style).
        WindowIcon::Minimize => div().relative().size(px(size)).child(
            div()
                .absolute()
                .bottom(px(size * 0.24))
                .left(px(size * 0.20))
                .w(px(size * 0.60))
                .h(px((size * 0.15).max(2.0)))
                .rounded(px(1.0))
                .bg(color),
        ),
        // Single square outline.
        WindowIcon::Maximize => div().relative().size(px(size)).child(
            div()
                .absolute()
                .top(px(size * 0.18))
                .left(px(size * 0.18))
                .w(px(size * 0.64))
                .h(px(size * 0.64))
                .border_1()
                .border_color(color)
                .rounded(px(1.0)),
        ),
        // Two overlapping squares: the restore glyph.
        WindowIcon::Restore => div()
            .relative()
            .size(px(size))
            .child(
                div()
                    .absolute()
                    .top(px(size * 0.36))
                    .left(px(size * 0.08))
                    .w(px(size * 0.54))
                    .h(px(size * 0.54))
                    .border_1()
                    .border_color(color)
                    .rounded(px(1.0)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(size * 0.10))
                    .left(px(size * 0.38))
                    .w(px(size * 0.54))
                    .h(px(size * 0.54))
                    .border_1()
                    .border_color(color)
                    .rounded(px(1.0)),
            ),
        WindowIcon::Close => div()
            .relative()
            .size(px(size))
            .flex()
            .items_center()
            .justify_center()
            .child(div().text_size(px(size * 1.1)).text_color(color).child("×")),
    }
}
