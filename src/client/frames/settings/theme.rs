//! Theme editing draft: presets, style/accent/metric/Glass-parameter actions,
//! grouped hex color rows, preview/persist and cached labels.
//!
//! The draft keeps the unscaled theme so saving never folds the UI scale into
//! the theme JSON; the preview is scaled when applied by the view. Every
//! action (preset, style, accent, metric slider, reset) mutates `base` and
//! resyncs the rows and cached labels, so painting the editor never formats a
//! number or parses a preset color per frame.

use std::cell::RefCell;
use std::ops::Range;
use std::path::PathBuf;

use gpui::{Rgba, SharedString};

use crate::client::config::save_json_atomic;
use crate::client::theme::{
    AccentChoice, COLOR_GROUPS, GLASS_OPACITY_MAX, GLASS_OPACITY_MIN, HexColor, Theme, ThemeColors,
    ThemePreset, ThemeStyle, color_label, parse_hex_color,
};
use crate::client::widgets::kit::KitStyle;
use crate::client::widgets::text_edit::TextCursor;

/// Largest corner radius the editor slider reaches (pixels, unscaled).
pub(super) const RADIUS_MAX: f32 = 24.0;
/// Spacing range the density slider maps to (pixels, unscaled).
const SPACING_MIN: f32 = 4.0;
const SPACING_MAX: f32 = 20.0;
/// Font size range the text slider maps to (pixels, unscaled).
const FONT_MIN: f32 = 12.0;
const FONT_MAX: f32 = 20.0;

/// Editable snapshot of the theme file.
pub struct ThemeEditDraft {
    base: Theme,
    /// File the active theme was loaded from. Saves go here even when the
    /// internal theme name does not match the config's theme stem.
    path: PathBuf,
    pub(super) rows: Vec<ColorRow>,
    /// Row index ranges per Russian group title, in `rows` order.
    pub(super) groups: Vec<ColorGroup>,
    /// Preset cards with precomputed labels and preview swatches.
    pub(super) presets: Vec<PresetView>,
    /// Accent chips with a swatch of the current theme's polarity.
    pub(super) accents: Vec<AccentView>,
    /// Parsed swatch colors, built once and refreshed only when the row text
    /// changes, so painting the editor never re-parses the visible rows.
    swatches: RefCell<Vec<SwatchCache>>,
    /// Serialized theme last written to disk (or loaded), with normalized
    /// rows. Any preview difference — colors, metrics or style — is saved.
    saved: String,
    pub focused: Option<usize>,
    cursor: TextCursor,
    pub error: Option<String>,
    /// Cached value labels of the metric sliders (never formatted per frame).
    pub(super) radius_label: SharedString,
    pub(super) density_label: SharedString,
    pub(super) font_label: SharedString,
    /// Cached value labels of the Glass sliders (whole percents).
    pub(super) glass_opacity_label: SharedString,
    pub(super) glass_matte_label: SharedString,
    /// `ui_scale` the preview is rendered with; slider labels show effective
    /// pixels (unscaled metric × scale) while the stored metric stays unscaled.
    scale: f32,
    /// Kit snapshot with the layout metrics captured when the draft opened,
    /// scaled like the live theme. The appearance page lays itself out with
    /// these frozen metrics while the rest of the app previews edited ones,
    /// so dragging a metric slider never reflows the editor above the finger.
    layout: KitStyle,
    /// Cached preset highlight: the preset whose colors equal the effective
    /// colors (base with valid rows applied). Refreshed on edits, never while
    /// painting.
    selected_preset: Option<ThemePreset>,
    /// Cached accent highlight, computed the same way.
    selected_accent: Option<AccentChoice>,
    /// Cached info-card strings (name, scale, themes folder, edited file) so
    /// painting the card never formats or allocates a string.
    pub(super) info_name: SharedString,
    pub(super) info_scale: SharedString,
    pub(super) info_dir: SharedString,
    pub(super) info_path: SharedString,
}

pub(super) struct ColorRow {
    /// Russian row header shown left of the swatch.
    pub(super) label: SharedString,
    /// Stable element id of the row's text field.
    pub(super) field_id: SharedString,
    pub(super) value: String,
}

/// One group of color rows (Russian title + index range into `rows`).
pub(super) struct ColorGroup {
    pub(super) title: SharedString,
    pub(super) range: Range<usize>,
}

/// Preset card data: stable id, Russian labels and preview swatches.
pub(super) struct PresetView {
    pub(super) preset: ThemePreset,
    pub(super) id: SharedString,
    pub(super) label: SharedString,
    pub(super) description: SharedString,
    pub(super) swatches: [Rgba; 4],
}

