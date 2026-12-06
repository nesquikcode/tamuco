//! Settings pages reachable from the left-side drawer.
//!
//! Appearance edits the current theme's hex colors in place. Every valid edit
//! is applied to the live theme immediately and written back to the theme JSON,
//! so there is no separate save step. The window background type is desktop
//! only; Android hides it entirely.

use std::path::PathBuf;

use gpui::{Context, Div, IntoElement, Rgba, SharedString, Stateful, div, prelude::*, px};

#[cfg(feature = "desktop")]
use crate::client::config::WindowBackground;
use crate::client::config::{ClientConfig, save_json_atomic};
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::theme::{HexColor, Theme, parse_hex_color};
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::TextField;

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

/// Editable snapshot of the theme file. Metrics stay unscaled so saving never
/// folds the UI scale into the JSON; the preview is scaled when applied.
pub struct ThemeEditDraft {
    base: Theme,
    /// File the active theme was loaded from. Saves go here even when the
    /// internal theme name does not match the config's theme stem.
    path: PathBuf,
    rows: Vec<ColorRow>,
    /// Last values written to disk; avoids rewriting the file when only the
    /// caret moved.
    saved: Vec<String>,
    pub focused: Option<usize>,
    cursor: TextCursor,
    pub error: Option<String>,
}

struct ColorRow {
    key: &'static str,
    value: String,
}

impl ThemeEditDraft {
    pub fn new(base: Theme, path: PathBuf) -> Self {
        let rows: Vec<ColorRow> = base
            .colors
            .entries()
            .iter()
            .map(|(key, color)| ColorRow {
                key,
                value: normalize_hex(&color.0).unwrap_or_else(|| color.0.clone()),
            })
            .collect();

        let saved = rows.iter().map(|row| row.value.clone()).collect();
        Self {
            base,
            path,
            rows,
            saved,
            focused: None,
            cursor: TextCursor::default(),
            error: None,
        }
    }

    fn row(&self, index: usize) -> Option<(&'static str, &str)> {
        self.rows
            .get(index)
            .map(|row| (row.key, row.value.as_str()))
    }

    fn cursor(&self) -> TextCursor {
        self.cursor
    }

    pub fn field_mut(&mut self, index: usize) -> Option<(&mut String, &mut TextCursor)> {
        let row = self.rows.get_mut(index)?;
        Some((&mut row.value, &mut self.cursor))
    }

    /// File receiving the edits. Shown in the settings page and used on save.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Theme with every valid row applied. The error names the first invalid
    /// row; invalid rows keep their previous value.
    pub fn preview(&self) -> (Theme, Option<String>) {
        let mut theme = self.base.clone();
        let mut error = None;

        for (index, row) in self.rows.iter().enumerate() {
            match normalize_hex(&row.value) {
                Some(value) => {
                    if let Some(slot) = theme.colors.color_mut(index) {
                        *slot = HexColor::new(value);
                    }
                }
                None => {
                    if error.is_none() {
                        error = Some(format!(
                            "{}: use #RGB, #RRGGBB or #RRGGBBAA",
                            field_label(row.key)
                        ));
                    }
                }
            }
        }

        (theme, error)
    }

    pub fn persist(&mut self, theme: &Theme) -> Result<(), String> {
        let current: Vec<&str> = self.rows.iter().map(|row| row.value.trim()).collect();
        let unchanged = current.len() == self.saved.len()
            && current
                .iter()
                .zip(self.saved.iter())
                .all(|(value, saved)| *value == saved.trim());
        if unchanged {
            return Ok(());
        }

        save_json_atomic(&self.path, theme)
            .map_err(|err| format!("failed to save theme: {err}"))?;
        self.saved = self
            .rows
            .iter()
            .map(|row| row.value.trim().to_string())
            .collect();
        Ok(())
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

fn appearance_body(
    config: &ClientConfig,
    theme: &Theme,
    edit: Option<&ThemeEditDraft>,
    cx: &mut Context<MainView>,
) -> Div {
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(info_row("Theme", &config.appearance.theme, theme))
        .child(info_row(
            "UI scale",
            &format!("{:.2}x", config.appearance.ui_scale),
            theme,
        ))
        .child(info_row(
            "Themes folder",
            &config.appearance.themes_dir.display().to_string(),
            theme,
        ));

    #[cfg(feature = "desktop")]
    {
        body = body.child(window_background_section(config, theme, cx));
    }

    if let Some(edit) = edit {
        body = body
            .child(info_row(
                "Theme file",
                &edit.path().display().to_string(),
                theme,
            ))
            .child(
                div()
                    .pt(px(theme.metrics.small_spacing))
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_secondary.rgba())
                    .child("Colors"),
            )
            .child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_muted.rgba())
                    .child("Tap a value and type #RRGGBBAA. The last two digits are opacity."),
            );

        if let Some(error) = edit.error.as_deref() {
            body = body.child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.danger.rgba())
                    .child(error.to_string()),
            );
        }

        for index in 0..edit.rows.len() {
            let focused = edit.focused == Some(index);
            let (label, value) = edit.row(index).unwrap_or(("", ""));
            let swatch = parse_hex_color(value).unwrap_or(theme.colors.text_muted.rgba());

            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme.metrics.small_spacing))
                    .child(
                        div()
                            .w(px(120.0))
                            .flex_shrink_0()
                            .truncate()
                            .text_size(px(theme.metrics.small_font_size))
                            .text_color(theme.colors.text_secondary.rgba())
                            .child(field_label(label)),
                    )
                    .child(
                        div()
                            .size(px(18.0))
                            .flex_shrink_0()
                            .rounded(px(3.0))
                            .border_1()
                            .border_color(theme.colors.divider.rgba())
                            .bg(swatch),
                    )
                    .child(
                        TextField::new(
                            format!("theme-color-{index}"),
                            theme,
                            value.to_string(),
                            "#RRGGBBAA",
                        )
                        .focused(focused)
                        .editing(edit.cursor())
                        .height(30.0)
                        .font_size(theme.metrics.small_font_size)
                        .padding(theme.metrics.small_spacing)
                        .grow()
                        .on_activate(field_activate(cx, EditTarget::ThemeColor(index)))
                        .on_drag(field_drag(cx, EditTarget::ThemeColor(index)))
                        .on_context(field_context(cx, EditTarget::ThemeColor(index))),
                    ),
            );
        }
    }

    body
}

