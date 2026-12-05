//! Settings pages reachable from the right-side drawer.
//!
//! Appearance is informational for now: the theme and UI scale are loaded
//! from the config at start-up. The memory page is a placeholder for the
//! planned conversation-memory controls, but keeping the entry here means the
//! drawer navigation does not have to change when that lands.

use gpui::{Context, Div, IntoElement, Rgba, SharedString, Stateful, div, prelude::*, px};

use crate::client::config::{ClientConfig, WindowBackground};
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::theme::Theme;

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
    appear: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    let panel_width =
        (460.0_f32.min((layout.width - 32.0).max(280.0)) * (0.92 + 0.08 * appear)).max(220.0);
    let backdrop = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5 * appear,
    };

    let body = match page {
        SettingsPage::Appearance => appearance_body(config, theme),
        SettingsPage::Memory => memory_body(theme),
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
        .bg(backdrop)
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(MainView::dismiss_text_input),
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

fn appearance_body(config: &ClientConfig, theme: &Theme) -> Div {
    let background = match config.appearance.background {
        WindowBackground::Opaque => "Opaque",
        WindowBackground::Transparent => "Transparent",
        WindowBackground::Blurred => "Blurred",
    };

    div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(info_row("Theme", &config.appearance.theme, theme))
        .child(info_row(
            "UI scale",
            &format!("{:.2}x", config.appearance.ui_scale),
            theme,
        ))
        .child(info_row("Window background", background, theme))
        .child(info_row(
            "Themes folder",
            &config.appearance.themes_dir.display().to_string(),
            theme,
        ))
        .child(
            div()
                .pt(px(theme.metrics.small_spacing))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Edit the client config to change the theme or scale, then restart."),
        )
}

fn memory_body(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(
            div()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Conversation memory controls will live here."),
        )
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Nothing is stored or sent to a model yet."),
        )
}

fn info_row(label: &'static str, value: &str, theme: &Theme) -> Div {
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