/// Accent chip data: stable id, Russian label and the accent dot for the
/// current light/dark polarity.
pub(super) struct AccentView {
    pub(super) choice: AccentChoice,
    pub(super) id: SharedString,
    pub(super) label: SharedString,
    pub(super) swatch: Rgba,
}

/// Last text a row's swatch color was parsed from and the result.
struct SwatchCache {
    source: String,
    color: Option<Rgba>,
}

impl ThemeEditDraft {
    /// Creates a draft for `base` saved to `path`. `ui_scale` is the scale the
    /// preview is rendered with; slider labels show effective pixels.
    pub fn new(base: Theme, path: PathBuf, ui_scale: f32) -> Self {
        let rows: Vec<ColorRow> = base
            .colors
            .entries()
            .iter()
            .enumerate()
            .map(|(index, (key, color))| ColorRow {
                label: SharedString::from(color_label(key)),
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

        // Groups follow `entries()` order, so each group is a contiguous run.
        let mut groups = Vec::with_capacity(COLOR_GROUPS.len());
        let mut start = 0;
        for (title, keys) in COLOR_GROUPS.iter() {
            let end = (start + keys.len()).min(rows.len());
            groups.push(ColorGroup {
                title: SharedString::new_static(title),
                range: start..end,
            });
            start = end;
        }

        let presets = ThemePreset::all()
            .into_iter()
            .map(|preset| {
                let colors = preset.colors();
                PresetView {
                    preset,
                    id: SharedString::new_static(preset.id()),
                    label: SharedString::new_static(preset.label_ru()),
                    description: SharedString::new_static(preset.description_ru()),
                    swatches: [
                        colors.window_background.rgba(),
                        colors.chat.rgba(),
                        colors.surface.rgba(),
                        colors.accent.rgba(),
                    ],
                }
            })
            .collect();

        let saved =
            serde_json::to_string_pretty(&normalized_theme(&base, &rows)).unwrap_or_default();
        let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
            ui_scale
        } else {
            1.0
        };
        // Frozen layout metrics for the editor itself: the live theme is
        // scaled by `ui_scale`, so the baseline snapshot must be too.
        let layout = KitStyle::from_theme(&base.clone().scaled(scale));
        let info_name: SharedString = base.name.clone().into();
        let info_scale: SharedString = format!("{scale:.2}x").into();
        let info_dir: SharedString = path
            .parent()
            .map(|dir| dir.display().to_string())
            .unwrap_or_default()
            .into();
        let info_path: SharedString = path.display().to_string().into();

        let mut draft = Self {
            base,
            path,
            rows,
            groups,
            presets,
            accents: Vec::new(),
            swatches: RefCell::new(swatches),
            saved,
            focused: None,
            cursor: TextCursor::default(),
            error: None,
            radius_label: SharedString::default(),
            density_label: SharedString::default(),
            font_label: SharedString::default(),
            glass_opacity_label: SharedString::default(),
            glass_matte_label: SharedString::default(),
            scale,
            layout,
            selected_preset: None,
            selected_accent: None,
            info_name,
            info_scale,
            info_dir,
            info_path,
        };
        draft.refresh_accents();
        draft.refresh_metric_labels();
        draft.refresh_glass_labels();
        draft.refresh_selection();
        draft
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

    /// Current unscaled base theme (style, metrics and unedited colors).
    pub(super) fn theme(&self) -> &Theme {
        &self.base
    }

    /// Applies the layout metrics captured when the draft opened to a live kit
    /// snapshot. Colors, radius and style flags stay live (palette and corner
    /// radius edits still preview inside the editor), while spacing and font
    /// metrics never reflow the editor during a slider drag.
    pub(super) fn freeze_layout(&self, live: KitStyle) -> KitStyle {
        live.with_layout_of(&self.layout)
    }

    /// Whether the effective colors (base with valid rows applied) match
    /// `preset`. Cached in the draft, so painting the preset cards never
    /// parses a preset palette.
    pub(super) fn is_preset(&self, preset: ThemePreset) -> bool {
        self.selected_preset == Some(preset)
    }

    /// Accent choice matching the effective accent, cached like
    /// [`ThemeEditDraft::is_preset`]. `None` for a custom accent.
    pub(super) fn selected_accent(&self) -> Option<AccentChoice> {
        self.selected_accent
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
                        *slot = crate::client::theme::HexColor::new(value);
                    }
                }
                None => {
                    if error.is_none() {
                        error = Some(format!(
                            "{}: укажите #RGB, #RRGGBB или #RRGGBBAA",
                            row.label.as_str()
                        ));
                    }
                }
            }
        }

        (theme, error)
    }

    /// Adopts a preview theme as the new base (valid row edits applied,
    /// invalid rows keeping their previous color) and refreshes the cached
    /// accents and preset/accent highlights. Every edit goes through here, so
    /// the next resync (style, accent, preset, reset) can never drop row
    /// edits and highlights never go stale.
    pub fn sync_from_preview(&mut self, theme: &Theme) {
        self.base.colors = theme.colors.clone();
        self.base.style = theme.style;
        self.base.metrics = theme.metrics.clone();
        self.base.glass_opacity = theme.glass_opacity;
        self.base.glass_matte = theme.glass_matte;
        self.base.name = theme.name.clone();
        self.refresh_accents();
        self.refresh_glass_labels();
        self.refresh_selection();
    }

    /// Writes `theme` when its serialized form differs from the last saved
    /// one. Comparing the full JSON covers colors, metrics and style, so a
    /// slider or style change persists just like an edited hex value.
    pub fn persist(&mut self, theme: &Theme) -> Result<(), String> {
        // Adopt the preview even when the write is skipped or fails, so the
        // rows and the base colors never diverge.
        self.sync_from_preview(theme);
        let serialized = serde_json::to_string_pretty(theme)
            .map_err(|err| format!("failed to save theme: {err}"))?;
        if serialized == self.saved {
            return Ok(());
        }

        save_json_atomic(&self.path, theme)
            .map_err(|err| format!("failed to save theme: {err}"))?;
        self.saved = serialized;
        Ok(())
    }

    // --- Presets, style, accent and metrics -----------------------------

    /// Applies a preset palette, keeping the currently selected style (its
    /// metric and Glass parameter defaults are reinstalled, like the metrics).
    pub fn apply_preset(&mut self, preset: ThemePreset) {
        let style = self.base.style;
        let mut next = preset.theme();
        next.apply_style(style);
        self.base = next;
        self.error = None;
        self.resync();
    }

    /// Applies a visual style with its metric and Glass parameter defaults
    /// (switching to Glass installs opacity/matte defaults, Calm/Compact
    /// neutralize them); colors are preserved, including hex edits typed into
    /// the rows but not yet saved.
    pub fn apply_style(&mut self, style: ThemeStyle) {
        self.sync_rows_into_base();
        self.base.apply_style(style);
        self.resync();
    }

    /// Recolors the accent family and own-message bubble; hex edits typed into
    /// the rows are kept.
    pub fn apply_accent(&mut self, choice: AccentChoice) {
        self.sync_rows_into_base();
        self.base.apply_accent(choice);
        self.resync();
    }

    /// Restores the built-in default theme (Tamuco Slate, Calm).
    pub fn reset(&mut self) {
        self.base = Theme::default();
        self.error = None;
        self.resync();
    }

    /// Slider fraction (`0..=1`) of the corner radius.
    pub(super) fn radius_fraction(&self) -> f32 {
        (self.base.metrics.corner_radius / RADIUS_MAX).clamp(0.0, 1.0)
    }

    /// Slider fraction (`0..=1`) of the spacing density.
    pub(super) fn density_fraction(&self) -> f32 {
        ((self.base.metrics.spacing - SPACING_MIN) / (SPACING_MAX - SPACING_MIN)).clamp(0.0, 1.0)
    }

    /// Slider fraction (`0..=1`) of the base font size.
    pub(super) fn font_fraction(&self) -> f32 {
        ((self.base.metrics.font_size - FONT_MIN) / (FONT_MAX - FONT_MIN)).clamp(0.0, 1.0)
    }

    /// Slider fraction (`0..=1`) of the Glass panel opacity.
    pub(super) fn glass_opacity_fraction(&self) -> f32 {
        ((self.base.glass_opacity - GLASS_OPACITY_MIN) / (GLASS_OPACITY_MAX - GLASS_OPACITY_MIN))
            .clamp(0.0, 1.0)
    }

    /// Slider fraction (`0..=1`) of the Glass matte amount.
    pub(super) fn glass_matte_fraction(&self) -> f32 {
        self.base.glass_matte.clamp(0.0, 1.0)
    }

    /// Sets the corner radius from a slider fraction.
    pub fn set_radius_fraction(&mut self, fraction: f32) {
        self.base.metrics.corner_radius = (fraction.clamp(0.0, 1.0) * RADIUS_MAX).round();
        self.refresh_metric_labels();
    }

    /// Sets the spacing density from a slider fraction. `small_spacing` keeps
    /// the 60% ratio of the default metrics.
    pub fn set_density_fraction(&mut self, fraction: f32) {
        let fraction = fraction.clamp(0.0, 1.0);
        let spacing = (SPACING_MIN + fraction * (SPACING_MAX - SPACING_MIN)).round();
        self.base.metrics.spacing = spacing;
        self.base.metrics.small_spacing = (spacing * 0.6).round().clamp(2.0, 24.0);
        self.refresh_metric_labels();
    }

    /// Sets the base font size from a slider fraction; the small and title
    /// sizes keep their ratio to the base size.
    pub fn set_font_fraction(&mut self, fraction: f32) {
        let fraction = fraction.clamp(0.0, 1.0);
        let font = (FONT_MIN + fraction * (FONT_MAX - FONT_MIN)).round();
        self.base.metrics.font_size = font;
        self.base.metrics.small_font_size = (font * 0.86).round().clamp(8.0, 22.0);
        self.base.metrics.title_font_size = (font * 1.16).round().clamp(12.0, 40.0);
        self.refresh_metric_labels();
    }

    /// Sets the Glass panel opacity from a slider fraction. Stored as a whole
    /// percent (`0.40..=1.0`) so the JSON stays clean and the label is exact.
    pub fn set_glass_opacity_fraction(&mut self, fraction: f32) {
        let fraction = fraction.clamp(0.0, 1.0);
        let value = GLASS_OPACITY_MIN + fraction * (GLASS_OPACITY_MAX - GLASS_OPACITY_MIN);
        self.base.glass_opacity = ((value * 100.0).round() / 100.0).clamp(0.0, 1.0);
        self.refresh_glass_labels();
    }

    /// Sets the Glass matte amount from a slider fraction, stored as a whole
    /// percent (`0.0..=1.0`).
    pub fn set_glass_matte_fraction(&mut self, fraction: f32) {
        let fraction = fraction.clamp(0.0, 1.0);
        self.base.glass_matte = ((fraction * 100.0).round() / 100.0).clamp(0.0, 1.0);
        self.refresh_glass_labels();
    }

    /// Copies every valid row value into `base.colors`, so an action that
    /// resyncs the rows (style, accent) starts from the user's typed edits.
    fn sync_rows_into_base(&mut self) {
        for (index, row) in self.rows.iter().enumerate() {
            if let Some(value) = normalize_hex(&row.value)
                && let Some(slot) = self.base.colors.color_mut(index)
            {
                *slot = HexColor::new(value);
            }
        }
    }

    /// Copies the base colors back into the rows and refreshes every cache.
    fn resync(&mut self) {
        let values: Vec<String> = self
            .base
            .colors
            .entries()
            .iter()
            .map(|(_, color)| {
                normalize_hex(color.as_str()).unwrap_or_else(|| color.as_str().to_string())
            })
            .collect();
        for (row, value) in self.rows.iter_mut().zip(values) {
            row.value = value;
        }
        self.refresh_accents();
        self.refresh_metric_labels();
        self.refresh_glass_labels();
        self.refresh_selection();
    }

    fn refresh_accents(&mut self) {
        let light = !self.base.colors.is_dark();
        self.accents = AccentChoice::all()
            .into_iter()
            .map(|choice| AccentView {
                choice,
                id: SharedString::new_static(choice.id()),
                label: SharedString::new_static(choice.label_ru()),
                swatch: parse_hex_color(choice.palette(light).accent)
                    .unwrap_or(self.base.colors.accent.rgba()),
            })
            .collect();
    }

    /// Recomputes the cached preset and accent highlights from the effective
    /// colors. The comparison is on parsed values, so hex spelling such as
    /// `#rrggbb` vs the editor's normalized `#rrggbbaa` does not matter.
    fn refresh_selection(&mut self) {
        let effective = effective_colors(&self.base.colors, &self.rows);
        self.selected_preset = ThemePreset::all()
            .into_iter()
            .find(|preset| effective.same_colors(&preset.colors()));
        self.selected_accent = AccentChoice::all()
            .into_iter()
            .find(|choice| effective.has_accent(*choice));
    }

    /// Cached slider value labels in effective (scaled) pixels, so a frame of
    /// the editor never formats a number.
    fn refresh_metric_labels(&mut self) {
        let metrics = &self.base.metrics;
        let px_label = |value: f32| format!("{:.0} px", value * self.scale);
        self.radius_label = SharedString::from(px_label(metrics.corner_radius));
        self.density_label = SharedString::from(px_label(metrics.spacing));
        self.font_label = SharedString::from(px_label(metrics.font_size));
    }

    /// Cached Glass slider labels as whole percents ("80 %", "50 %"), so a
    /// frame of the editor never formats a number.
    fn refresh_glass_labels(&mut self) {
        let percent = |value: f32| format!("{:.0} %", value.clamp(0.0, 1.0) * 100.0);
        self.glass_opacity_label = SharedString::from(percent(self.base.glass_opacity));
        self.glass_matte_label = SharedString::from(percent(self.base.glass_matte));
    }
}

