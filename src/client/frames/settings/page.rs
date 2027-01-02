//! Settings overlay shell: page selection and the modal frame built from the
//! UI kit.

use gpui::{Context, IntoElement, div, prelude::*, px};

use crate::client::config::ClientConfig;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::plugins::PluginHost;
use crate::client::theme::Theme;
use crate::client::widgets::kit::{Button, ButtonVariant, KitStyle, Modal};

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

    // The theme editor keeps the layout metrics captured when the page
    // opened: dragging the density or font slider previews the live theme in
    // the rest of the app, but the settings modal (chrome and appearance
    // body) must not reflow under the finger. Colors and corner radius stay
    // live, so palette and radius edits still preview inside the editor.
    let live_kit = KitStyle::from_theme(theme);
    let kit = edit
        .map(|draft| draft.freeze_layout(live_kit))
        .unwrap_or(live_kit);
    // Inner content width of the modal panel: `Modal` pads the panel by
    // `kit.spacing + 4.0` and draws a 1 px border on each side. The appearance
    // grid derives its static tile widths from this.
    let content_width = (panel_width - 2.0 * (kit.spacing + 4.0) - 2.0).max(0.0);

    let body = match page {
        SettingsPage::Appearance => {
            appearance_body(config, theme, edit, content_width, cx).into_any_element()
        }
        SettingsPage::Memory => memory_body(config, theme, error, cache, cx).into_any_element(),
        SettingsPage::Plugins => {
            plugins_body(&config.plugins, plugins, config.config_path(), theme, cx)
                .into_any_element()
        }
    };

    Modal::with_kit(
        "settings-dialog-scroll",
        "settings-dialog-close",
        kit,
        panel_width,
        appear,
    )
    .title(page.title())
    .on_backdrop(cx.listener(MainView::dismiss_text_input))
    .child(div().flex().flex_col().gap(px(kit.spacing)).child(body))
    .footer(
        Button::from_kit_variant("settings-close", kit, "Закрыть", ButtonVariant::Primary)
            .on_click(cx.listener(MainView::close_settings_page)),
    )
}
