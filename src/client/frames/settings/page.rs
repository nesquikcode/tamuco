//! Settings overlay shell: page selection, panel layout and shared row/button
//! helpers.

use gpui::{Context, Div, IntoElement, Rgba, SharedString, Stateful, div, prelude::*, px};

use crate::client::config::ClientConfig;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::theme::Theme;

use super::appearance::appearance_body;
use super::memory::memory_body;
use super::theme::ThemeEditDraft;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    Appearance,
    Memory,
}

impl SettingsPage {
    pub fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Theme & appearance",
            Self::Memory => "Memory",
        }
    }
}

/// Full-window dimming overlay with the selected settings page.
pub fn overlay(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    page: SettingsPage,
    edit: Option<&ThemeEditDraft>,
    error: Option<&str>,
    appear: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    let panel_width =
        (560.0_f32.min((layout.width - 32.0).max(280.0)) * (0.92 + 0.08 * appear)).max(220.0);
    // The panel is opaque and horizontally centered, so dimming the strips it
    // does not cover is enough: a full-size scrim spent a whole screen of
    // blended pixels to darken the panel it then painted over (same fix as the
    // drawer, `menu/drawer.rs`). Inset by the corner radius so the scrim stays
    // under the rounded corners' antialiasing ramp.
    let inset = theme.metrics.corner_radius + 1.0;
    let scrim_left = (layout.width - panel_width) / 2.0 - inset;
    let backdrop = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5 * appear,
    };

    let body = match page {
        SettingsPage::Appearance => appearance_body(config, theme, edit, cx),
        SettingsPage::Memory => memory_body(config, theme, error, cx),
    };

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
            div()
                .text_size(px(theme.metrics.title_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(page.title()),
        )
        .child(body)
        .child(
            div().flex().items_center().justify_end().child(
                action_button("settings-close", "Close", theme, true)
                    .on_click(cx.listener(MainView::close_settings_page)),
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
                .id("settings-dialog-scroll")
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .py(px(theme.metrics.spacing))
                .child(panel.flex_shrink_0()),
        )
}

pub(super) fn info_row(label: &'static str, value: &str, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child(label),
        )
        .child(
            div()
                .truncate()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(value.to_string()),
        )
}

fn action_button(
    id: &'static str,
    label: impl Into<SharedString>,
    theme: &Theme,
    primary: bool,
) -> Stateful<Div> {
    let bg = if primary {
        theme.colors.accent.rgba()
    } else {
        theme.colors.input.rgba()
    };
    let hover = if primary {
        theme.colors.accent_hover.rgba()
    } else {
        theme.colors.hover.rgba()
    };

    div()
        .id(id)
        .px(px(theme.metrics.spacing + 2.0))
        .py(px(5.0))
        .rounded(px(4.0))
        .bg(bg)
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_primary.rgba())
        .hover(move |style| style.bg(hover))
        .child(label.into())
}