/// `base` colors with every valid row applied.
fn effective_colors(base: &ThemeColors, rows: &[ColorRow]) -> ThemeColors {
    let mut colors = base.clone();
    for (index, row) in rows.iter().enumerate() {
        if let Some(value) = normalize_hex(&row.value)
            && let Some(slot) = colors.color_mut(index)
        {
            *slot = HexColor::new(value);
        }
    }
    colors
}

/// `base` with every valid row applied, without collecting an error.
fn normalized_theme(base: &Theme, rows: &[ColorRow]) -> Theme {
    let mut theme = base.clone();
    theme.colors = effective_colors(&base.colors, rows);
    theme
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::theme::color_index;

    fn draft(base: Theme) -> ThemeEditDraft {
        ThemeEditDraft::new(base, PathBuf::from("themes/default.json"), 1.0)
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
        assert_eq!(base.colors.chat_list.as_str(), "#1a1f27");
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

        let mut edit = ThemeEditDraft::new(Theme::default(), path.clone(), 1.0);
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
    fn persist_skips_unchanged_theme_and_saves_metric_changes() {
        let dir = std::env::temp_dir().join(format!(
            "tamuco-theme-metric-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp theme dir");
        let path = dir.join("default.json");

        let mut edit = ThemeEditDraft::new(Theme::default(), path.clone(), 1.0);
        // Opening the editor without edits must not write the file.
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        edit.persist(&theme).expect("no-op persist");
        assert!(!path.exists(), "unchanged theme was rewritten");

        // A metric-only change still persists through the serialized diff.
        edit.set_radius_fraction(1.0);
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        assert_eq!(theme.metrics.corner_radius, RADIUS_MAX);
        edit.persist(&theme).expect("save metric change");
        let raw = std::fs::read_to_string(&path).expect("read saved theme");
        let saved: Theme = serde_json::from_str(&raw).expect("parse saved theme");
        assert_eq!(saved.metrics.corner_radius, RADIUS_MAX);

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
    fn color_rows_keep_russian_labels_and_stable_field_ids() {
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
            assert_eq!(labels[index], color_label(key));
            assert_eq!(
                field_ids[index],
                format!("theme-color-{index}"),
                "row {index} has an unstable field id"
            );
        }
        assert_eq!(labels[0], "Фон окна");
        assert_eq!(labels[3], "Список чатов");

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
        assert!(
            error.starts_with("Панель серверов: "),
            "error was {error:?}"
        );
        assert_eq!(edit.rows[2].label.as_str(), labels[2]);
        assert_eq!(edit.rows[2].field_id.as_str(), field_ids[2]);
        assert_eq!(theme.colors.rail.as_str(), base.colors.rail.as_str());
    }

    #[test]
    fn groups_cover_rows_in_order() {
        let base = Theme::default();
        let edit = draft(base);
        let mut covered = 0;
        for group in &edit.groups {
            assert_eq!(group.range.start, covered);
            assert!(!group.title.is_empty());
            for index in group.range.clone() {
                assert!(edit.rows.get(index).is_some());
            }
            covered = group.range.end;
        }
        assert_eq!(covered, edit.rows.len());
        assert_eq!(edit.groups.len(), COLOR_GROUPS.len());
        // `COLOR_GROUPS` lists every key exactly once, in `entries()` order.
        let colors = Theme::default().colors;
        let entries = colors.entries();
        for (_, keys) in COLOR_GROUPS.iter() {
            for key in keys.iter() {
                assert!(color_index(key).is_some());
            }
        }
        assert_eq!(entries.len(), 32);
    }

    #[test]
    fn preset_style_and_accent_update_rows_and_preview() {
        let mut edit = draft(Theme::default());

        // Preset: colors, name and rows follow; slices are re-derived.
        assert!(edit.is_preset(ThemePreset::SlateDark));
        edit.apply_preset(ThemePreset::PaperLight);
        assert!(edit.is_preset(ThemePreset::PaperLight));
        assert!(!edit.is_preset(ThemePreset::SlateDark));
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        assert_eq!(theme.name, "Tamuco Paper");
        assert!(!theme.colors.is_dark());
        assert_eq!(
            edit.rows[4].value,
            normalize_hex(theme.colors.chat.as_str()).unwrap()
        );
        // Accent swatches follow the light polarity.
        for view in &edit.accents {
            assert_eq!(
                view.swatch,
                parse_hex_color(view.choice.palette(true).accent).unwrap()
            );
        }

        // Style: kept across presets, metric defaults applied and labels
        // refreshed.
        edit.apply_style(ThemeStyle::Compact);
        assert_eq!(edit.theme().style, ThemeStyle::Compact);
        assert!(edit.theme().is_compact());
        assert_eq!(
            edit.radius_label.as_str(),
            format!("{:.0} px", ThemeStyle::Compact.metrics().corner_radius)
        );
        edit.apply_preset(ThemePreset::Midnight);
        assert_eq!(edit.theme().style, ThemeStyle::Compact);

        // Accent: recolors the accent family in the rows and preview.
        edit.apply_accent(AccentChoice::Rose);
        let (theme, _) = edit.preview();
        assert!(theme.colors.has_accent(AccentChoice::Rose));
        // Midnight is dark, so the accent comes from the dark palette. The
        // editor rows normalize hex to `#RRGGBBAA`, so compare parsed colors.
        let rose = AccentChoice::Rose.palette(!theme.colors.is_dark()).accent;
        assert_eq!(
            parse_hex_color(theme.colors.accent.as_str()),
            parse_hex_color(rose)
        );

        // Reset restores the built-in default.
        edit.reset();
        assert!(edit.is_preset(ThemePreset::SlateDark));
        assert_eq!(edit.theme().style, ThemeStyle::Calm);
        assert_eq!(
            edit.theme().metrics,
            crate::client::theme::ThemeMetrics::default()
        );
    }

    #[test]
    fn metric_sliders_map_fractions_to_metrics_and_labels() {
        let mut edit = draft(Theme::default());

        edit.set_radius_fraction(0.5);
        assert_eq!(edit.radius_fraction(), 0.5);
        assert_eq!(edit.theme().metrics.corner_radius, RADIUS_MAX / 2.0);
        assert_eq!(edit.radius_label.as_str(), "12 px");

        edit.set_density_fraction(0.0);
        assert_eq!(edit.density_fraction(), 0.0);
        assert_eq!(edit.theme().metrics.spacing, SPACING_MIN);
        assert_eq!(edit.theme().metrics.small_spacing, 2.0);
        assert_eq!(edit.density_label.as_str(), "4 px");

        edit.set_font_fraction(1.0);
        assert_eq!(edit.font_fraction(), 1.0);
        assert_eq!(edit.theme().metrics.font_size, FONT_MAX);
        assert_eq!(edit.font_label.as_str(), "20 px");
        assert!(edit.theme().metrics.small_font_size < edit.theme().metrics.font_size);
        assert!(edit.theme().metrics.title_font_size > edit.theme().metrics.font_size);

        // Fractions clamp instead of overshooting the metric ranges.
        edit.set_radius_fraction(9.0);
        assert_eq!(edit.theme().metrics.corner_radius, RADIUS_MAX);
        edit.set_density_fraction(-3.0);
        assert_eq!(edit.theme().metrics.spacing, SPACING_MIN);
    }

    #[test]
    fn glass_sliders_map_fractions_labels_and_follow_style() {
        use crate::client::theme::{GLASS_MATTE_DEFAULT, GLASS_OPACITY_DEFAULT};

        let mut edit = draft(Theme::default());
        edit.apply_style(ThemeStyle::Glass);
        assert_eq!(edit.theme().glass_opacity, GLASS_OPACITY_DEFAULT);
        assert_eq!(edit.theme().glass_matte, GLASS_MATTE_DEFAULT);
        assert_eq!(edit.glass_opacity_label.as_str(), "80 %");
        assert_eq!(edit.glass_matte_label.as_str(), "50 %");
        let expected_opacity =
            (GLASS_OPACITY_DEFAULT - GLASS_OPACITY_MIN) / (GLASS_OPACITY_MAX - GLASS_OPACITY_MIN);
        assert!((edit.glass_opacity_fraction() - expected_opacity).abs() < 1e-4);
        assert!((edit.glass_matte_fraction() - 0.5).abs() < 1e-4);

        edit.set_glass_opacity_fraction(0.0);
        assert_eq!(edit.theme().glass_opacity, GLASS_OPACITY_MIN);
        assert_eq!(edit.glass_opacity_label.as_str(), "40 %");
        edit.set_glass_opacity_fraction(1.0);
        assert_eq!(edit.theme().glass_opacity, GLASS_OPACITY_MAX);
        assert_eq!(edit.glass_opacity_label.as_str(), "100 %");

        edit.set_glass_matte_fraction(0.25);
        assert_eq!(edit.theme().glass_matte, 0.25);
        assert_eq!(edit.glass_matte_label.as_str(), "25 %");

        // The preview carries the parameters and sync_from_preview keeps
        // them (otherwise they would be lost on persist).
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        edit.sync_from_preview(&theme);
        assert_eq!(edit.theme().glass_opacity, GLASS_OPACITY_MAX);
        assert_eq!(edit.theme().glass_matte, 0.25);

        // Style switches neutralize/install the parameters and refresh labels.
        edit.apply_style(ThemeStyle::Calm);
        assert_eq!(edit.theme().glass_opacity, 1.0);
        assert_eq!(edit.theme().glass_matte, 0.0);
        assert_eq!(edit.glass_opacity_label.as_str(), "100 %");
        assert_eq!(edit.glass_matte_label.as_str(), "0 %");
        edit.apply_style(ThemeStyle::Glass);
        assert_eq!(edit.glass_opacity_label.as_str(), "80 %");
        assert_eq!(edit.glass_matte_label.as_str(), "50 %");

        // Reset returns to the neutral Calm default.
        edit.reset();
        assert_eq!(edit.glass_opacity_label.as_str(), "100 %");
        assert_eq!(edit.glass_matte_label.as_str(), "0 %");
    }

    #[test]
    fn persist_writes_glass_parameter_changes() {
        use crate::client::theme::GLASS_OPACITY_MIN;

        let dir = std::env::temp_dir().join(format!(
            "tamuco-theme-glass-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp theme dir");
        let path = dir.join("default.json");

        let mut edit = ThemeEditDraft::new(Theme::default(), path.clone(), 1.0);
        edit.apply_style(ThemeStyle::Glass);
        edit.set_glass_opacity_fraction(0.0);
        edit.set_glass_matte_fraction(1.0);
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        assert_eq!(theme.glass_opacity, GLASS_OPACITY_MIN);
        edit.persist(&theme).expect("save glass theme");

        let raw = std::fs::read_to_string(&path).expect("read saved theme");
        let saved: Theme = serde_json::from_str(&raw).expect("parse saved theme");
        assert_eq!(saved.style, ThemeStyle::Glass);
        assert_eq!(saved.glass_opacity, GLASS_OPACITY_MIN);
        assert_eq!(saved.glass_matte, 1.0);

        // Persisting the same preview again does not rewrite the file: the
        // serialized theme (including both glass fields) matches `saved`.
        edit.persist(&theme).expect("no-op persist");
        assert_eq!(std::fs::read_to_string(&path).expect("read theme"), raw);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn metric_labels_show_effective_scaled_pixels() {
        let mut edit =
            ThemeEditDraft::new(Theme::default(), PathBuf::from("themes/default.json"), 1.5);
        assert_eq!(edit.info_scale.as_str(), "1.50x");
        let radius = Theme::default().metrics.corner_radius;
        assert_eq!(
            edit.radius_label.as_str(),
            format!("{:.0} px", radius * 1.5)
        );
        assert_eq!(edit.info_name.as_str(), "Tamuco Slate");
        assert_eq!(edit.info_dir.as_str(), "themes");
        assert_eq!(edit.info_path.as_str(), "themes/default.json");

        // The stored metric stays unscaled; only the label shows the scale.
        edit.set_radius_fraction(1.0);
        assert_eq!(edit.theme().metrics.corner_radius, RADIUS_MAX);
        assert_eq!(
            edit.radius_label.as_str(),
            format!("{:.0} px", RADIUS_MAX * 1.5)
        );
    }

    #[test]
    fn layout_kit_stays_frozen_while_preview_metrics_change() {
        let base = Theme::default();
        let opened = KitStyle::from_theme(&base);
        let mut edit = draft(base);

        edit.set_density_fraction(1.0);
        edit.set_font_fraction(1.0);
        let (theme, error) = edit.preview();
        assert!(error.is_none());

        // The live snapshot follows the edited theme, the editor kit keeps
        // the metrics captured when the draft opened.
        let live = KitStyle::from_theme(&theme);
        let frozen = edit.freeze_layout(live);
        assert_ne!(live.spacing, opened.spacing);
        assert_ne!(live.font_size, opened.font_size);
        assert_eq!(frozen.spacing, opened.spacing);
        assert_eq!(frozen.small_spacing, opened.small_spacing);
        assert_eq!(frozen.font_size, opened.font_size);
        assert_eq!(frozen.small_font_size, opened.small_font_size);
        assert_eq!(frozen.title_font_size, opened.title_font_size);

        // Radius and colors still preview live inside the editor.
        edit.set_radius_fraction(1.0);
        edit.apply_accent(AccentChoice::Rose);
        let (theme, _) = edit.preview();
        let live = KitStyle::from_theme(&theme);
        let frozen = edit.freeze_layout(live);
        assert_eq!(frozen.radius, live.radius);
        assert_ne!(frozen.radius, opened.radius);
        assert_eq!(frozen.accent, live.accent);
        assert_ne!(frozen.accent, opened.accent);
    }

    #[test]
    fn typed_hex_edit_survives_style_and_accent_changes() {
        let mut edit = draft(Theme::default());
        edit.rows[3].value = "#123456".to_string();
        assert_eq!(edit.rows[3].label.as_str(), "Список чатов");

        // Switching style resyncs the rows, but must keep the typed color.
        edit.apply_style(ThemeStyle::Glass);
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        assert_eq!(theme.style, ThemeStyle::Glass);
        assert_eq!(theme.colors.chat_list.as_str(), "#123456ff");
        assert_eq!(edit.rows[3].value, "#123456ff");

        // Same for accent changes.
        edit.apply_accent(AccentChoice::Rose);
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        assert_eq!(theme.colors.chat_list.as_str(), "#123456ff");
        assert!(theme.colors.has_accent(AccentChoice::Rose));
    }

    #[test]
    fn persisted_colors_survive_a_later_style_change() {
        let dir = std::env::temp_dir().join(format!(
            "tamuco-theme-style-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp theme dir");
        let path = dir.join("default.json");

        let mut edit = ThemeEditDraft::new(Theme::default(), path.clone(), 1.0);
        edit.rows[3].value = "#123456".to_string();
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        edit.persist(&theme).expect("save theme");

        // Style change after the save: `base` must have adopted the saved
        // color, so the resync does not revert the row to the old value.
        edit.apply_style(ThemeStyle::Compact);
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        assert_eq!(theme.colors.chat_list.as_str(), "#123456ff");
        assert_eq!(theme.style, ThemeStyle::Compact);
        assert_eq!(edit.rows[3].value, "#123456ff");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn preset_and_accent_highlight_follow_effective_colors() {
        let mut edit = draft(Theme::default());
        assert!(edit.is_preset(ThemePreset::SlateDark));
        assert_eq!(edit.selected_accent(), Some(AccentChoice::Slate));

        // A palette stored with 6-digit hex still matches the preset: the
        // highlight compares parsed values, not text.
        let accent = ThemePreset::SlateDark.colors().accent.as_str().to_string();
        assert_eq!(accent.len(), 7, "preset color expected as #rrggbb");
        let accent_row = crate::client::theme::color_index("accent").expect("accent token");
        edit.rows[accent_row].value = accent;
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        edit.sync_from_preview(&theme);
        assert!(edit.is_preset(ThemePreset::SlateDark));
        assert_eq!(edit.selected_accent(), Some(AccentChoice::Slate));

        // A manual edit turns the preset highlight off until the palette
        // matches a preset again.
        edit.rows[3].value = "#123456".to_string();
        let (theme, error) = edit.preview();
        assert!(error.is_none());
        edit.sync_from_preview(&theme);
        assert!(!edit.is_preset(ThemePreset::SlateDark));
        assert!(!edit.is_preset(ThemePreset::Midnight));

        // Applying an accent re-lights the accent chip even with a custom
        // palette.
        edit.apply_accent(AccentChoice::Rose);
        assert_eq!(edit.selected_accent(), Some(AccentChoice::Rose));
        assert!(!edit.is_preset(ThemePreset::SlateDark));

        // Applying a preset selects both preset and its accent.
        edit.apply_preset(ThemePreset::PaperLight);
        assert!(edit.is_preset(ThemePreset::PaperLight));
        assert!(!edit.is_preset(ThemePreset::SlateDark));
        let matched = edit.selected_accent().expect("preset accent highlight");
        assert!(edit.theme().colors.has_accent(matched));
    }
}
