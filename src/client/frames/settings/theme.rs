//! Theme editing draft: hex color rows, preview/persist and field helpers.

use std::path::PathBuf;

use crate::client::config::save_json_atomic;
use crate::client::theme::{HexColor, Theme, parse_hex_color};
use crate::client::widgets::text_edit::TextCursor;

/// Editable snapshot of the theme file. Metrics stay unscaled so saving never
/// folds the UI scale into the JSON; the preview is scaled when applied.
pub struct ThemeEditDraft {
    base: Theme,
    /// File the active theme was loaded from. Saves go here even when the
    /// internal theme name does not match the config's theme stem.
    path: PathBuf,
    pub(super) rows: Vec<ColorRow>,
    /// Last values written to disk; avoids rewriting the file when only the
    /// caret moved.
    saved: Vec<String>,
    pub focused: Option<usize>,
    cursor: TextCursor,
    pub error: Option<String>,
}

pub(super) struct ColorRow {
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

    pub(super) fn row(&self, index: usize) -> Option<(&'static str, &str)> {
        self.rows
            .get(index)
            .map(|row| (row.key, row.value.as_str()))
    }

    pub(super) fn cursor(&self) -> TextCursor {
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

pub(super) fn field_label(key: &'static str) -> String {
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
