//! Theme editing draft: hex color rows, preview/persist and field helpers.

use std::cell::RefCell;
use std::path::PathBuf;

use gpui::{Rgba, SharedString};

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
    /// Parsed swatch colors, built once and refreshed only when the row text
    /// changes, so painting the editor never re-parses the visible rows.
    swatches: RefCell<Vec<SwatchCache>>,
    /// Last values written to disk; avoids rewriting the file when only the
    /// caret moved.
    saved: Vec<String>,
    pub focused: Option<usize>,
    cursor: TextCursor,
    pub error: Option<String>,
}

pub(super) struct ColorRow {
    /// Row header shown left of the swatch, derived once from the color key.
    pub(super) label: SharedString,
    /// Stable element id of the row's text field.
    pub(super) field_id: SharedString,
    pub(super) value: String,
}

/// Last text a row's swatch color was parsed from and the result.
struct SwatchCache {
    source: String,
    color: Option<Rgba>,
}

impl ThemeEditDraft {
    pub fn new(base: Theme, path: PathBuf) -> Self {
        let rows: Vec<ColorRow> = base
            .colors
            .entries()
            .iter()
            .enumerate()
            .map(|(index, (key, color))| ColorRow {
                label: SharedString::from(field_label(key)),
                field_id: SharedString::from(format!("theme-color-{index}")),
                value: normalize_hex(color.as_str()).unwrap_or_else(|| color.as_str().to_string()),
            })
            .collect();
        let swatches: Vec<SwatchCache> = rows
            .iter()
            .map(|row| SwatchCache {
                source: row.value.clone(),
                color: parse_hex_color(&row.value),
            })
            .collect();

        let saved = rows.iter().map(|row| row.value.clone()).collect();
        Self {
            base,
            path,
            rows,
            swatches: RefCell::new(swatches),
            saved,
            focused: None,
            cursor: TextCursor::default(),
            error: None,
        }
    }

    /// Parsed swatch color of row `index`, reparsed only when its text changed
    /// since the last frame painted the row.
    pub(super) fn swatch(&self, index: usize) -> Option<Rgba> {
        let row = self.rows.get(index)?;
        let mut swatches = self.swatches.borrow_mut();
        let cached = swatches.get_mut(index)?;
        if cached.source != row.value {
            cached.source.clear();
            cached.source.push_str(&row.value);
            cached.color = parse_hex_color(&row.value);
        }
        cached.color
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
                            row.label.as_str()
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

    fn channels(color: Rgba) -> [f32; 4] {
        [color.r, color.g, color.b, color.a]
    }

    #[test]
    fn valid_hex_is_applied_to_the_preview() {
        let base = Theme::default();
        let mut draft = draft(base.clone());
        draft.rows[3].value = "#123456".to_string();

        let (theme, error) = draft.preview();

        assert!(error.is_none());
        assert_eq!(theme.colors.chat_list.as_str(), "#123456ff");
        assert_eq!(base.colors.chat_list.as_str(), "#2b2d31");
    }

    #[test]
    fn invalid_hex_keeps_the_previous_color() {
        let base = Theme::default();
        let mut draft = draft(base.clone());
        draft.rows[3].value = "not-a-color".to_string();

        let (theme, error) = draft.preview();

        assert!(error.is_some());
        assert_eq!(
            theme.colors.chat_list.as_str(),
            base.colors.chat_list.as_str()
        );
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
        assert_eq!(saved.colors.chat_list.as_str(), "#123456ff");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn swatch_cache_follows_the_row_text() {
        let base = Theme::default();
        let mut edit = draft(base.clone());

        // Every row starts with a swatch parsed from the value shown in it.
        for index in 0..edit.rows.len() {
            let expected = parse_hex_color(&edit.rows[index].value);
            let swatch = edit.swatch(index);
            assert_eq!(
                swatch.map(channels),
                expected.map(channels),
                "row {index} started with the wrong swatch"
            );
            assert!(swatch.is_some(), "row {index} should be a valid color");
        }
        assert!(edit.swatch(edit.rows.len()).is_none());

        // A new valid text replaces the cached swatch.
        let before = edit.swatch(0).expect("initial swatch");
        edit.rows[0].value = "#00ff0080".to_string();
        let updated = edit.swatch(0).expect("updated swatch");
        assert!((updated.g - 1.0).abs() < 1e-6);
        assert_eq!(updated.r, 0.0);
        assert_eq!(updated.b, 0.0);
        assert!((updated.a - 128.0 / 255.0).abs() < 1e-6);
        assert_ne!(channels(updated), channels(before));
        // Repeating the call with unchanged text keeps the same answer.
        assert_eq!(
            edit.swatch(0).map(channels),
            Some(channels(updated)),
            "swatch changed without a text change"
        );

        // Invalid text clears the swatch until the row parses again.
        edit.rows[0].value = "oops".to_string();
        assert!(edit.swatch(0).is_none());
        assert!(edit.swatch(0).is_none());
        edit.rows[0].value = "#fff".to_string();
        assert_eq!(
            edit.swatch(0).map(channels),
            parse_hex_color("#fff").map(channels)
        );

        // An invalid change must not leak into the rows that did not change.
        assert_eq!(
            edit.swatch(1).map(channels),
            parse_hex_color(&edit.rows[1].value).map(channels)
        );
    }

    #[test]
    fn color_rows_keep_labels_and_stable_field_ids() {
        let base = Theme::default();
        let mut edit = draft(base.clone());

        let labels: Vec<String> = edit
            .rows
            .iter()
            .map(|row| row.label.as_str().to_string())
            .collect();
        let field_ids: Vec<String> = edit
            .rows
            .iter()
            .map(|row| row.field_id.as_str().to_string())
            .collect();

        let entries = base.colors.entries();
        assert_eq!(labels.len(), entries.len());
        for (index, (key, _)) in entries.iter().enumerate() {
            assert_eq!(labels[index], field_label(key));
            assert_eq!(
                field_ids[index],
                format!("theme-color-{index}"),
                "row {index} has an unstable field id"
            );
        }
        assert_eq!(labels[0], "Window Background");
        assert_eq!(labels[3], "Chat List");

        // Every field id is distinct so GPUI keeps one state per row.
        let mut unique = field_ids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), field_ids.len());

        // Editing a row's text changes neither its label nor its field id.
        edit.rows[2].value = "#123456".to_string();
        edit.rows[2].value.push_str("78");
        assert_eq!(edit.rows[2].label.as_str(), labels[2]);
        assert_eq!(edit.rows[2].field_id.as_str(), field_ids[2]);

        let (_, error) = edit.preview();
        assert!(error.is_none(), "valid edit reported: {error:?}");

        // An invalid row names its label in the error and keeps the row id.
        // (`bad` itself is a valid three-digit hex shorthand, so use a value
        // that cannot parse.)
        edit.rows[2].value = "#zzz".to_string();
        let (theme, error) = edit.preview();
        let error = error.expect("invalid hex must report an error");
        assert!(error.starts_with("Rail: "), "error was {error:?}");
        assert_eq!(edit.rows[2].label.as_str(), labels[2]);
        assert_eq!(edit.rows[2].field_id.as_str(), field_ids[2]);
        assert_eq!(theme.colors.rail.as_str(), base.colors.rail.as_str());
    }
}
