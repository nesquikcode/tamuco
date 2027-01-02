//! Settings overlay shell: page selection and the modal frame built from the
//! UI kit.

use gpui::{Context, IntoElement, div, prelude::*, px};

use crate::client::config::ClientConfig;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::plugins::PluginHost;
use crate::client::theme::Theme;
use crate::client::widgets::kit::{Button, ButtonVariant, Modal};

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
    /// Title shown in the modal header.
    pub fn title(self) -> &'static str {
        match self {
            Self::Appearance => "Оформление",
            Self::Memory => "Память",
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
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in (opacity + 14 px offset only).
    let panel_width = (560.0_f32.min((layout.width - 32.0).max(280.0))).max(220.0);

    let body = match page {
        SettingsPage::Appearance => appearance_body(config, theme, edit, cx).into_any_element(),
        SettingsPage::Memory => memory_body(config, theme, error, cache, cx).into_any_element(),
        SettingsPage::Plugins => {
            plugins_body(&config.plugins, plugins, config.config_path(), theme, cx)
                .into_any_element()
        }
    };

    Modal::new(
        "settings-dialog-scroll",
        "settings-dialog-close",
        theme,
        panel_width,
        appear,
    )
    .title(page.title())
    .on_backdrop(cx.listener(MainView::dismiss_text_input))
    .child(
        div()
            .flex()
            .flex_col()
            .gap(px(theme.metrics.spacing))
            .child(body),
    )
    .footer(
        Button::with_variant("settings-close", theme, "Закрыть", ButtonVariant::Primary)
            .on_click(cx.listener(MainView::close_settings_page)),
    )
}
