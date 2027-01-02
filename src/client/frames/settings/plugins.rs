//! Plugins page: the native modules this build loaded and the declarative
//! blocks they contribute.
//!
//! The section is read-only besides the plugin's own buttons: loading is
//! controlled by `plugins.enabled` in the config file, which this page never
//! rewrites.

use std::path::Path;

use gpui::{Context, Div, div, prelude::*, px};

use crate::client::config::PluginsConfig;
use crate::client::frames::main::MainView;
use crate::client::plugins::{PluginHost, SettingsRow};
use crate::client::theme::Theme;
use crate::client::widgets::kit::{Button, ButtonSize, ButtonVariant, KitStyle};
use crate::protocol::plugin::PluginManifest;

/// Standalone Plugins page: the same blocks the appearance page used to show,
/// now reachable from its own drawer entry.
pub(super) fn plugins_body(
    plugins: &PluginsConfig,
    host: &PluginHost,
    config_path: &Path,
    theme: &Theme,
    cx: &mut Context<MainView>,
) -> Div {
    let kit = KitStyle::from_theme(theme);
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(note(
            "Плагины загружаются при запуске клиента. Включение и каталог задаются в файле конфигурации."
                .to_string(),
            kit,
        ))
        .child(plugins_section(plugins, host, config_path, kit, cx))
}

/// One block per loaded plugin plus whatever settings sections the plugin
/// declares.
pub(super) fn plugins_section(
    plugins: &PluginsConfig,
    host: &PluginHost,
    config_path: &Path,
    kit: KitStyle,
    cx: &mut Context<MainView>,
) -> Div {
    let mut section = div().flex().flex_col().gap(px(2.0));

    if !plugins.enabled {
        return section.child(note(disabled_hint(config_path), kit));
    }
    if host.is_empty() {
        return section.child(note(empty_hint(&plugins.directory), kit));
    }

    for manifest in host.manifests() {
        section = section.child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .pt(px(kit.small_spacing))
                .child(
                    div()
                        .text_size(px(kit.font_size))
                        .text_color(kit.text_primary)
                        .child(manifest.name.clone()),
                )
                .child(note(plugin_caption(manifest), kit)),
        );
    }

    for (section_index, block) in host.settings_sections().into_iter().enumerate() {
        let mut rows = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .pt(px(kit.small_spacing))
            .child(
                div()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_secondary)
                    .child(block.title),
            );

        for (row_index, row) in block.rows.into_iter().enumerate() {
            rows = match row {
                SettingsRow::Text(text) => rows.child(note(text, kit)),
                SettingsRow::Button { label, command } => rows.child(
                    Button::from_kit_variant(
                        ("plugin-command", section_index * 1000 + row_index),
                        kit,
                        label,
                        ButtonVariant::Primary,
                    )
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(
                        move |view, _: &gpui::ClickEvent, window, cx| {
                            view.apply_plugin_command(command.clone(), window, cx);
                            cx.notify();
                        },
                    )),
                ),
            };
        }

        section = section.child(rows);
    }

    section
}

/// Muted explanatory line inside the section.
fn note(text: String, kit: KitStyle) -> Div {
    div()
        .text_size(px(kit.small_font_size))
        .text_color(kit.text_muted)
        .child(text)
}

/// `#id · API version` line under a plugin name.
fn plugin_caption(manifest: &PluginManifest) -> String {
    format!("#{} · API {}", manifest.id, manifest.api)
}

/// Shown while native plugins are disabled in the config file.
fn disabled_hint(config_path: &Path) -> String {
    format!(
        "Нативные плагины выключены. Включите \"plugins.enabled\" в {} и перезапустите клиент.",
        config_path.display()
    )
}

/// Shown when loading is enabled but the directory yielded no usable module.
fn empty_hint(directory: &Path) -> String {
    format!("Плагины не найдены в {}.", directory.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_show_the_plugin_id_and_api_version() {
        let mut manifest = PluginManifest::new(7, "demo");
        manifest.api = 3;

        assert_eq!(plugin_caption(&manifest), "#7 · API 3");
    }

    #[test]
    fn disabled_hint_names_the_config_switch_and_file() {
        let hint = disabled_hint(Path::new("conf/tamuco-client.json"));

        assert!(hint.contains("выключены"));
        assert!(hint.contains("plugins.enabled"));
        assert!(hint.contains("tamuco-client.json"));
    }
}
