//! Reusable UI buttons.

use gpui::{Div, SharedString, Stateful, div, prelude::*, px};

use crate::client::theme::Theme;
use crate::client::widgets::icons::{Icon, icon};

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
        .rounded(px(theme.control_radius()))
        .text_size(px(theme.metrics.small_font_size))
        .text_color(text)
        .hover(|style| style.bg(hover).text_color(text_hover))
        .child(label)
}

/// A top-bar window control drawn with the shared vector icon set (minimize,
/// maximize, restore, close). Every control gets the same `width`; the icon
/// inside is a square sized to 45% of the top-bar height, centered, so the
/// window controls match the rest of the chrome.
pub fn top_bar_icon_button(
    id: &'static str,
    glyph: Icon,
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
        .rounded(px(theme.control_radius()))
        .hover(|style| {
            if danger {
                style.bg(danger_hover)
            } else {
                style.bg(hover)
            }
        })
        .child(icon(glyph, icon_color, theme.metrics.top_bar_height * 0.45))
}
