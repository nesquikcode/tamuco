//! Settings overlay shell: page selection, panel layout and shared row/button
//! helpers.

use gpui::{Context, Div, IntoElement, Rgba, SharedString, Stateful, div, prelude::*, px};

use crate::client::config::ClientConfig;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::plugins::PluginHost;
use crate::client::theme::Theme;

use super::appearance::appearance_body;
use super::memory::{CacheView, memory_body};
use super::plugins::plugins_body;
use super::theme::ThemeEditDraft;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPage {
    Appearance,
    Memory,
    Plugins,
}

impl SettingsPage {
    pub fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Theme & appearance",
            Self::Memory => "Memory",
            Self::Plugins => "Плагины",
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
    cache: CacheView<'_>,
    plugins: &PluginHost,
    appear: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in.
    let panel_width = (560.0_f32.min((layout.width - 32.0).max(280.0))).max(220.0);
    let backdrop = Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5 * appear,
    };

    let body = match page {
        SettingsPage::Appearance => appearance_body(config, theme, edit, cx),
        SettingsPage::Memory => memory_body(config, theme, error, cache, cx),
        SettingsPage::Plugins => {
            plugins_body(&config.plugins, plugins, config.config_path(), theme, cx)
        }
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
            // Dim the whole backdrop. The panel is opaque and is painted above
            // this child, so clipping the scrim to the panel strip left the
            // margins and the area above/below a content-sized panel bright;
            // one full-window blend while a modal is open is exact.
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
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