#[cfg(feature = "desktop")]
fn window_background_section(
    config: &ClientConfig,
    theme: &Theme,
    cx: &mut Context<MainView>,
) -> Div {
    let mut row = div()
        .flex()
        .flex_wrap()
        .gap(px(theme.metrics.small_spacing));

    for (index, background) in [
        WindowBackground::Opaque,
        WindowBackground::Transparent,
        WindowBackground::Blurred,
    ]
    .into_iter()
    .enumerate()
    {
        let selected = config.appearance.background == background;
        let bg = if selected {
            theme.colors.accent.rgba()
        } else {
            theme.colors.input.rgba()
        };
        let hover = if selected {
            theme.colors.accent_hover.rgba()
        } else {
            theme.colors.hover.rgba()
        };

        row = row.child(
            div()
                .id(("window-background", index))
                .px(px(theme.metrics.spacing))
                .py(px(5.0))
                .rounded(px(4.0))
                .bg(bg)
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
                    view.set_window_background(background, window, cx);
                }))
                .child(background_label(background)),
        );
    }

    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .pt(px(theme.metrics.small_spacing))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Window background"),
        )
        .child(row)
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Set a color's last hex digits below ff to let the window show through."),
        )
}

#[cfg(feature = "desktop")]
fn background_label(background: WindowBackground) -> &'static str {
    match background {
        WindowBackground::Opaque => "Opaque",
        WindowBackground::Transparent => "Transparent",
        WindowBackground::Blurred => "Blurred",
    }
}

fn memory_body(
    config: &ClientConfig,
    theme: &Theme,
    error: Option<&str>,
    cx: &mut Context<MainView>,
) -> Div {
    const PRESETS: [u32; 7] = [0, 1, 5, 10, 25, 50, 100];
    let current = config.memory.auto_download_max_mb;

    let mut presets = div()
        .flex()
        .flex_wrap()
        .gap(px(theme.metrics.small_spacing));

    for mb in PRESETS {
        let selected = current == mb;
        let bg = if selected {
            theme.colors.accent.rgba()
        } else {
            theme.colors.input.rgba()
        };
        let hover = if selected {
            theme.colors.accent_hover.rgba()
        } else {
            theme.colors.hover.rgba()
        };
        presets = presets.child(
            div()
                .id(("auto-download-preset", mb as usize))
                .px(px(theme.metrics.spacing))
                .py(px(5.0))
                .rounded(px(4.0))
                .bg(bg)
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
                    view.set_auto_download_max_mb(mb, window, cx);
                }))
                .child(if mb == 0 {
                    "Off".to_string()
                } else {
                    format!("{mb} MB")
                }),
        );
    }

    let body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Automatic downloads"),
        )
        .child(presets)
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(
                    "Attachments up to this size download in the background. \
                     Off downloads nothing until you tap it.",
                ),
        );

    match error {
        Some(error) => body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .child(error.to_string()),
        ),
        None => body,
    }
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

/// Expands any accepted form to `#RRGGBBAA`, so the editor always shows the
/// opacity digits even when the theme file stores plain RGB.
fn normalize_hex(value: &str) -> Option<String> {
    let color = parse_hex_color(value)?;
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(format!(
        "#{:02x}{:02x}{:02x}{:02x}",
        channel(color.r),
        channel(color.g),
        channel(color.b),
        channel(color.a)
    ))
}

fn field_label(key: &'static str) -> String {
    key.split('_')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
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

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(base: Theme) -> ThemeEditDraft {
        ThemeEditDraft::new(base, PathBuf::from("themes/default.json"))
    }

    #[test]
    fn valid_hex_is_applied_to_the_preview() {
        let base = Theme::default();
        let mut draft = draft(base.clone());
        draft.rows[3].value = "#123456".to_string();

        let (theme, error) = draft.preview();

        assert!(error.is_none());
        assert_eq!(theme.colors.chat_list.0, "#123456ff");
        assert_eq!(base.colors.chat_list.0, "#2b2d31");
    }

    #[test]
    fn invalid_hex_keeps_the_previous_color() {
        let base = Theme::default();
        let mut draft = draft(base.clone());
        draft.rows[3].value = "not-a-color".to_string();

        let (theme, error) = draft.preview();

        assert!(error.is_some());
        assert_eq!(theme.colors.chat_list.0, base.colors.chat_list.0);
    }

    #[test]
    fn persist_writes_to_the_loaded_theme_file() {
        let dir = std::env::temp_dir().join(format!(
            "tamuco-theme-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp theme dir");
        let path = dir.join("default.json");

        let mut edit = ThemeEditDraft::new(Theme::default(), path.clone());
        edit.rows[3].value = "#123456".to_string();
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        edit.persist(&theme).expect("save theme");

        let raw = std::fs::read_to_string(&path).expect("read saved theme");
        let saved: Theme = serde_json::from_str(&raw).expect("parse saved theme");
        assert_eq!(saved.colors.chat_list.0, "#123456ff");

        std::fs::remove_dir_all(&dir).ok();
    }
}
