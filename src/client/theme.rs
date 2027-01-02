//! JSON themes: colors as hex strings, numeric UI metrics, visual style,
//! presets and accent palettes.
//!
//! # Theme v2
//!
//! The original theme file stored 19 color tokens and 11 metrics. v2 keeps
//! every one of those names and the same file layout, and adds:
//!
//! * [`ThemeStyle`] (`calm`, `glass`, `compact`) choosing the kit's surface,
//!   border, radius and density character;
//! * 13 semantic tokens for cards, borders, the accent family, message bubble
//!   contrast, scrims, focus rings, soft status surfaces and shadows;
//! * [`ThemePreset`] ready-made palettes (three dark, two light) and
//!   [`AccentChoice`] accent palettes that recolor the whole accent family
//!   coherently.
//!
//! Old files load unchanged: missing tokens are filled from the v2 defaults or
//! derived from the colors the file does have (see [`ThemeColorsRaw`]), and a
//! missing style defaults to [`ThemeStyle::Calm`]. Serialization writes every
//! field, still as plain hex strings.
//!
//! # Helpers for screens and the UI kit
//!
//! Screens should paint with the semantic tokens and the style-aware helpers
//! rather than hardcoded colors:
//!
//! * `theme.panel_bg()` — card/dialog/popup background (translucent in glass);
//! * `theme.overlay()` — modal scrim color (already includes its alpha);
//! * `theme.border()` — card/control outline (lighter in glass, higher contrast
//!   in compact);
//! * `theme.radius()` — panel/card radius, `theme.control_radius()` — controls;
//! * `theme.control_height()` — standard control height (button, field, row);
//! * `theme.surface_alpha()` — panel/overlay opacity factor (Glass uses the
//!   user-adjustable `glass_opacity`);
//! * `theme.surface_alt()` — frosted secondary surface (`colors.surface_alt`);
//! * `theme.frost()` — milk-haze tint used by the Glass matte approximation;
//! * `theme.matte()` — Glass matte amount (`0.0..=1.0`);
//! * `theme.shadow()` — depth token color (softened by the Glass matte);
//! * `theme.is_glass()` / `theme.is_compact()` — style flags;
//! * `theme.colors.accent_soft` — tinted chips/selection, `on_accent` — text
//!   and icons painted on an accent fill, `focus_ring` — focus outline.
//!
//! Applying a style through [`Theme::apply_style`] resets the style-owned
//! metrics (radius, spacing, control heights, font sizes) to that style's
//! defaults when the current metrics still match a style default. Metrics the
//! user customized with the editor sliders are preserved while the style field
//! and its visual helpers (surfaces, borders, radius helpers) still change.
//! Every color is always preserved.
//!
//! # Legacy stock migration
//!
//! The first client releases auto-created a theme called "Tamuco Dark" with a
//! Discord-like palette. [`Theme::load_or_create`] recognizes that exact stock
//! file (legacy fields only, every color equal to the old default) and
//! migrates it to the built-in "Tamuco Slate" default once, saving the new
//! file atomically. A legacy file whose colors were customized is never
//! rewritten: it loads with derived v2 tokens instead.

use gpui::Rgba;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

use crate::client::config::{DEFAULT_THEME_NAME, sanitize_file_stem, save_json_atomic};

/// Visual style of the interface. Persisted in the theme file and chosen on
/// the Appearance settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeStyle {
    /// Balanced opaque surfaces, soft radius, moderate density.
    #[default]
    Calm,
    /// Translucent panels, light borders, larger radius and more room.
    /// No blur: opacity and borders only, so the GPU cost stays a plain quad.
    Glass,
    /// Tighter metrics, smaller radius and higher-contrast borders.
    Compact,
}

impl<'de> Deserialize<'de> for ThemeStyle {
    /// Lenient on purpose: an unknown (or non-string) style in a theme file
    /// falls back to [`ThemeStyle::Calm`] instead of failing the whole file,
    /// so the user's colors are never lost because of a style value.
    /// [`Theme::load_or_create`] reports the unknown value as a warning.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = serde_json::Value::deserialize(deserializer)?;
        Ok(raw.as_str().and_then(Self::from_id).unwrap_or_default())
    }
}

impl ThemeStyle {
    /// Every style in display order.
    pub const ALL: [Self; 3] = [Self::Calm, Self::Glass, Self::Compact];

    /// Parses a style id from a theme file. `None` for unknown ids.
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "calm" => Some(Self::Calm),
            "glass" => Some(Self::Glass),
            "compact" => Some(Self::Compact),
            _ => None,
        }
    }

    /// Stable identifier used in theme JSON and element ids.
    pub fn id(self) -> &'static str {
        match self {
            Self::Calm => "calm",
            Self::Glass => "glass",
            Self::Compact => "compact",
        }
    }

    /// Russian label shown in the style selector.
    pub fn label_ru(self) -> &'static str {
        match self {
            Self::Calm => "Спокойный",
            Self::Glass => "Стекло",
            Self::Compact => "Компактный",
        }
    }

    /// Russian one-line explanation of what the style changes.
    pub fn description_ru(self) -> &'static str {
        match self {
            Self::Calm => "Ровные плотные поверхности, мягкие скругления и умеренные отступы.",
            Self::Glass => {
                "Полупрозрачные панели, матовая дымка и светлые границы. Фон не размывается — \
                 прозрачность и матовость настраиваются ниже."
            }
            Self::Compact => "Плотнее отступы и элементы, меньше скругление, контрастнее границы.",
        }
    }

    /// Default panel/overlay opacity (`Theme::glass_opacity`) of this style.
    /// `1.0` keeps surfaces opaque; only Glass is translucent.
    pub fn default_glass_opacity(self) -> f32 {
        match self {
            Self::Glass => GLASS_OPACITY_DEFAULT,
            Self::Calm | Self::Compact => 1.0,
        }
    }

    /// Default matte amount (`Theme::glass_matte`) of this style. Only Glass
    /// has the frosted tint; other styles stay neutral.
    pub fn default_glass_matte(self) -> f32 {
        match self {
            Self::Glass => GLASS_MATTE_DEFAULT,
            Self::Calm | Self::Compact => 0.0,
        }
    }

    /// Opacity applied to the elevated surface of this style by default.
    /// Kept as the style default source for [`Theme::surface_alpha`]; the
    /// active value lives in `Theme::glass_opacity`.
    pub fn surface_alpha(self) -> f32 {
        self.default_glass_opacity()
    }

    /// Style-owned metric defaults. [`Theme::apply_style`] installs these.
    pub fn metrics(self) -> ThemeMetrics {
        let mut metrics = ThemeMetrics::default();
        match self {
            Self::Calm => {}
            Self::Glass => {
                metrics.top_bar_height = 40.0;
                metrics.chat_header_height = 56.0;
                metrics.message_input_height = 46.0;
                metrics.control_height = 36.0;
                metrics.spacing = 12.0;
                metrics.small_spacing = 8.0;
                metrics.corner_radius = 16.0;
                metrics.avatar_size = 42.0;
            }
            Self::Compact => {
                metrics.top_bar_height = 32.0;
                metrics.chat_header_height = 46.0;
                metrics.status_bar_height = 22.0;
                metrics.message_input_height = 38.0;
                metrics.control_height = 28.0;
                metrics.spacing = 8.0;
                metrics.small_spacing = 4.0;
                metrics.corner_radius = 6.0;
                metrics.font_size = 13.0;
                metrics.small_font_size = 11.0;
                metrics.title_font_size = 15.0;
                metrics.avatar_size = 34.0;
            }
        }
        metrics
    }
}

/// Lower bound of the Glass panel opacity (1.0 = opaque).
pub const GLASS_OPACITY_MIN: f32 = 0.40;
/// Upper bound of the Glass panel opacity.
pub const GLASS_OPACITY_MAX: f32 = 1.0;
/// Default Glass panel opacity installed by the Glass style.
pub const GLASS_OPACITY_DEFAULT: f32 = 0.80;
/// Default Glass matte amount installed by the Glass style.
pub const GLASS_MATTE_DEFAULT: f32 = 0.50;
/// Strength of the frost tint mixed into Glass surfaces at matte = 1.0.
const GLASS_FROST_MIX: f32 = 0.30;

#[derive(Debug, Clone, Serialize)]
pub struct Theme {
    pub name: String,
    /// Visual style (see [`ThemeStyle`]). Missing in old files -> `Calm`.
    pub style: ThemeStyle,
    pub colors: ThemeColors,
    pub metrics: ThemeMetrics,
    /// Panel/overlay opacity of the Glass style (`0.4..=1.0`, 1.0 = opaque).
    /// Other styles are neutral (1.0). Missing in older files: the style
    /// default ([`ThemeStyle::default_glass_opacity`]).
    pub glass_opacity: f32,
    /// Frosted-glass approximation of the Glass style (`0.0..=1.0`): milkier
    /// tint, lighter border sheen, softer shadow. No backdrop blur (the
    /// renderer has no cross-platform blur, so this is a token approximation).
    /// Other styles are neutral (0.0). Missing in older files: the style
    /// default ([`ThemeStyle::default_glass_matte`]).
    pub glass_matte: f32,
}

/// Serde proxy for [`Theme`] that keeps the `glass_*` fields optional, so a
/// file written before they existed loads with style-appropriate defaults
/// (Glass keeps its translucent/frosted look, Calm/Compact stay neutral).
#[derive(Deserialize)]
#[serde(default)]
struct ThemeRaw {
    name: String,
    style: ThemeStyle,
    colors: ThemeColors,
    metrics: ThemeMetrics,
    glass_opacity: Option<f32>,
    glass_matte: Option<f32>,
}

impl Default for ThemeRaw {
    fn default() -> Self {
        let base = Theme::default();
        Self {
            name: base.name,
            style: base.style,
            colors: base.colors,
            metrics: base.metrics,
            glass_opacity: None,
            glass_matte: None,
        }
    }
}

impl<'de> Deserialize<'de> for Theme {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = ThemeRaw::deserialize(deserializer)?;
        let style = raw.style;
        Ok(Self {
            name: raw.name,
            style,
            colors: raw.colors,
            metrics: raw.metrics,
            glass_opacity: raw
                .glass_opacity
                .unwrap_or_else(|| style.default_glass_opacity()),
            glass_matte: raw
                .glass_matte
                .unwrap_or_else(|| style.default_glass_matte()),
        })
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            name: "Tamuco Slate".to_string(),
            style: ThemeStyle::Calm,
            colors: ThemeColors::default(),
            metrics: ThemeMetrics::default(),
            glass_opacity: ThemeStyle::Calm.default_glass_opacity(),
            glass_matte: ThemeStyle::Calm.default_glass_matte(),
        }
    }
}

impl Theme {
    /// Returns a copy with all metrics scaled by `factor` (1.0 = no-op).
    /// Backed by the `appearance.ui_scale` config setting.
    #[cfg(any(feature = "desktop", feature = "mobile"))]
    pub fn scaled(mut self, factor: f32) -> Self {
        self.metrics.scale_by(factor);
        self
    }

    /// Loads `<dir>/<name>.json`, creating the default theme when needed.
    pub fn load_or_create(dir: impl AsRef<Path>, requested_name: &str) -> (Self, Vec<String>) {
        let dir = dir.as_ref();
        let mut warnings = Vec::new();

        if let Err(err) = fs::create_dir_all(dir) {
            warnings.push(format!("failed to create themes directory: {err}"));
            return (Self::default(), warnings);
        }

        let requested_name = sanitize_file_stem(requested_name);
        let default_path = dir.join(format!("{DEFAULT_THEME_NAME}.json"));

        if !default_path.exists() {
            if let Err(err) = save_json_atomic(&default_path, &Self::default()) {
                warnings.push(format!("failed to create default theme: {err}"));
            }
        }

        let requested_path = dir.join(format!("{requested_name}.json"));
        let path = if requested_path.exists() {
            requested_path
        } else {
            if requested_name != DEFAULT_THEME_NAME {
                warnings.push(format!(
                    "theme '{requested_name}' not found in {}; using default",
                    dir.display()
                ));
            }
            default_path
        };

        let raw = match fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) => {
                warnings.push(format!("failed to read theme {}: {err}", path.display()));
                return (Self::default(), warnings);
            }
        };

        let raw_value: Option<serde_json::Value> = serde_json::from_str(&raw).ok();

        match serde_json::from_str::<Self>(&raw) {
            Ok(mut theme) => {
                if let Some(value) = raw_value.as_ref() {
                    // The stock default auto-created by earlier releases is
                    // migrated once to the v2 default; customized legacy themes
                    // keep their colors (with derived v2 tokens).
                    if is_legacy_stock_theme(value) {
                        let migrated = Self::default();
                        match save_json_atomic(&path, &migrated) {
                            Ok(()) => warnings.push(format!(
                                "migrated legacy stock theme {} to the built-in default",
                                path.display()
                            )),
                            Err(err) => warnings.push(format!(
                                "failed to save migrated theme {}: {err}",
                                path.display()
                            )),
                        }
                        return (migrated, warnings);
                    }
                    // An unknown style already fell back to `Calm` while
                    // parsing; tell the user instead of failing the load.
                    if let Some(style) = value.get("style").and_then(|style| style.as_str())
                        && ThemeStyle::from_id(style).is_none()
                    {
                        warnings.push(format!(
                            "theme style '{style}' is unknown; using '{}'",
                            ThemeStyle::Calm.id()
                        ));
                    }
                }
                theme.normalize(&mut warnings);
                (theme, warnings)
            }
            Err(err) => {
                warnings.push(format!(
                    "failed to parse theme {}: {err}; using built-in theme",
                    path.display()
                ));
                (Self::default(), warnings)
            }
        }
    }

    fn normalize(&mut self, warnings: &mut Vec<String>) {
        self.metrics.normalize();
        self.glass_opacity = if self.glass_opacity.is_finite() {
            self.glass_opacity
                .clamp(GLASS_OPACITY_MIN, GLASS_OPACITY_MAX)
        } else {
            self.style.default_glass_opacity()
        };
        self.glass_matte = if self.glass_matte.is_finite() {
            self.glass_matte.clamp(0.0, 1.0)
        } else {
            self.style.default_glass_matte()
        };

        for (field, color) in self.colors.entries() {
            if !color.is_valid() {
                warnings.push(format!(
                    "theme color '{field}' is not valid hex: '{}'",
                    color.as_str()
                ));
            }
        }
    }

    /// Whether the theme uses the translucent "Glass" surfaces.
    pub fn is_glass(&self) -> bool {
        matches!(self.style, ThemeStyle::Glass)
    }

    /// Whether the theme uses the dense, high-contrast "Compact" metrics.
    pub fn is_compact(&self) -> bool {
        matches!(self.style, ThemeStyle::Compact)
    }

    /// Opacity factor applied to panel/overlay surfaces. Glass uses the
    /// user-adjustable `glass_opacity`; Calm and Compact are opaque.
    pub fn surface_alpha(&self) -> f32 {
        if self.is_glass() {
            self.glass_opacity
                .clamp(GLASS_OPACITY_MIN, GLASS_OPACITY_MAX)
        } else {
            1.0
        }
    }

    /// Frosted-glass amount (`0.0..=1.0`). Non-Glass styles are neutral (0.0).
    pub fn matte(&self) -> f32 {
        if self.is_glass() {
            self.glass_matte.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Milky frost color the matte tint mixes toward: near-white for dark
    /// themes, a cool light haze for light themes.
    pub fn frost(&self) -> Rgba {
        const DARK_FROST: Rgba = Rgba {
            r: 0.94,
            g: 0.96,
            b: 1.0,
            a: 1.0,
        };
        const LIGHT_FROST: Rgba = Rgba {
            r: 0.90,
            g: 0.93,
            b: 0.98,
            a: 1.0,
        };
        if self.colors.is_dark() {
            DARK_FROST
        } else {
            LIGHT_FROST
        }
    }

    /// Applies the Glass matte tint to `color`: mixes toward [`Theme::frost`]
    /// by `matte * GLASS_FROST_MIX`, keeping `color`'s alpha. No-op for
    /// non-Glass styles or matte = 0.
    fn frosted(&self, color: Rgba) -> Rgba {
        let matte = self.matte();
        if matte <= 0.0 {
            return color;
        }
        let mut frost = self.frost();
        frost.a = color.a;
        mix(color, frost, matte * GLASS_FROST_MIX)
    }

    /// Background of cards, dialogs and popups. Uses `colors.surface`, tinted
    /// by the Glass matte and painted with the surface opacity (translucent in
    /// Glass per `glass_opacity`, opaque in Calm and Compact).
    pub fn panel_bg(&self) -> Rgba {
        let surface = self.frosted(self.colors.surface.rgba());
        let alpha = self.surface_alpha();
        if alpha >= 1.0 {
            surface
        } else {
            Rgba {
                a: (surface.a * alpha).clamp(0.0, 1.0),
                ..surface
            }
        }
    }

    /// Secondary/inset surface (`colors.surface_alt`) with the Glass matte
    /// tint. Its own token alpha is kept: chips and inset tiles stay readable
    /// on the translucent panel.
    pub fn surface_alt(&self) -> Rgba {
        self.frosted(self.colors.surface_alt.rgba())
    }

    /// Modal scrim color. `colors.overlay_scrim` already carries its alpha;
    /// Glass dims less the more transparent the panels are (at opacity 0.80
    /// the scrim is scaled by 0.92, as before), Compact dims slightly more.
    pub fn overlay(&self) -> Rgba {
        let scrim = self.colors.overlay_scrim.rgba();
        match self.style {
            ThemeStyle::Calm => scrim,
            ThemeStyle::Glass => Rgba {
                a: (scrim.a * (0.60 + 0.40 * self.surface_alpha())).clamp(0.0, 1.0),
                ..scrim
            },
            ThemeStyle::Compact => Rgba {
                a: (scrim.a + 0.08).clamp(0.0, 1.0),
                ..scrim
            },
        }
    }

    /// Card/control outline color: the `border` token in Calm, mixed toward
    /// the primary text color for lighter edges in Glass and harder contrast
    /// in Compact. The Glass matte adds a lighter sheen (mix toward
    /// [`Theme::frost`]) and raises a translucent border's alpha.
    pub fn border(&self) -> Rgba {
        let border = self.colors.border.rgba();
        let text = self.colors.text_primary.rgba();
        match self.style {
            ThemeStyle::Calm => border,
            ThemeStyle::Compact => mix(border, text, 0.50),
            ThemeStyle::Glass => {
                let base = mix(border, text, 0.30);
                let matte = self.matte();
                if matte <= 0.0 {
                    return base;
                }
                let mut sheen = self.frost();
                sheen.a = base.a;
                let lit = mix(base, sheen, matte * 0.35);
                Rgba {
                    a: (lit.a + matte * 0.20).clamp(0.0, 1.0),
                    ..lit
                }
            }
        }
    }

    /// Depth/shadow token color (already includes the theme's alpha). The
    /// Glass matte softens it (less harsh contrast).
    pub fn shadow(&self) -> Rgba {
        let shadow = self.colors.shadow.rgba();
        let matte = self.matte();
        if matte <= 0.0 {
            shadow
        } else {
            Rgba {
                a: (shadow.a * (1.0 - 0.40 * matte)).clamp(0.0, 1.0),
                ..shadow
            }
        }
    }

    /// Panel/card corner radius (already scaled by `ui_scale` when the theme
    /// was scaled).
    pub fn radius(&self) -> f32 {
        self.metrics.corner_radius
    }

    /// Corner radius for controls: buttons, fields, chips.
    pub fn control_radius(&self) -> f32 {
        (self.metrics.corner_radius * 0.75)
            .min(self.metrics.control_height * 0.5)
            .max(0.0)
    }

    /// Standard control height (buttons, fields, segmented rows). Derived from
    /// `metrics.control_height`, so it follows `ui_scale` and the style.
    pub fn control_height(&self) -> f32 {
        self.metrics.control_height.max(20.0)
    }

    /// Focus outline color (`colors.focus_ring`).
    pub fn focus_ring(&self) -> Rgba {
        self.colors.focus_ring.rgba()
    }

    /// Applies `style`. Colors are always preserved. The style-owned metric
    /// defaults ([`ThemeStyle::metrics`]) are installed only when the current
    /// metrics still match the previous style's defaults or the new style's
    /// defaults; metrics the user customized (editor sliders) stay as they
    /// are, so switching style never throws away manual sizing.
    ///
    /// The glass parameters follow the style: switching to Glass installs its
    /// defaults (opacity 0.80, matte 0.50), switching to Calm/Compact
    /// neutralizes them (opacity 1.0, matte 0.0). Re-applying Glass to an
    /// already-Glass theme keeps the user's slider values.
    pub fn apply_style(&mut self, style: ThemeStyle) {
        let previous_style = self.style;
        let previous_defaults = previous_style.metrics();
        let next_defaults = style.metrics();
        let customized = self.metrics != previous_defaults && self.metrics != next_defaults;
        let glass_changed = style != ThemeStyle::Glass || previous_style != ThemeStyle::Glass;
        self.style = style;
        if !customized {
            self.metrics = next_defaults;
        }
        if glass_changed {
            self.glass_opacity = style.default_glass_opacity();
            self.glass_matte = style.default_glass_matte();
        }
    }

    /// Recolors the whole accent family and own-message bubble with `choice`,
    /// keeping the theme's dark/light polarity.
    pub fn apply_accent(&mut self, choice: AccentChoice) {
        self.colors.apply_accent(choice);
    }

    /// Applies a preset palette and keeps the currently selected style (its
    /// metric defaults are reinstalled on top of the preset).
    pub fn apply_preset(&mut self, preset: ThemePreset) {
        let style = self.style;
        let mut next = preset.theme();
        next.apply_style(style);
        *self = next;
    }
}

/// Name of the theme file the first releases auto-created.
const LEGACY_STOCK_NAME: &str = "Tamuco Dark";

/// Exact palette of the auto-created theme of earlier releases, with its
/// default `message_own` / `message_other` values (files that omitted them
/// parsed to these defaults). Used only to recognize the stock file so it can
/// be migrated; any customized value keeps the user's file untouched.
const LEGACY_STOCK_PALETTE: [(&str, &str); 19] = [
    ("window_background", "#313338"),
    ("top_bar", "#1e1f22"),
    ("rail", "#1e1f22"),
    ("chat_list", "#2b2d31"),
    ("chat", "#313338"),
    ("input", "#383a40"),
    ("message_own", "#3b82f6"),
    ("message_other", "#383a40"),
    ("text_primary", "#f2f3f5"),
    ("text_secondary", "#b5bac1"),
    ("text_muted", "#949ba4"),
    ("accent", "#5865f2"),
    ("accent_hover", "#4752c4"),
    ("hover", "#35373c"),
    ("selected", "#404249"),
    ("divider", "#26272b"),
    ("danger", "#da373c"),
    ("success", "#23a55a"),
    ("warning", "#f0b232"),
];

/// Legacy default metrics of the auto-created theme. `control_height`
/// arrived in v2; old files did not have it (it parsed to its default).
const LEGACY_STOCK_METRICS: [(&str, f32); 11] = [
    ("top_bar_height", 36.0),
    ("chat_header_height", 52.0),
    ("status_bar_height", 24.0),
    ("message_input_height", 44.0),
    ("spacing", 10.0),
    ("small_spacing", 6.0),
    ("corner_radius", 8.0),
    ("font_size", 14.0),
    ("small_font_size", 12.0),
    ("title_font_size", 16.0),
    ("avatar_size", 40.0),
];

/// Default `control_height` the old files implicitly had.
const LEGACY_DEFAULT_CONTROL_HEIGHT: f32 = 34.0;

/// Whether a parsed theme file is the stock legacy default (no `style`, name
/// "Tamuco Dark", every color equal to the old default palette, every metric
/// left at its old default). A v2 token or any customized color or metric
/// makes this `false`, so customized legacy themes are never overwritten.
fn is_legacy_stock_theme(value: &serde_json::Value) -> bool {
    if value.get("style").is_some() {
        return false;
    }
    if value.get("name").and_then(|name| name.as_str()) != Some(LEGACY_STOCK_NAME) {
        return false;
    }
    let Some(colors) = value.get("colors").and_then(|colors| colors.as_object()) else {
        return false;
    };
    for (key, raw) in colors {
        let Some((_, stock)) = LEGACY_STOCK_PALETTE.iter().find(|(name, _)| *name == key) else {
            // A v2 token (surface, border, ...) means the file is not stock.
            return false;
        };
        let (Some(color), Some(stock_color)) = (
            raw.as_str().and_then(parse_hex_color),
            parse_hex_color(stock),
        ) else {
            return false;
        };
        if color != stock_color {
            return false;
        }
    }
    if let Some(metrics) = value.get("metrics") {
        let Some(metrics) = metrics.as_object() else {
            return false;
        };
        for (key, raw) in metrics {
            let expected = if key == "control_height" {
                Some(LEGACY_DEFAULT_CONTROL_HEIGHT)
            } else {
                LEGACY_STOCK_METRICS
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| *value)
            };
            let Some(expected) = expected else {
                return false;
            };
            let Some(actual) = raw.as_f64() else {
                return false;
            };
            if (actual as f32 - expected).abs() > 1e-3 {
                return false;
            }
        }
    }
    true
}

/// Default palette: "Tamuco Slate".
///
/// # Why these values
///
/// * **Surfaces** are a cool grey-blue ramp (`#12151a` window up to `#242b37`
///   cards) with a blue hue around 215° and low saturation. It keeps the
///   separation of a chat UI without the saturated Discord blue.
/// * **Accent** `#6d8fb3` is a muted grey-blue: luminance ~0.27, so dark ink
///   `#0e1620` on it reaches ~5:1, and its darker own-message bubble `#3c5a7d`
///   carries `#f2f6fb` text at ~6.5:1.
/// * **Text** hierarchy: `#e8edf4` (primary) / `#b6c0cd` (secondary) /
///   `#8794a5` (muted). Muted stays above ~5:1 on `chat` and `surface`.
/// * **Status colors** are desaturated enough to sit on dark cards while
///   keeping ~4.5:1 against their soft backgrounds.
/// * `overlay_scrim` is a dark blue-black at ~70% so modal panels keep their
///   edges visible; `shadow` is a translucent black for depth.
impl Default for ThemeColors {
    fn default() -> Self {
        Self {
            window_background: HexColor::new("#12151a"),
            top_bar: HexColor::new("#171b22"),
            rail: HexColor::new("#151920"),
            chat_list: HexColor::new("#1a1f27"),
            chat: HexColor::new("#1d222b"),
            input: HexColor::new("#141920"),
            surface: HexColor::new("#242b37"),
            surface_alt: HexColor::new("#1f2530"),
            message_own: HexColor::new("#3c5a7d"),
            message_other: HexColor::new("#262e3a"),
            message_own_text: HexColor::new("#f2f6fb"),
            text_primary: HexColor::new("#e8edf4"),
            text_secondary: HexColor::new("#b6c0cd"),
            text_muted: HexColor::new("#8794a5"),
            on_accent: HexColor::new("#0e1620"),
            accent: HexColor::new("#6d8fb3"),
            accent_hover: HexColor::new("#82a2c4"),
            accent_pressed: HexColor::new("#5c7ba0"),
            accent_soft: HexColor::new("#263444"),
            focus_ring: HexColor::new("#8fb0d4"),
            hover: HexColor::new("#252c38"),
            selected: HexColor::new("#2b3442"),
            divider: HexColor::new("#262d38"),
            border: HexColor::new("#333d4c"),
            danger: HexColor::new("#e0686e"),
            danger_soft: HexColor::new("#3a2429"),
            success: HexColor::new("#58b98a"),
            success_soft: HexColor::new("#1e342c"),
            warning: HexColor::new("#e0b15b"),
            warning_soft: HexColor::new("#3a3220"),
            overlay_scrim: HexColor::new("#05070bb3"),
            shadow: HexColor::new("#00000080"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(from = "ThemeColorsRaw")]
pub struct ThemeColors {
    pub window_background: HexColor,
    pub top_bar: HexColor,
    pub rail: HexColor,
    pub chat_list: HexColor,
    pub chat: HexColor,
    pub input: HexColor,
    pub message_own: HexColor,
    pub message_other: HexColor,
    pub text_primary: HexColor,
    pub text_secondary: HexColor,
    pub text_muted: HexColor,
    pub accent: HexColor,
    pub accent_hover: HexColor,
    pub hover: HexColor,
    pub selected: HexColor,
    pub divider: HexColor,
    pub danger: HexColor,
    pub success: HexColor,
    pub warning: HexColor,
    // --- v2 semantic tokens ---
    /// Elevated card/dialog/popup background.
    pub surface: HexColor,
    /// Inset or secondary surface (chips, nested cards, inputs on cards).
    pub surface_alt: HexColor,
    /// Default card/control border.
    pub border: HexColor,
    /// Accent while pressed.
    pub accent_pressed: HexColor,
    /// Tinted accent background for selections, chips and soft badges.
    pub accent_soft: HexColor,
    /// Text and icons painted on an accent fill.
    pub on_accent: HexColor,
    /// Text painted on an own-message bubble.
    pub message_own_text: HexColor,
    /// Modal scrim color (includes its alpha).
    pub overlay_scrim: HexColor,
    /// Focus outline around keyboard-focused controls.
    pub focus_ring: HexColor,
    /// Tinted background behind danger text/badges.
    pub danger_soft: HexColor,
    /// Tinted background behind success text/badges.
    pub success_soft: HexColor,
    /// Tinted background behind warning text/badges.
    pub warning_soft: HexColor,
    /// Depth/shadow token color.
    pub shadow: HexColor,
}

/// Deserialization helper: old theme files have neither the v2 tokens nor the
/// style. Missing v2 tokens are derived from the colors the file does have, so
/// a legacy light theme still gets light cards and borders.
#[derive(Deserialize)]
#[serde(default)]
struct ThemeColorsRaw {
    window_background: HexColor,
    top_bar: HexColor,
    rail: HexColor,
    chat_list: HexColor,
    chat: HexColor,
    input: HexColor,
    message_own: HexColor,
    message_other: HexColor,
    text_primary: HexColor,
    text_secondary: HexColor,
    text_muted: HexColor,
    accent: HexColor,
    accent_hover: HexColor,
    hover: HexColor,
    selected: HexColor,
    divider: HexColor,
    danger: HexColor,
    success: HexColor,
    warning: HexColor,
    surface: Option<HexColor>,
    surface_alt: Option<HexColor>,
    border: Option<HexColor>,
    accent_pressed: Option<HexColor>,
    accent_soft: Option<HexColor>,
    on_accent: Option<HexColor>,
    message_own_text: Option<HexColor>,
    overlay_scrim: Option<HexColor>,
    focus_ring: Option<HexColor>,
    danger_soft: Option<HexColor>,
    success_soft: Option<HexColor>,
    warning_soft: Option<HexColor>,
    shadow: Option<HexColor>,
}

impl Default for ThemeColorsRaw {
    fn default() -> Self {
        let d = ThemeColors::default();
        // Legacy tokens missing from a file fall back to the v2 defaults; the
        // v2 tokens stay `None` so they can be derived from the file's colors.
        Self {
            window_background: d.window_background,
            top_bar: d.top_bar,
            rail: d.rail,
            chat_list: d.chat_list,
            chat: d.chat,
            input: d.input,
            message_own: d.message_own,
            message_other: d.message_other,
            text_primary: d.text_primary,
            text_secondary: d.text_secondary,
            text_muted: d.text_muted,
            accent: d.accent,
            accent_hover: d.accent_hover,
            hover: d.hover,
            selected: d.selected,
            divider: d.divider,
            danger: d.danger,
            success: d.success,
            warning: d.warning,
            surface: None,
            surface_alt: None,
            border: None,
            accent_pressed: None,
            accent_soft: None,
            on_accent: None,
            message_own_text: None,
            overlay_scrim: None,
            focus_ring: None,
            danger_soft: None,
            success_soft: None,
            warning_soft: None,
            shadow: None,
        }
    }
}

impl From<ThemeColorsRaw> for ThemeColors {
    fn from(raw: ThemeColorsRaw) -> Self {
        let defaults = ThemeColors::default();
        // Which tokens the file did not carry; read before the options move
        // into the struct below.
        let has = |value: &Option<HexColor>| value.is_some();
        let filled = ThemeColorsPresence {
            surface: has(&raw.surface),
            surface_alt: has(&raw.surface_alt),
            border: has(&raw.border),
            accent_pressed: has(&raw.accent_pressed),
            accent_soft: has(&raw.accent_soft),
            on_accent: has(&raw.on_accent),
            message_own_text: has(&raw.message_own_text),
            overlay_scrim: has(&raw.overlay_scrim),
            focus_ring: has(&raw.focus_ring),
            danger_soft: has(&raw.danger_soft),
            success_soft: has(&raw.success_soft),
            warning_soft: has(&raw.warning_soft),
            shadow: has(&raw.shadow),
        };
        let mut colors = ThemeColors {
            window_background: raw.window_background,
            top_bar: raw.top_bar,
            rail: raw.rail,
            chat_list: raw.chat_list,
            chat: raw.chat,
            input: raw.input,
            message_own: raw.message_own,
            message_other: raw.message_other,
            text_primary: raw.text_primary,
            text_secondary: raw.text_secondary,
            text_muted: raw.text_muted,
            accent: raw.accent,
            accent_hover: raw.accent_hover,
            hover: raw.hover,
            selected: raw.selected,
            divider: raw.divider,
            danger: raw.danger,
            success: raw.success,
            warning: raw.warning,
            surface: raw.surface.unwrap_or_else(|| defaults.surface.clone()),
            surface_alt: raw
                .surface_alt
                .unwrap_or_else(|| defaults.surface_alt.clone()),
            border: raw.border.unwrap_or_else(|| defaults.border.clone()),
            accent_pressed: raw
                .accent_pressed
                .unwrap_or_else(|| defaults.accent_pressed.clone()),
            accent_soft: raw
                .accent_soft
                .unwrap_or_else(|| defaults.accent_soft.clone()),
            on_accent: raw.on_accent.unwrap_or_else(|| defaults.on_accent.clone()),
            message_own_text: raw
                .message_own_text
                .unwrap_or_else(|| defaults.message_own_text.clone()),
            overlay_scrim: raw
                .overlay_scrim
                .unwrap_or_else(|| defaults.overlay_scrim.clone()),
            focus_ring: raw
                .focus_ring
                .unwrap_or_else(|| defaults.focus_ring.clone()),
            danger_soft: raw
                .danger_soft
                .unwrap_or_else(|| defaults.danger_soft.clone()),
            success_soft: raw
                .success_soft
                .unwrap_or_else(|| defaults.success_soft.clone()),
            warning_soft: raw
                .warning_soft
                .unwrap_or_else(|| defaults.warning_soft.clone()),
            shadow: raw.shadow.unwrap_or_else(|| defaults.shadow.clone()),
        };

        // Derive every token the file did not carry from the colors it did.
        if !filled.surface {
            colors.surface = derived(mix(
                colors.chat_list.rgba(),
                colors.text_primary.rgba(),
                0.06,
            ));
        }
        if !filled.surface_alt {
            colors.surface_alt = derived(mix(colors.chat_list.rgba(), colors.chat.rgba(), 0.5));
        }
        if !filled.border {
            colors.border = derived(mix(colors.divider.rgba(), colors.text_primary.rgba(), 0.25));
        }
        if !filled.accent_pressed {
            colors.accent_pressed = derived(mix(
                colors.accent.rgba(),
                colors.window_background.rgba(),
                0.25,
            ));
        }
        if !filled.accent_soft {
            colors.accent_soft = derived(mix(colors.chat.rgba(), colors.accent.rgba(), 0.22));
        }
        if !filled.on_accent {
            colors.on_accent = derived(readable_on(colors.accent.rgba()));
        }
        if !filled.message_own_text {
            colors.message_own_text = derived(readable_on(colors.message_own.rgba()));
        }
        if !filled.overlay_scrim {
            colors.overlay_scrim = HexColor::new("#00000099");
        }
        if !filled.focus_ring {
            colors.focus_ring =
                derived(mix(colors.accent.rgba(), colors.text_primary.rgba(), 0.35));
        }
        if !filled.danger_soft {
            colors.danger_soft = derived(mix(colors.chat.rgba(), colors.danger.rgba(), 0.18));
        }
        if !filled.success_soft {
            colors.success_soft = derived(mix(colors.chat.rgba(), colors.success.rgba(), 0.18));
        }
        if !filled.warning_soft {
            colors.warning_soft = derived(mix(colors.chat.rgba(), colors.warning.rgba(), 0.18));
        }
        if !filled.shadow {
            colors.shadow = HexColor::new("#00000080");
        }

        colors
    }
}

/// Which of the v2 tokens a legacy theme file actually carried.
struct ThemeColorsPresence {
    surface: bool,
    surface_alt: bool,
    border: bool,
    accent_pressed: bool,
    accent_soft: bool,
    on_accent: bool,
    message_own_text: bool,
    overlay_scrim: bool,
    focus_ring: bool,
    danger_soft: bool,
    success_soft: bool,
    warning_soft: bool,
    shadow: bool,
}

/// Color groups of the theme editor, in the exact order of
/// [`ThemeColors::entries`]. Each group is `(Russian group title, field keys)`.
pub const COLOR_GROUPS: [(&str, &[&str]); 5] = [
    (
        "Поверхности",
        &[
            "window_background",
            "top_bar",
            "rail",
            "chat_list",
            "chat",
            "input",
            "surface",
            "surface_alt",
        ],
    ),
    (
        "Текст",
        &[
            "text_primary",
            "text_secondary",
            "text_muted",
            "on_accent",
            "message_own_text",
        ],
    ),
    (
        "Акценты",
        &[
            "accent",
            "accent_hover",
            "accent_pressed",
            "accent_soft",
            "focus_ring",
            "hover",
            "selected",
            "divider",
            "border",
        ],
    ),
    ("Сообщения", &["message_own", "message_other"]),
    (
        "Статусы",
        &[
            "danger",
            "success",
            "warning",
            "danger_soft",
            "success_soft",
            "warning_soft",
            "overlay_scrim",
            "shadow",
        ],
    ),
];

impl ThemeColors {
    /// Field names and values in the order used by the theme editor. The
    /// order is grouped by role (see [`COLOR_GROUPS`]) and the first six keep
    /// the historical leading order.
    pub fn entries(&self) -> [(&'static str, &HexColor); 32] {
        [
            ("window_background", &self.window_background),
            ("top_bar", &self.top_bar),
            ("rail", &self.rail),
            ("chat_list", &self.chat_list),
            ("chat", &self.chat),
            ("input", &self.input),
            ("surface", &self.surface),
            ("surface_alt", &self.surface_alt),
            ("text_primary", &self.text_primary),
            ("text_secondary", &self.text_secondary),
            ("text_muted", &self.text_muted),
            ("on_accent", &self.on_accent),
            ("message_own_text", &self.message_own_text),
            ("accent", &self.accent),
            ("accent_hover", &self.accent_hover),
            ("accent_pressed", &self.accent_pressed),
            ("accent_soft", &self.accent_soft),
            ("focus_ring", &self.focus_ring),
            ("hover", &self.hover),
            ("selected", &self.selected),
            ("divider", &self.divider),
            ("border", &self.border),
            ("message_own", &self.message_own),
            ("message_other", &self.message_other),
            ("danger", &self.danger),
            ("success", &self.success),
            ("warning", &self.warning),
            ("danger_soft", &self.danger_soft),
            ("success_soft", &self.success_soft),
            ("warning_soft", &self.warning_soft),
            ("overlay_scrim", &self.overlay_scrim),
            ("shadow", &self.shadow),
        ]
    }

    /// Parsed color values in the order of [`ThemeColors::entries`]. Two
    /// themes painted identically compare equal here even when one stores
    /// `#rrggbb` and the other the normalized `#rrggbbaa`.
    pub fn rgba_values(&self) -> [Rgba; 32] {
        self.entries().map(|(_, color)| color.rgba())
    }

    /// Whether two palettes paint the same colors (parsed comparison, so hex
    /// spelling such as `#rrggbb` vs `#rrggbbaa` does not matter).
    pub fn same_colors(&self, other: &ThemeColors) -> bool {
        self.rgba_values() == other.rgba_values()
    }

    /// Mutable color slot matching the order of [`ThemeColors::entries`].
    pub fn color_mut(&mut self, index: usize) -> Option<&mut HexColor> {
        Some(match index {
            0 => &mut self.window_background,
            1 => &mut self.top_bar,
            2 => &mut self.rail,
            3 => &mut self.chat_list,
            4 => &mut self.chat,
            5 => &mut self.input,
            6 => &mut self.surface,
            7 => &mut self.surface_alt,
            8 => &mut self.text_primary,
            9 => &mut self.text_secondary,
            10 => &mut self.text_muted,
            11 => &mut self.on_accent,
            12 => &mut self.message_own_text,
            13 => &mut self.accent,
            14 => &mut self.accent_hover,
            15 => &mut self.accent_pressed,
            16 => &mut self.accent_soft,
            17 => &mut self.focus_ring,
            18 => &mut self.hover,
            19 => &mut self.selected,
            20 => &mut self.divider,
            21 => &mut self.border,
            22 => &mut self.message_own,
            23 => &mut self.message_other,
            24 => &mut self.danger,
            25 => &mut self.success,
            26 => &mut self.warning,
            27 => &mut self.danger_soft,
            28 => &mut self.success_soft,
            29 => &mut self.warning_soft,
            30 => &mut self.overlay_scrim,
            31 => &mut self.shadow,
            _ => return None,
        })
    }

    /// Whether the theme is dark, judged by the luminance of `chat`.
    pub fn is_dark(&self) -> bool {
        relative_luminance(self.chat.rgba()) < 0.4
    }

    /// Applies an accent palette, picking its dark or light variant from
    /// [`ThemeColors::is_dark`]. Updates `accent`, `accent_hover`,
    /// `accent_pressed`, `accent_soft`, `on_accent`, `focus_ring`,
    /// `message_own` and `message_own_text` together.
    pub fn apply_accent(&mut self, choice: AccentChoice) {
        let palette = choice.palette(!self.is_dark());
        self.accent = HexColor::new(palette.accent);
        self.accent_hover = HexColor::new(palette.hover);
        self.accent_pressed = HexColor::new(palette.pressed);
        self.accent_soft = HexColor::new(palette.soft);
        self.on_accent = HexColor::new(palette.on_accent);
        self.focus_ring = HexColor::new(palette.focus);
        self.message_own = HexColor::new(palette.own);
        self.message_own_text = HexColor::new(palette.own_text);
    }

    /// Whether the current `accent` matches `choice`'s accent for this theme's
    /// polarity.
    pub fn has_accent(&self, choice: AccentChoice) -> bool {
        let palette = choice.palette(!self.is_dark());
        self.accent.rgba() == parse_hex_color(palette.accent).unwrap_or(FALLBACK_COLOR)
    }
}

/// Russian label of one color token, shown in the theme editor. Keys follow
/// [`ThemeColors::entries`].
pub fn color_label(key: &str) -> &'static str {
    match key {
        "window_background" => "Фон окна",
        "top_bar" => "Верхняя панель",
        "rail" => "Панель серверов",
        "chat_list" => "Список чатов",
        "chat" => "Фон чата",
        "input" => "Поле ввода",
        "surface" => "Карточки и панели",
        "surface_alt" => "Вложенные поверхности",
        "text_primary" => "Основной текст",
        "text_secondary" => "Вторичный текст",
        "text_muted" => "Приглушённый текст",
        "on_accent" => "Текст на акценте",
        "message_own_text" => "Текст своих сообщений",
        "accent" => "Акцент",
        "accent_hover" => "Акцент при наведении",
        "accent_pressed" => "Акцент при нажатии",
        "accent_soft" => "Мягкий акцент",
        "focus_ring" => "Обводка фокуса",
        "hover" => "Подсветка наведения",
        "selected" => "Фон выделения",
        "divider" => "Разделитель",
        "border" => "Граница",
        "message_own" => "Свои сообщения",
        "message_other" => "Чужие сообщения",
        "danger" => "Ошибка",
        "success" => "Успех",
        "warning" => "Предупреждение",
        "danger_soft" => "Ошибка (фон)",
        "success_soft" => "Успех (фон)",
        "warning_soft" => "Предупреждение (фон)",
        "overlay_scrim" => "Затемнение фона",
        "shadow" => "Тень",
        _ => "Цвет",
    }
}

/// Index of a color field inside [`ThemeColors::entries`].
pub fn color_index(key: &str) -> Option<usize> {
    COLOR_GROUPS
        .iter()
        .flat_map(|(_, keys)| keys.iter())
        .position(|candidate| *candidate == key)
}

/// One ready-made theme palette. The accent of each preset matches one
/// [`AccentChoice`], so the accent chips highlight it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemePreset {
    /// Default dark theme: cool slate surfaces, grey-blue accent.
    SlateDark,
    /// Deep navy dark theme with a sky-blue accent.
    Midnight,
    /// Neutral graphite dark theme with a muted teal accent.
    Graphite,
    /// Warm paper light theme with a slate-blue accent.
    PaperLight,
    /// Cool mist light theme with a cool blue accent.
    MistLight,
}

impl ThemePreset {
    /// Every preset in display order (three dark, then two light).
    pub const ALL: [Self; 5] = [
        Self::SlateDark,
        Self::Midnight,
        Self::Graphite,
        Self::PaperLight,
        Self::MistLight,
    ];

    pub fn all() -> [Self; 5] {
        Self::ALL
    }

    /// Stable identifier used for element ids.
    pub fn id(self) -> &'static str {
        match self {
            Self::SlateDark => "slate_dark",
            Self::Midnight => "midnight",
            Self::Graphite => "graphite",
            Self::PaperLight => "paper_light",
            Self::MistLight => "mist_light",
        }
    }

    /// Name stored in the theme file when the preset is applied.
    pub fn theme_name(self) -> &'static str {
        match self {
            Self::SlateDark => "Tamuco Slate",
            Self::Midnight => "Tamuco Midnight",
            Self::Graphite => "Tamuco Graphite",
            Self::PaperLight => "Tamuco Paper",
            Self::MistLight => "Tamuco Mist",
        }
    }

    /// Russian label shown on the preset card.
    pub fn label_ru(self) -> &'static str {
        match self {
            Self::SlateDark => "Сланец",
            Self::Midnight => "Полночь",
            Self::Graphite => "Графит",
            Self::PaperLight => "Бумага",
            Self::MistLight => "Туман",
        }
    }

    /// Russian one-line description of the preset.
    pub fn description_ru(self) -> &'static str {
        match self {
            Self::SlateDark => "Тёмная · холодный серо-синий сланец",
            Self::Midnight => "Тёмная · глубокий синий",
            Self::Graphite => "Тёмная · графит и приглушённая бирюза",
            Self::PaperLight => "Светлая · тёплая бумага",
            Self::MistLight => "Светлая · прохладный туман",
        }
    }

    /// True for the two light presets.
    pub fn is_light(self) -> bool {
        matches!(self, Self::PaperLight | Self::MistLight)
    }

    /// Full color set of this preset.
    pub fn colors(self) -> ThemeColors {
        let accent = match self {
            Self::SlateDark | Self::PaperLight => AccentChoice::Slate.palette(self.is_light()),
            Self::Midnight | Self::MistLight => AccentChoice::Sky.palette(self.is_light()),
            Self::Graphite => AccentChoice::Teal.palette(false),
        };
        match self {
            Self::SlateDark => ThemeColors::default(),
            Self::Midnight => ThemeColors {
                window_background: HexColor::new("#0b1018"),
                top_bar: HexColor::new("#0f1622"),
                rail: HexColor::new("#0c121c"),
                chat_list: HexColor::new("#101a28"),
                chat: HexColor::new("#121d2d"),
                input: HexColor::new("#0c131e"),
                surface: HexColor::new("#172436"),
                surface_alt: HexColor::new("#132030"),
                message_own: HexColor::new(accent.own),
                message_other: HexColor::new("#1a2a3e"),
                message_own_text: HexColor::new(accent.own_text),
                text_primary: HexColor::new("#e6eef8"),
                text_secondary: HexColor::new("#aebdd0"),
                text_muted: HexColor::new("#7e91a8"),
                on_accent: HexColor::new(accent.on_accent),
                accent: HexColor::new(accent.accent),
                accent_hover: HexColor::new(accent.hover),
                accent_pressed: HexColor::new(accent.pressed),
                accent_soft: HexColor::new(accent.soft),
                focus_ring: HexColor::new(accent.focus),
                hover: HexColor::new("#1b2b40"),
                selected: HexColor::new("#223750"),
                divider: HexColor::new("#1c2c41"),
                border: HexColor::new("#2a4059"),
                danger: HexColor::new("#e2686f"),
                danger_soft: HexColor::new("#3a232b"),
                success: HexColor::new("#52b592"),
                success_soft: HexColor::new("#18322e"),
                warning: HexColor::new("#ddb05c"),
                warning_soft: HexColor::new("#372f1d"),
                overlay_scrim: HexColor::new("#04070dbf"),
                shadow: HexColor::new("#00000099"),
            },
            Self::Graphite => ThemeColors {
                window_background: HexColor::new("#131313"),
                top_bar: HexColor::new("#181818"),
                rail: HexColor::new("#151515"),
                chat_list: HexColor::new("#1b1b1b"),
                chat: HexColor::new("#1e1e1e"),
                input: HexColor::new("#151515"),
                surface: HexColor::new("#262626"),
                surface_alt: HexColor::new("#212121"),
                message_own: HexColor::new(accent.own),
                message_other: HexColor::new("#2a2a2a"),
                message_own_text: HexColor::new(accent.own_text),
                text_primary: HexColor::new("#ececec"),
                text_secondary: HexColor::new("#bcbcbc"),
                text_muted: HexColor::new("#8e8e8e"),
                on_accent: HexColor::new(accent.on_accent),
                accent: HexColor::new(accent.accent),
                accent_hover: HexColor::new(accent.hover),
                accent_pressed: HexColor::new(accent.pressed),
                accent_soft: HexColor::new(accent.soft),
                focus_ring: HexColor::new(accent.focus),
                hover: HexColor::new("#2a2a2a"),
                selected: HexColor::new("#333333"),
                divider: HexColor::new("#2c2c2c"),
                border: HexColor::new("#3a3a3a"),
                danger: HexColor::new("#e07070"),
                danger_soft: HexColor::new("#3a2525"),
                success: HexColor::new("#63b878"),
                success_soft: HexColor::new("#1f3226"),
                warning: HexColor::new("#d9ad55"),
                warning_soft: HexColor::new("#372e1e"),
                overlay_scrim: HexColor::new("#000000c0"),
                shadow: HexColor::new("#000000a6"),
            },
            Self::PaperLight => ThemeColors {
                window_background: HexColor::new("#e9e6df"),
                top_bar: HexColor::new("#f3f1ec"),
                rail: HexColor::new("#ece9e2"),
                chat_list: HexColor::new("#f1efe9"),
                chat: HexColor::new("#f7f5f0"),
                input: HexColor::new("#ffffff"),
                surface: HexColor::new("#ffffff"),
                surface_alt: HexColor::new("#f1eee7"),
                message_own: HexColor::new(accent.own),
                message_other: HexColor::new("#ece8df"),
                message_own_text: HexColor::new(accent.own_text),
                text_primary: HexColor::new("#23272e"),
                text_secondary: HexColor::new("#4f5661"),
                text_muted: HexColor::new("#6b7380"),
                on_accent: HexColor::new(accent.on_accent),
                accent: HexColor::new(accent.accent),
                accent_hover: HexColor::new(accent.hover),
                accent_pressed: HexColor::new(accent.pressed),
                accent_soft: HexColor::new(accent.soft),
                focus_ring: HexColor::new(accent.focus),
                hover: HexColor::new("#e9e5dc"),
                selected: HexColor::new("#ded9cd"),
                divider: HexColor::new("#ddd8cc"),
                border: HexColor::new("#cdc6b8"),
                danger: HexColor::new("#b3403f"),
                danger_soft: HexColor::new("#f6dede"),
                success: HexColor::new("#2f7d52"),
                success_soft: HexColor::new("#d9efe0"),
                warning: HexColor::new("#a56a12"),
                warning_soft: HexColor::new("#f6e7c8"),
                overlay_scrim: HexColor::new("#1c2430a6"),
                shadow: HexColor::new("#1c243040"),
            },
            Self::MistLight => ThemeColors {
                window_background: HexColor::new("#dfe5ec"),
                top_bar: HexColor::new("#edf1f5"),
                rail: HexColor::new("#e3e9ef"),
                chat_list: HexColor::new("#e9eef3"),
                chat: HexColor::new("#f4f7fa"),
                input: HexColor::new("#ffffff"),
                surface: HexColor::new("#ffffff"),
                surface_alt: HexColor::new("#eaeff4"),
                message_own: HexColor::new(accent.own),
                message_other: HexColor::new("#e4ebf2"),
                message_own_text: HexColor::new(accent.own_text),
                text_primary: HexColor::new("#1c2430"),
                text_secondary: HexColor::new("#425061"),
                text_muted: HexColor::new("#637183"),
                on_accent: HexColor::new(accent.on_accent),
                accent: HexColor::new(accent.accent),
                accent_hover: HexColor::new(accent.hover),
                accent_pressed: HexColor::new(accent.pressed),
                accent_soft: HexColor::new(accent.soft),
                focus_ring: HexColor::new(accent.focus),
                hover: HexColor::new("#dfe7ef"),
                selected: HexColor::new("#d2dce7"),
                divider: HexColor::new("#cfd8e2"),
                border: HexColor::new("#bfcbd9"),
                danger: HexColor::new("#b23b46"),
                danger_soft: HexColor::new("#f7dde0"),
                success: HexColor::new("#25775a"),
                success_soft: HexColor::new("#d5efe4"),
                warning: HexColor::new("#99660f"),
                warning_soft: HexColor::new("#f6e8c9"),
                overlay_scrim: HexColor::new("#101a27a6"),
                shadow: HexColor::new("#101a2733"),
            },
        }
    }

    /// Full theme of this preset: its colors, the `Calm` style, the default
    /// metrics and the neutral Glass parameters (opacity 1.0, matte 0.0).
    pub fn theme(self) -> Theme {
        Theme {
            name: self.theme_name().to_string(),
            style: ThemeStyle::Calm,
            colors: self.colors(),
            metrics: ThemeMetrics::default(),
            glass_opacity: ThemeStyle::Calm.default_glass_opacity(),
            glass_matte: ThemeStyle::Calm.default_glass_matte(),
        }
    }
}

/// An accent palette: recolors the accent family and the own-message bubble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentChoice {
    /// Default muted grey-blue.
    Slate,
    Teal,
    Violet,
    Rose,
    Amber,
    Green,
    Sky,
}

/// One polarity of an accent palette. All values are hex strings.
#[derive(Clone, Copy)]
pub struct AccentPalette {
    pub accent: &'static str,
    pub hover: &'static str,
    pub pressed: &'static str,
    pub soft: &'static str,
    pub on_accent: &'static str,
    pub focus: &'static str,
    pub own: &'static str,
    pub own_text: &'static str,
}

impl AccentChoice {
    /// Every accent palette in display order (grey-blue first).
    pub const ALL: [Self; 7] = [
        Self::Slate,
        Self::Teal,
        Self::Violet,
        Self::Rose,
        Self::Amber,
        Self::Green,
        Self::Sky,
    ];

    pub fn all() -> [Self; 7] {
        Self::ALL
    }

    /// Stable identifier used for element ids.
    pub fn id(self) -> &'static str {
        match self {
            Self::Slate => "slate",
            Self::Teal => "teal",
            Self::Violet => "violet",
            Self::Rose => "rose",
            Self::Amber => "amber",
            Self::Green => "green",
            Self::Sky => "sky",
        }
    }

    /// Russian label shown on the accent chip.
    pub fn label_ru(self) -> &'static str {
        match self {
            Self::Slate => "Сланец",
            Self::Teal => "Бирюза",
            Self::Violet => "Фиолет",
            Self::Rose => "Роза",
            Self::Amber => "Янтарь",
            Self::Green => "Зелень",
            Self::Sky => "Небо",
        }
    }

    /// Palette for a light theme (`light == true`) or a dark one. Light
    /// variants use darker accents with white `on_accent`/`message_own_text`,
    /// dark variants use mid-tone accents with dark ink on accents and a
    /// darker own-message bubble under near-white text.
    pub fn palette(self, light: bool) -> AccentPalette {
        match (self, light) {
            (Self::Slate, false) => AccentPalette {
                accent: "#6d8fb3",
                hover: "#82a2c4",
                pressed: "#5c7ba0",
                soft: "#263444",
                on_accent: "#0e1620",
                focus: "#8fb0d4",
                own: "#3c5a7d",
                own_text: "#f2f6fb",
            },
            (Self::Slate, true) => AccentPalette {
                accent: "#4a6788",
                hover: "#3f5a78",
                pressed: "#354d68",
                soft: "#dbe4ee",
                on_accent: "#ffffff",
                focus: "#4a6788",
                own: "#3f5a78",
                own_text: "#ffffff",
            },
            (Self::Teal, false) => AccentPalette {
                accent: "#5fb3aa",
                hover: "#75c6bd",
                pressed: "#4b9a92",
                soft: "#1f3a38",
                on_accent: "#07201e",
                focus: "#86d4cb",
                own: "#2f6e68",
                own_text: "#eefaf8",
            },
            (Self::Teal, true) => AccentPalette {
                accent: "#2f7f78",
                hover: "#276b65",
                pressed: "#1f5953",
                soft: "#d3ece8",
                on_accent: "#ffffff",
                focus: "#2f7f78",
                own: "#276b65",
                own_text: "#ffffff",
            },
            (Self::Violet, false) => AccentPalette {
                accent: "#8f86c9",
                hover: "#a49bdc",
                pressed: "#7a70b5",
                soft: "#2e2a47",
                on_accent: "#14112b",
                focus: "#b3aae8",
                own: "#5b5290",
                own_text: "#f3f1fb",
            },
            (Self::Violet, true) => AccentPalette {
                accent: "#6558a8",
                hover: "#574b93",
                pressed: "#483e7d",
                soft: "#e2def5",
                on_accent: "#ffffff",
                focus: "#6558a8",
                own: "#574b93",
                own_text: "#ffffff",
            },
            (Self::Rose, false) => AccentPalette {
                accent: "#cf819a",
                hover: "#de97ad",
                pressed: "#b96b84",
                soft: "#3d2530",
                on_accent: "#2a0f18",
                focus: "#e6a9bc",
                own: "#8c4a62",
                own_text: "#fdf1f5",
            },
            (Self::Rose, true) => AccentPalette {
                accent: "#a8516d",
                hover: "#91445d",
                pressed: "#7a394e",
                soft: "#f6dde5",
                on_accent: "#ffffff",
                focus: "#a8516d",
                own: "#91445d",
                own_text: "#ffffff",
            },
            (Self::Amber, false) => AccentPalette {
                accent: "#d6a45e",
                hover: "#e3b87a",
                pressed: "#bd8c48",
                soft: "#3c3020",
                on_accent: "#2a1b05",
                focus: "#e8c58f",
                own: "#8f6a33",
                own_text: "#fff8ec",
            },
            (Self::Amber, true) => AccentPalette {
                accent: "#9a6a1c",
                hover: "#835a16",
                pressed: "#6c4a12",
                soft: "#f6e8cd",
                on_accent: "#ffffff",
                focus: "#9a6a1c",
                own: "#835a16",
                own_text: "#ffffff",
            },
            (Self::Green, false) => AccentPalette {
                accent: "#7db88a",
                hover: "#93c99e",
                pressed: "#679e73",
                soft: "#22392b",
                on_accent: "#0c2113",
                focus: "#9dd6a8",
                own: "#4d7d5a",
                own_text: "#f0fbf3",
            },
            (Self::Green, true) => AccentPalette {
                accent: "#2f7d4f",
                hover: "#276942",
                pressed: "#1f5536",
                soft: "#d7efe0",
                on_accent: "#ffffff",
                focus: "#2f7d4f",
                own: "#276942",
                own_text: "#ffffff",
            },
            (Self::Sky, false) => AccentPalette {
                accent: "#6fb3d9",
                hover: "#88c3e4",
                pressed: "#5999bf",
                soft: "#1f3445",
                on_accent: "#081d2b",
                focus: "#93d0ee",
                own: "#3e769a",
                own_text: "#eff9ff",
            },
            (Self::Sky, true) => AccentPalette {
                accent: "#2f6f9c",
                hover: "#27608a",
                pressed: "#1f5073",
                soft: "#d7e7f3",
                on_accent: "#ffffff",
                focus: "#2f6f9c",
                own: "#27608a",
                own_text: "#ffffff",
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ThemeMetrics {
    pub top_bar_height: f32,
    /// Height of the chat-list header that holds the account and server
    /// buttons. Taller than the window top bar so the plates have room.
    pub chat_header_height: f32,
    pub status_bar_height: f32,
    pub message_input_height: f32,
    /// Standard control height of the UI kit (buttons, fields, rows).
    pub control_height: f32,
    pub spacing: f32,
    pub small_spacing: f32,
    pub corner_radius: f32,
    pub font_size: f32,
    pub small_font_size: f32,
    pub title_font_size: f32,
    pub avatar_size: f32,
}

impl Default for ThemeMetrics {
    fn default() -> Self {
        Self {
            top_bar_height: 36.0,
            chat_header_height: 52.0,
            status_bar_height: 24.0,
            message_input_height: 44.0,
            control_height: 34.0,
            spacing: 10.0,
            small_spacing: 6.0,
            corner_radius: 10.0,
            font_size: 14.0,
            small_font_size: 12.0,
            title_font_size: 16.0,
            avatar_size: 40.0,
        }
    }
}

impl ThemeMetrics {
    fn normalize(&mut self) {
        self.top_bar_height = self.top_bar_height.clamp(24.0, 96.0);
        self.chat_header_height = self.chat_header_height.clamp(24.0, 120.0);
        self.status_bar_height = self.status_bar_height.clamp(16.0, 64.0);
        self.message_input_height = self.message_input_height.clamp(28.0, 120.0);
        self.control_height = self.control_height.clamp(20.0, 64.0);
        self.spacing = self.spacing.clamp(2.0, 32.0);
        self.small_spacing = self.small_spacing.clamp(1.0, 24.0);
        self.corner_radius = self.corner_radius.clamp(0.0, 32.0);
        self.font_size = self.font_size.clamp(10.0, 28.0);
        self.small_font_size = self.small_font_size.clamp(8.0, 22.0);
        self.title_font_size = self.title_font_size.clamp(12.0, 40.0);
        self.avatar_size = self.avatar_size.clamp(20.0, 96.0);
    }

    /// Scales every metric for a larger or smaller interface. Used by the
    /// `appearance.ui_scale` config on all platforms.
    fn scale_by(&mut self, factor: f32) {
        let factor = factor.clamp(0.5, 3.0);
        if (factor - 1.0).abs() < f32::EPSILON {
            return;
        }
        self.top_bar_height = (self.top_bar_height * factor).round();
        self.chat_header_height = (self.chat_header_height * factor).round();
        self.message_input_height = (self.message_input_height * factor).round();
        self.control_height = (self.control_height * factor).round();
        self.spacing = (self.spacing * factor).round();
        self.small_spacing = (self.small_spacing * factor).round();
        self.corner_radius = (self.corner_radius * factor).round();
        self.font_size = (self.font_size * factor).round();
        self.small_font_size = (self.small_font_size * factor).round();
        self.title_font_size = (self.title_font_size * factor).round();
        self.avatar_size = (self.avatar_size * factor).round();
        self.normalize();
    }
}

/// Shown when a theme file holds a color that is not valid hex.
const FALLBACK_COLOR: Rgba = Rgba {
    r: 1.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};

/// A theme color keeps the hex text from the theme file and the parsed value
/// next to it, so painting a frame never re-parses the string. Serializes as
/// the plain hex string, exactly as before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct HexColor {
    value: String,
    rgba: Rgba,
}

impl HexColor {
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let rgba = parse_hex_color(&value).unwrap_or(FALLBACK_COLOR);
        Self { value, rgba }
    }

    /// The hex text stored in the theme file (or typed in the editor).
    pub fn as_str(&self) -> &str {
        &self.value
    }

    /// Whether the text parses as a color.
    pub fn is_valid(&self) -> bool {
        parse_hex_color(&self.value).is_some()
    }

    /// Parsed color, cached since the color was built.
    pub fn rgba(&self) -> Rgba {
        self.rgba
    }
}

impl From<String> for HexColor {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<HexColor> for String {
    fn from(color: HexColor) -> String {
        color.value
    }
}

/// Linear blend from `a` (t = 0) to `b` (t = 1), channel by channel.
pub fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: f32, y: f32| x + (y - x) * t;
    Rgba {
        r: lerp(a.r, b.r),
        g: lerp(a.g, b.g),
        b: lerp(a.b, b.b),
        a: lerp(a.a, b.a),
    }
}

/// Multiplies a color's alpha by `factor` (1.0 keeps it unchanged).
pub fn fade(color: Rgba, factor: f32) -> Rgba {
    Rgba {
        a: (color.a * factor).clamp(0.0, 1.0),
        ..color
    }
}

/// WCAG relative luminance of an sRGB color, ignoring alpha.
pub fn relative_luminance(color: Rgba) -> f32 {
    fn linear(channel: f32) -> f32 {
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
}

/// WCAG contrast ratio between two colors (1.0 .. 21.0), ignoring alpha.
pub fn contrast_ratio(a: Rgba, b: Rgba) -> f32 {
    let la = relative_luminance(a);
    let lb = relative_luminance(b);
    let (lighter, darker) = if la >= lb { (la, lb) } else { (lb, la) };
    (lighter + 0.05) / (darker + 0.05)
}

/// Near-white or near-black ink, whichever contrasts more with `background`.
pub fn readable_on(background: Rgba) -> Rgba {
    const INK_DARK: Rgba = Rgba {
        r: 0x0e as f32 / 255.0,
        g: 0x14 as f32 / 255.0,
        b: 0x1c as f32 / 255.0,
        a: 1.0,
    };
    const INK_LIGHT: Rgba = Rgba {
        r: 0xf5 as f32 / 255.0,
        g: 0xf7 as f32 / 255.0,
        b: 0xfa as f32 / 255.0,
        a: 1.0,
    };
    if contrast_ratio(background, INK_LIGHT) >= contrast_ratio(background, INK_DARK) {
        INK_LIGHT
    } else {
        INK_DARK
    }
}

/// `HexColor` for a computed color: `#rrggbb` when opaque, `#rrggbbaa` when
/// translucent.
fn derived(color: Rgba) -> HexColor {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    let alpha = channel(color.a);
    let hex = if alpha == 255 {
        format!(
            "#{:02x}{:02x}{:02x}",
            channel(color.r),
            channel(color.g),
            channel(color.b)
        )
    } else {
        format!(
            "#{:02x}{:02x}{:02x}{:02x}",
            channel(color.r),
            channel(color.g),
            channel(color.b),
            alpha
        )
    };
    HexColor::new(hex)
}

/// Accepts `#RGB`, `#RGBA`, `#RRGGBB` and `#RRGGBBAA`, with or without `#`.
pub fn parse_hex_color(input: &str) -> Option<Rgba> {
    let value = input.trim().trim_start_matches('#');
    // The slices below use byte offsets into `value`. Reject non-ASCII first:
    // a multi-byte character (e.g. "€€" is 6 bytes) could otherwise match a
    // length arm and slice through the middle of a char (panic), failing the
    // whole theme load instead of falling back to `FALLBACK_COLOR`.
    if !value.is_ascii() {
        return None;
    }

    let (r, g, b, a) = match value.len() {
        3 => (
            expand_nibble(&value[0..1])?,
            expand_nibble(&value[1..2])?,
            expand_nibble(&value[2..3])?,
            255,
        ),
        4 => (
            expand_nibble(&value[0..1])?,
            expand_nibble(&value[1..2])?,
            expand_nibble(&value[2..3])?,
            expand_nibble(&value[3..4])?,
        ),
        6 => (
            parse_byte(&value[0..2])?,
            parse_byte(&value[2..4])?,
            parse_byte(&value[4..6])?,
            255,
        ),
        8 => (
            parse_byte(&value[0..2])?,
            parse_byte(&value[2..4])?,
            parse_byte(&value[4..6])?,
            parse_byte(&value[6..8])?,
        ),
        _ => return None,
    };

    Some(Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: a as f32 / 255.0,
    })
}

fn parse_byte(value: &str) -> Option<u8> {
    u8::from_str_radix(value, 16).ok()
}

fn expand_nibble(value: &str) -> Option<u8> {
    let nibble = u8::from_str_radix(value, 16).ok()?;
    Some(nibble * 17)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channels(color: Rgba) -> [f32; 4] {
        [color.r, color.g, color.b, color.a]
    }

    #[test]
    fn parses_hex_colors() {
        let color = parse_hex_color("#5865f2").unwrap();
        assert!((color.r - 0.345).abs() < 0.01);
        assert!((color.g - 0.396).abs() < 0.01);
        assert!((color.b - 0.949).abs() < 0.01);
        assert_eq!(color.a, 1.0);

        assert!(parse_hex_color("#fff").is_some());
        assert!(parse_hex_color("5865f280").is_some());
        assert!(parse_hex_color("nope").is_none());
        // `trim_start_matches('#')` strips every leading `#`, so `##fff`
        // parses like `#fff` (pre-existing behavior, kept).
        assert_eq!(
            channels(parse_hex_color("##fff").expect("##fff still parses")),
            channels(parse_hex_color("#fff").expect("#fff parses"))
        );
    }

    #[test]
    fn parse_hex_color_rejects_non_ascii_without_panicking() {
        // Each input has a byte length that would match a valid arm
        // (3/4/6/8) while the bytes are not hex digits, and multi-byte chars
        // would be split by byte-offset slicing.
        let inputs = ["€", "€€", "😀", "ééé", "ＡＢＣ", "#€€", "€€€€€", " ½½  "];
        for input in inputs {
            assert!(
                parse_hex_color(input).is_none(),
                "{input:?} should not parse"
            );
            let color = HexColor::new(input);
            assert_eq!(color.as_str(), input);
            assert!(!color.is_valid(), "{input:?} reported valid");
            assert_eq!(
                channels(color.rgba()),
                channels(FALLBACK_COLOR),
                "{input:?} did not fall back safely"
            );
        }
    }

    #[test]
    fn invalid_ascii_chars_are_rejected() {
        for input in ["#ggg", "#12g456", "#12345z", "#fffffg", "#12 456"] {
            assert!(parse_hex_color(input).is_none(), "{input:?} parsed");
        }
        // Leading `#`s are all trimmed (pre-existing behavior): `##fff` and
        // `###fff` parse like `#fff`; a `#` left inside the body still fails.
        assert!(parse_hex_color("##fff").is_some());
        assert!(parse_hex_color("###fff").is_some());
        assert!(parse_hex_color("#f#ff").is_none());
        assert!(parse_hex_color("ff#fff").is_none());
    }

    #[test]
    fn hex_color_keeps_its_text_and_parsed_semantics() {
        // `HexColor` replaced a plain `String` wrapper, so its text, validity
        // and painted color must stay exactly what `parse_hex_color` produced.
        let inputs = [
            "#5865f2",
            "5865f280",
            "#fff",
            "#f008",
            "#12345678",
            " #123456 ",
            "##fff",
            "nope",
            "",
            "#12",
            "#12345",
        ];

        for input in inputs {
            let color = HexColor::new(input);
            assert_eq!(color.as_str(), input, "text was rewritten for {input:?}");
            assert_eq!(
                color.is_valid(),
                parse_hex_color(input).is_some(),
                "validity differs for {input:?}"
            );
            let expected = parse_hex_color(input).unwrap_or(FALLBACK_COLOR);
            assert_eq!(
                channels(color.rgba()),
                channels(expected),
                "color differs for {input:?}"
            );
        }
    }

    #[test]
    fn hex_color_applies_the_alpha_digits() {
        // Six-digit colors are opaque; a trailing alpha byte or nibble is kept.
        let opaque = HexColor::new("#fff");
        assert_eq!(opaque.rgba().a, 1.0);

        let byte_alpha = HexColor::new("#ffffff80");
        assert!((byte_alpha.rgba().a - 128.0 / 255.0).abs() < 1e-6);

        let nibble_alpha = HexColor::new("#f008");
        assert!((nibble_alpha.rgba().r - 1.0).abs() < 1e-6);
        assert_eq!(nibble_alpha.rgba().g, 0.0);
        assert_eq!(nibble_alpha.rgba().b, 0.0);
        assert!((nibble_alpha.rgba().a - 136.0 / 255.0).abs() < 1e-6);

        let invalid = HexColor::new("nope");
        assert!(!invalid.is_valid());
        assert_eq!(channels(invalid.rgba()), channels(FALLBACK_COLOR));
    }

    #[test]
    fn hex_color_serializes_as_the_plain_hex_string() {
        let color = HexColor::new("#5865f2");
        let json = serde_json::to_string(&color).expect("serialize hex color");
        assert_eq!(json, "\"#5865f2\"");

        // Deserializing an existing theme file yields the same text and color.
        let parsed: HexColor = serde_json::from_str("\"#5865f280\"").expect("parse hex color");
        assert_eq!(parsed.as_str(), "#5865f280");
        assert!(parsed.is_valid());
        assert_eq!(
            channels(parsed.rgba()),
            channels(parse_hex_color("#5865f280").unwrap())
        );

        // An invalid color in the file is preserved verbatim for the editor and
        // painted with the fallback, as it was before the parse cache.
        let invalid: HexColor = serde_json::from_str("\"zzz\"").expect("parse invalid color");
        assert_eq!(invalid.as_str(), "zzz");
        assert!(!invalid.is_valid());
        assert_eq!(channels(invalid.rgba()), channels(FALLBACK_COLOR));

        let theme = Theme::default();
        let raw = serde_json::to_string(&theme).expect("serialize theme");
        let restored: Theme = serde_json::from_str(&raw).expect("parse theme");
        assert_eq!(
            restored.colors.chat_list.as_str(),
            theme.colors.chat_list.as_str()
        );
        assert_eq!(
            channels(restored.colors.chat_list.rgba()),
            channels(theme.colors.chat_list.rgba())
        );
        assert_eq!(restored.style, theme.style);
    }

    #[test]
    fn default_theme_uses_valued_hex_for_every_token() {
        let colors = ThemeColors::default();
        let entries = colors.entries();
        assert_eq!(entries.len(), 32);
        let mut seen = Vec::new();
        for (key, color) in entries {
            assert!(color.is_valid(), "{key} is not valid hex");
            assert!(!seen.contains(&key), "duplicate field {key} in entries()");
            seen.push(key);
        }
        assert_eq!(colors, Theme::default().colors);
    }

    #[test]
    fn legacy_theme_json_loads_with_derived_v2_tokens() {
        // The pre-v2 default file: 19 colors, 11 metrics, no style.
        let legacy = r##"{
            "name": "Tamuco Dark",
            "colors": {
                "window_background": "#313338",
                "top_bar": "#1e1f22",
                "rail": "#1e1f22",
                "chat_list": "#2b2d31",
                "chat": "#313338",
                "input": "#383a40",
                "message_own": "#3b82f6",
                "message_other": "#383a40",
                "text_primary": "#f2f3f5",
                "text_secondary": "#b5bac1",
                "text_muted": "#949ba4",
                "accent": "#5865f2",
                "accent_hover": "#4752c4",
                "hover": "#35373c",
                "selected": "#404249",
                "divider": "#26272b",
                "danger": "#da373c",
                "success": "#23a55a",
                "warning": "#f0b232"
            },
            "metrics": {
                "top_bar_height": 36.0,
                "chat_header_height": 52.0,
                "status_bar_height": 24.0,
                "message_input_height": 44.0,
                "spacing": 10.0,
                "small_spacing": 6.0,
                "corner_radius": 8.0,
                "font_size": 14.0,
                "small_font_size": 12.0,
                "title_font_size": 16.0,
                "avatar_size": 40.0
            }
        }"##;
        let theme: Theme = serde_json::from_str(legacy).expect("parse legacy theme");
        assert_eq!(theme.name, "Tamuco Dark");
        assert_eq!(theme.style, ThemeStyle::Calm);
        // Old colors are kept verbatim.
        assert_eq!(theme.colors.chat_list.as_str(), "#2b2d31");
        assert_eq!(theme.colors.accent.as_str(), "#5865f2");
        assert_eq!(theme.colors.message_own.as_str(), "#3b82f6");
        // New metrics get defaults.
        assert_eq!(theme.metrics.control_height, 34.0);
        // New tokens are valid and derived from the file's colors.
        for (key, color) in theme.colors.entries() {
            assert!(color.is_valid(), "{key} derived an invalid color");
        }
        assert_ne!(
            theme.colors.surface.as_str(),
            theme.colors.chat_list.as_str(),
            "surface must stand out from chat_list"
        );
        // Own message bubble is bright blue: readable ink is dark.
        assert_eq!(theme.colors.message_own_text.as_str(), "#0e141c");
        // A legacy light theme derives light surfaces and dark ink.
        let legacy_light = legacy
            .replace("#313338", "#f5f5f5")
            .replace("#2b2d31", "#ececec")
            .replace("#f2f3f5", "#222222")
            .replace("#3b82f6", "#3355aa");
        let light: Theme = serde_json::from_str(&legacy_light).expect("parse legacy light");
        assert!(!light.colors.is_dark());
        assert_eq!(light.colors.message_own_text.as_str(), "#f5f7fa");
        assert!(relative_luminance(light.colors.surface.rgba()) > 0.3);
    }

    #[test]
    fn preset_themes_round_trip_serde() {
        for preset in ThemePreset::all() {
            let theme = preset.theme();
            assert_eq!(theme.name, preset.theme_name());
            let json = serde_json::to_string(&theme).expect("serialize preset theme");
            let restored: Theme = serde_json::from_str(&json).expect("parse preset theme");
            assert_eq!(restored.name, theme.name);
            assert_eq!(restored.style, theme.style);
            assert_eq!(restored.colors, theme.colors);
            assert_eq!(restored.metrics, theme.metrics);
            for (key, color) in theme.colors.entries() {
                assert!(color.is_valid(), "{key} of {} is invalid", preset.id());
            }
        }
        let dark = ThemePreset::all()
            .iter()
            .filter(|preset| !preset.is_light())
            .count();
        let light = ThemePreset::all()
            .iter()
            .filter(|preset| preset.is_light())
            .count();
        assert!(dark >= 3, "expected at least 3 dark presets, got {dark}");
        assert!(light >= 2, "expected at least 2 light presets, got {light}");
    }

    #[test]
    fn light_presets_have_readable_contrast() {
        for preset in ThemePreset::all().into_iter().filter(|p| p.is_light()) {
            let colors = preset.colors();
            assert!(!colors.is_dark(), "{} is not light", preset.id());
            let chat = colors.chat.rgba();
            let surface = colors.surface.rgba();
            assert!(
                contrast_ratio(colors.text_primary.rgba(), chat) >= 7.0,
                "{} primary text contrast too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.text_primary.rgba(), surface) >= 7.0,
                "{} primary text on surface too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.text_secondary.rgba(), chat) >= 4.5,
                "{} secondary text contrast too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.text_muted.rgba(), chat) >= 4.0,
                "{} muted text contrast too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.on_accent.rgba(), colors.accent.rgba()) >= 4.5,
                "{} on_accent contrast too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.message_own_text.rgba(), colors.message_own.rgba()) >= 4.5,
                "{} own message contrast too low",
                preset.id()
            );
            assert_ne!(
                colors.surface.as_str(),
                colors.chat.as_str(),
                "{} surface equals chat",
                preset.id()
            );
        }
    }

    #[test]
    fn dark_presets_have_readable_contrast() {
        for preset in ThemePreset::all().into_iter().filter(|p| !p.is_light()) {
            let colors = preset.colors();
            assert!(colors.is_dark(), "{} is not dark", preset.id());
            let chat = colors.chat.rgba();
            assert!(
                contrast_ratio(colors.text_primary.rgba(), chat) >= 7.0,
                "{} primary text contrast too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.text_secondary.rgba(), chat) >= 4.5,
                "{} secondary text contrast too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.text_muted.rgba(), chat) >= 3.5,
                "{} muted text contrast too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.on_accent.rgba(), colors.accent.rgba()) >= 4.5,
                "{} on_accent contrast too low",
                preset.id()
            );
            assert!(
                contrast_ratio(colors.message_own_text.rgba(), colors.message_own.rgba()) >= 4.5,
                "{} own message contrast too low",
                preset.id()
            );
        }
    }

    #[test]
    fn accent_choice_changes_the_whole_accent_family() {
        for light in [false, true] {
            for choice in AccentChoice::all() {
                let mut theme = if light {
                    ThemePreset::PaperLight.theme()
                } else {
                    Theme::default()
                };
                let before = theme.colors.clone();
                theme.apply_accent(choice);

                let palette = choice.palette(light);
                assert_eq!(theme.colors.accent.as_str(), palette.accent);
                assert_eq!(theme.colors.accent_hover.as_str(), palette.hover);
                assert_eq!(theme.colors.accent_pressed.as_str(), palette.pressed);
                assert_eq!(theme.colors.accent_soft.as_str(), palette.soft);
                assert_eq!(theme.colors.on_accent.as_str(), palette.on_accent);
                assert_eq!(theme.colors.focus_ring.as_str(), palette.focus);
                assert_eq!(theme.colors.message_own.as_str(), palette.own);
                assert_eq!(theme.colors.message_own_text.as_str(), palette.own_text);

                // Every accent-owned token moved and matches the new choice.
                // Slate is the default accent of both base themes, so applying
                // it leaves the accent color where it was.
                if choice != AccentChoice::Slate {
                    assert_ne!(theme.colors.accent, before.accent);
                }
                assert!(theme.colors.has_accent(choice));
                assert!(!theme.colors.has_accent(if choice == AccentChoice::Slate {
                    AccentChoice::Teal
                } else {
                    AccentChoice::Slate
                }));
                // Non-accent tokens are untouched.
                assert_eq!(theme.colors.chat, before.chat);
                assert_eq!(theme.colors.text_primary, before.text_primary);
                // The polarity did not flip.
                assert_eq!(theme.colors.is_dark(), !light);
                // Bubble and accent text keep contrast.
                assert!(
                    contrast_ratio(
                        theme.colors.message_own_text.rgba(),
                        theme.colors.message_own.rgba()
                    ) >= 4.5
                );
                assert!(
                    contrast_ratio(theme.colors.on_accent.rgba(), theme.colors.accent.rgba())
                        >= 4.5
                );
            }
        }
        assert_eq!(AccentChoice::all().len(), 7, "expected 7 accent choices");
    }

    #[test]
    fn preset_accents_match_an_accent_choice() {
        for preset in ThemePreset::all() {
            let colors = preset.colors();
            let matched = AccentChoice::all()
                .into_iter()
                .find(|choice| colors.has_accent(*choice));
            assert!(
                matched.is_some(),
                "{} has no matching accent choice",
                preset.id()
            );
        }
    }

    #[test]
    fn style_persists_and_changes_metrics_and_helpers() {
        let mut calm = Theme::default();
        let calm_panel = calm.panel_bg();
        let calm_border = calm.border();
        let calm_height = calm.control_height();
        let calm_radius = calm.radius();
        assert_eq!(calm.style, ThemeStyle::Calm);
        assert_eq!(calm_panel.a, calm.colors.surface.rgba().a);

        calm.apply_style(ThemeStyle::Glass);
        assert_eq!(calm.style, ThemeStyle::Glass);
        assert!(calm.is_glass());
        assert!(!calm.is_compact());
        assert!(calm.radius() > calm_radius);
        assert!(calm.control_height() >= calm_height);
        assert!(calm.panel_bg().a < calm.colors.surface.rgba().a);
        assert_eq!(calm.surface_alpha(), ThemeStyle::Glass.surface_alpha());
        assert_ne!(calm.border(), calm_border);
        // Style survives a save/load round trip.
        let json = serde_json::to_string(&calm).expect("serialize glass theme");
        let restored: Theme = serde_json::from_str(&json).expect("parse glass theme");
        assert_eq!(restored.style, ThemeStyle::Glass);
        assert_eq!(restored.metrics, calm.metrics);
        assert_eq!(restored.colors, calm.colors);

        let mut compact = Theme::default();
        compact.apply_style(ThemeStyle::Compact);
        assert!(compact.is_compact());
        assert!(!compact.is_glass());
        assert!(compact.metrics.spacing < ThemeMetrics::default().spacing);
        assert!(compact.metrics.font_size < ThemeMetrics::default().font_size);
        assert!(compact.control_height() < calm_height);
        assert!(compact.overlay().a >= compact.colors.overlay_scrim.rgba().a);
        assert_ne!(compact.border(), calm_border);

        // Applying a style preserves colors and the theme name.
        let mut themed = ThemePreset::Midnight.theme();
        themed.apply_accent(AccentChoice::Rose);
        let colors = themed.colors.clone();
        themed.apply_style(ThemeStyle::Compact);
        assert_eq!(themed.colors, colors);
        assert_eq!(themed.name, "Tamuco Midnight");

        // Every style is distinct and every style round-trips its id.
        let ids: Vec<&str> = ThemeStyle::ALL.iter().map(|style| style.id()).collect();
        assert_eq!(ids, vec!["calm", "glass", "compact"]);
        for style in ThemeStyle::ALL {
            let json = serde_json::to_string(&style).expect("serialize style");
            let restored: ThemeStyle = serde_json::from_str(&json).expect("parse style");
            assert_eq!(restored, style);
        }
    }

    #[test]
    fn apply_preset_keeps_the_selected_style_and_updates_name() {
        let mut theme = Theme::default();
        theme.apply_style(ThemeStyle::Glass);
        theme.apply_preset(ThemePreset::PaperLight);
        assert_eq!(theme.name, "Tamuco Paper");
        assert_eq!(theme.style, ThemeStyle::Glass);
        assert!(theme.is_glass());
        assert!(!theme.colors.is_dark());
        assert_eq!(
            theme.metrics.corner_radius,
            ThemeStyle::Glass.metrics().corner_radius
        );
    }

    #[test]
    fn glass_params_default_per_style_and_round_trip() {
        let calm = Theme::default();
        assert_eq!(calm.glass_opacity, 1.0);
        assert_eq!(calm.glass_matte, 0.0);
        assert_eq!(calm.surface_alpha(), 1.0);
        assert_eq!(calm.matte(), 0.0);

        let mut glass = Theme::default();
        glass.apply_style(ThemeStyle::Glass);
        assert_eq!(glass.glass_opacity, GLASS_OPACITY_DEFAULT);
        assert_eq!(glass.glass_matte, GLASS_MATTE_DEFAULT);
        assert_eq!(glass.surface_alpha(), GLASS_OPACITY_DEFAULT);
        assert_eq!(glass.surface_alpha(), ThemeStyle::Glass.surface_alpha());
        assert_eq!(glass.matte(), GLASS_MATTE_DEFAULT);

        let json = serde_json::to_string(&glass).expect("serialize glass theme");
        assert!(json.contains("\"glass_opacity\""));
        assert!(json.contains("\"glass_matte\""));
        let restored: Theme = serde_json::from_str(&json).expect("parse glass theme");
        assert_eq!(restored.glass_opacity, glass.glass_opacity);
        assert_eq!(restored.glass_matte, glass.glass_matte);

        // Stored values outside the range are clamped on load.
        let dir = temp_theme_dir("glass-clamp");
        let path = dir.join("default.json");
        let mut value = serde_json::to_value(&glass).expect("theme value");
        value["glass_opacity"] = serde_json::json!(2.5);
        value["glass_matte"] = serde_json::json!(-1.0);
        std::fs::write(&path, value.to_string()).expect("write theme");
        let (loaded, _) = Theme::load_or_create(&dir, "default");
        assert_eq!(loaded.glass_opacity, GLASS_OPACITY_MAX);
        assert_eq!(loaded.glass_matte, 0.0);

        value["glass_opacity"] = serde_json::json!(0.05);
        value["glass_matte"] = serde_json::json!(4.0);
        std::fs::write(&path, value.to_string()).expect("write theme");
        let (loaded, _) = Theme::load_or_create(&dir, "default");
        assert_eq!(loaded.glass_opacity, GLASS_OPACITY_MIN);
        assert_eq!(loaded.glass_matte, 1.0);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn theme_without_glass_fields_gets_style_defaults() {
        // A v2 file written before the parameters existed: Glass keeps its
        // translucent/frosted look, Calm and Compact stay neutral.
        let base = serde_json::to_value(Theme::default()).expect("theme value");
        for (style_id, style, opacity, matte) in [
            (
                "glass",
                ThemeStyle::Glass,
                GLASS_OPACITY_DEFAULT,
                GLASS_MATTE_DEFAULT,
            ),
            ("calm", ThemeStyle::Calm, 1.0, 0.0),
            ("compact", ThemeStyle::Compact, 1.0, 0.0),
        ] {
            let mut value = base.clone();
            value["style"] = serde_json::json!(style_id);
            let object = value.as_object_mut().expect("theme object");
            object.remove("glass_opacity");
            object.remove("glass_matte");

            // Direct serde defaults, before any normalize step.
            let parsed: Theme = serde_json::from_value(value.clone()).expect("parse theme");
            assert_eq!(parsed.style, style);
            assert_eq!(parsed.glass_opacity, opacity, "style {style_id}");
            assert_eq!(parsed.glass_matte, matte, "style {style_id}");

            let dir = temp_theme_dir(&format!("missing-glass-{style_id}"));
            std::fs::write(dir.join("default.json"), value.to_string()).expect("write theme");
            let (loaded, _) = Theme::load_or_create(&dir, "default");
            assert_eq!(loaded.style, style);
            assert_eq!(loaded.glass_opacity, opacity);
            assert_eq!(loaded.glass_matte, matte);
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    #[test]
    fn apply_style_resets_or_neutralizes_glass_params() {
        let mut theme = Theme::default();
        theme.apply_style(ThemeStyle::Glass);
        assert_eq!(theme.glass_opacity, GLASS_OPACITY_DEFAULT);
        assert_eq!(theme.glass_matte, GLASS_MATTE_DEFAULT);

        // Slider values survive re-applying Glass.
        theme.glass_opacity = 0.60;
        theme.glass_matte = 0.90;
        theme.apply_style(ThemeStyle::Glass);
        assert_eq!(theme.glass_opacity, 0.60);
        assert_eq!(theme.glass_matte, 0.90);

        // Switching away neutralizes the parameters; back to Glass installs
        // the style defaults again.
        theme.apply_style(ThemeStyle::Calm);
        assert_eq!(theme.glass_opacity, 1.0);
        assert_eq!(theme.glass_matte, 0.0);
        theme.apply_style(ThemeStyle::Glass);
        assert_eq!(theme.glass_opacity, GLASS_OPACITY_DEFAULT);
        assert_eq!(theme.glass_matte, GLASS_MATTE_DEFAULT);
        theme.apply_style(ThemeStyle::Compact);
        assert_eq!(theme.glass_opacity, 1.0);
        assert_eq!(theme.glass_matte, 0.0);

        // apply_preset keeps the style and reinstalls its parameter defaults,
        // matching how preset switches reset the metric defaults.
        theme.apply_style(ThemeStyle::Glass);
        theme.glass_opacity = 0.55;
        theme.glass_matte = 0.20;
        theme.apply_preset(ThemePreset::Midnight);
        assert_eq!(theme.style, ThemeStyle::Glass);
        assert_eq!(theme.glass_opacity, GLASS_OPACITY_DEFAULT);
        assert_eq!(theme.glass_matte, GLASS_MATTE_DEFAULT);
    }

    #[test]
    fn glass_opacity_and_matte_drive_the_theme_tokens() {
        let mut theme = Theme::default();
        theme.apply_style(ThemeStyle::Glass);
        let surface = theme.colors.surface.rgba();
        assert!(theme.panel_bg().a < surface.a);
        assert!(theme.panel_bg().a <= 1.0);
        let overlay_default = theme.overlay();

        // Opacity controls the panel alpha and the scrim scale.
        theme.glass_opacity = 0.60;
        assert_eq!(theme.surface_alpha(), 0.60);
        assert!((theme.panel_bg().a - surface.a * 0.60).abs() < 1e-4);
        assert!(theme.overlay().a < overlay_default.a);
        theme.glass_opacity = 1.0;
        assert_eq!(theme.surface_alpha(), 1.0);
        assert!((theme.panel_bg().a - surface.a).abs() < 1e-4);
        assert!(theme.overlay().a > overlay_default.a);
        theme.glass_opacity = GLASS_OPACITY_DEFAULT;

        // Matte adds the milky tint, lightens the border and softens the
        // shadow, without changing the surface alpha.
        theme.glass_matte = 0.0;
        let matte_off_panel = theme.panel_bg();
        let matte_off_border = theme.border();
        let matte_off_shadow = theme.shadow();
        assert_eq!(matte_off_panel, {
            Rgba {
                a: surface.a * GLASS_OPACITY_DEFAULT,
                ..surface
            }
        });
        assert_eq!(theme.surface_alt(), theme.colors.surface_alt.rgba());

        theme.glass_matte = 1.0;
        let matte_on_panel = theme.panel_bg();
        assert_ne!(matte_on_panel, matte_off_panel);
        assert!(relative_luminance(matte_on_panel) > relative_luminance(matte_off_panel));
        assert!((matte_on_panel.a - matte_off_panel.a).abs() < 1e-4);
        assert!(relative_luminance(theme.border()) > relative_luminance(matte_off_border));
        assert!(theme.shadow().a < matte_off_shadow.a);
        assert_ne!(theme.surface_alt(), theme.colors.surface_alt.rgba());
        assert_eq!(theme.surface_alt().a, theme.colors.surface_alt.rgba().a);
        assert_ne!(theme.frost(), surface);

        // Non-Glass styles ignore the glass parameters.
        let mut calm = Theme::default();
        calm.glass_opacity = 0.40;
        calm.glass_matte = 1.0;
        assert_eq!(calm.surface_alpha(), 1.0);
        assert_eq!(calm.matte(), 0.0);
        assert_eq!(calm.panel_bg(), calm.colors.surface.rgba());
        assert_eq!(calm.surface_alt(), calm.colors.surface_alt.rgba());

        // A light Glass theme gets the light frost tint, not a dark wash.
        let mut light = ThemePreset::PaperLight.theme();
        light.apply_style(ThemeStyle::Glass);
        light.glass_matte = 1.0;
        assert!(relative_luminance(light.frost()) > 0.6);
        assert_ne!(light.panel_bg(), light.colors.surface.rgba());
    }

    #[test]
    fn color_groups_cover_every_entry_once() {
        let colors = ThemeColors::default();
        let entries = colors.entries();
        let mut grouped: Vec<&str> = COLOR_GROUPS
            .iter()
            .flat_map(|(_, keys)| keys.iter().copied())
            .collect();
        assert_eq!(grouped.len(), entries.len());
        for (index, (key, _)) in entries.iter().enumerate() {
            assert_eq!(
                color_index(key),
                Some(index),
                "color_index({key}) does not match entries() position {index}"
            );
            assert_eq!(
                grouped[index], *key,
                "COLOR_GROUPS order differs at {index}"
            );
            assert_ne!(color_label(key), "Цвет", "{key} has no Russian label");
            // `color_mut` points at the same token as `entries()`.
            let mut copy = ThemeColors::default();
            *copy.color_mut(index).expect("color_mut in range") = HexColor::new("#010203");
            let updated = copy.entries();
            assert_eq!(updated[index].1.as_str(), "#010203");
        }
        let mut probe = ThemeColors::default();
        assert!(probe.color_mut(entries.len()).is_none());
        grouped.sort_unstable();
        grouped.dedup();
        assert_eq!(grouped.len(), entries.len(), "duplicate key in groups");
    }

    #[test]
    fn metrics_scale_control_height_and_clamp_it() {
        let mut theme = Theme::default();
        theme.metrics.control_height = 999.0;
        let mut warnings = Vec::new();
        theme.normalize(&mut warnings);
        assert_eq!(theme.metrics.control_height, 64.0);

        theme.metrics.control_height = 34.0;
        let scaled = theme.metrics.clone();
        let mut theme = Theme::default();
        theme.metrics = scaled;
        theme.metrics.scale_by(2.0);
        assert_eq!(theme.metrics.control_height, 68.0_f32.min(64.0));
    }

    /// Per-test temporary themes directory, unique per thread and call.
    fn temp_theme_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tamuco-theme-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp theme dir");
        dir
    }

    /// The stock file earlier releases auto-created (same shape as the
    /// runtime `themes/default.json`).
    const LEGACY_STOCK_FILE: &str = r##"{
  "name": "Tamuco Dark",
  "colors": {
    "window_background": "#313338",
    "top_bar": "#1e1f22",
    "rail": "#1e1f22",
    "chat_list": "#2b2d31",
    "chat": "#313338",
    "input": "#383a40",
    "text_primary": "#f2f3f5",
    "text_secondary": "#b5bac1",
    "text_muted": "#949ba4",
    "accent": "#5865f2",
    "accent_hover": "#4752c4",
    "hover": "#35373c",
    "selected": "#404249",
    "divider": "#26272b",
    "danger": "#da373c",
    "success": "#23a55a",
    "warning": "#f0b232"
  },
  "metrics": {
    "top_bar_height": 36.0,
    "chat_header_height": 52.0,
    "status_bar_height": 24.0,
    "message_input_height": 44.0,
    "spacing": 10.0,
    "small_spacing": 6.0,
    "corner_radius": 8.0,
    "font_size": 14.0,
    "small_font_size": 12.0,
    "title_font_size": 16.0,
    "avatar_size": 40.0
  }
}"##;

    #[test]
    fn legacy_stock_default_migrates_to_slate_and_saves() {
        let dir = temp_theme_dir("stock");
        let path = dir.join("default.json");
        std::fs::write(&path, LEGACY_STOCK_FILE).expect("write stock theme");

        let (theme, warnings) = Theme::load_or_create(&dir, "default");
        assert_eq!(theme.name, "Tamuco Slate");
        assert_eq!(theme.style, ThemeStyle::Calm);
        assert!(
            theme.colors.same_colors(&ThemeColors::default()),
            "stock theme was not migrated to the Slate palette"
        );
        assert!(
            warnings.iter().any(|w| w.contains("migrated")),
            "migration warning missing: {warnings:?}"
        );

        // The migrated theme was written back atomically.
        let raw = std::fs::read_to_string(&path).expect("read migrated theme");
        let saved: Theme = serde_json::from_str(&raw).expect("parse migrated theme");
        assert_eq!(saved.name, "Tamuco Slate");
        assert!(saved.colors.same_colors(&ThemeColors::default()));

        // Loading again is a plain load: no second migration.
        let (again, warnings) = Theme::load_or_create(&dir, "default");
        assert!(!warnings.iter().any(|w| w.contains("migrated")));
        assert!(again.colors.same_colors(&theme.colors));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn customized_legacy_theme_is_preserved_and_not_rewritten() {
        let dir = temp_theme_dir("custom-legacy");
        let path = dir.join("default.json");
        let custom = LEGACY_STOCK_FILE.replace("#5865f2", "#7c3aed");
        std::fs::write(&path, &custom).expect("write custom legacy theme");

        let (theme, warnings) = Theme::load_or_create(&dir, "default");
        assert_eq!(theme.name, "Tamuco Dark");
        assert_eq!(
            theme.colors.accent.rgba(),
            parse_hex_color("#7c3aed").expect("parse custom accent"),
            "custom accent was lost: {}",
            theme.colors.accent.as_str()
        );
        assert!(
            !warnings.iter().any(|w| w.contains("migrated")),
            "custom theme must not be migrated: {warnings:?}"
        );
        // The user's file is untouched.
        let raw = std::fs::read_to_string(&path).expect("read custom theme");
        assert_eq!(raw, custom);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unknown_style_falls_back_to_calm_and_keeps_colors() {
        // Direct serde: unknown and non-string styles map to `Calm`.
        assert_eq!(
            serde_json::from_str::<ThemeStyle>("\"neon\"").expect("parse style"),
            ThemeStyle::Calm
        );
        assert_eq!(
            serde_json::from_str::<ThemeStyle>("42").expect("parse style"),
            ThemeStyle::Calm
        );
        assert_eq!(
            ThemeStyle::from_id("glass"),
            Some(ThemeStyle::Glass),
            "known ids still parse"
        );

        // The colors of a theme with an unknown style survive the load.
        let mut theme = Theme::default();
        theme.colors.accent = HexColor::new("#123456");
        let json = serde_json::to_string(&theme)
            .expect("serialize theme")
            .replace("\"calm\"", "\"neon\"");
        assert!(json.contains("neon"));

        let dir = temp_theme_dir("unknown-style");
        std::fs::write(dir.join("default.json"), &json).expect("write theme");
        let (loaded, warnings) = Theme::load_or_create(&dir, "default");
        assert_eq!(loaded.style, ThemeStyle::Calm);
        assert_eq!(loaded.colors.accent.as_str(), "#123456");
        assert!(
            warnings.iter().any(|w| w.contains("neon")),
            "unknown style warning missing: {warnings:?}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn user_metric_customization_survives_style_change() {
        let mut theme = Theme::default();
        theme.metrics.corner_radius = 20.0;
        theme.metrics.spacing = 14.0;
        let custom = theme.metrics.clone();

        theme.apply_style(ThemeStyle::Glass);
        assert_eq!(theme.style, ThemeStyle::Glass);
        assert!(theme.is_glass());
        assert_eq!(
            theme.metrics, custom,
            "customized slider metrics were reset by a style change"
        );
        assert_ne!(theme.border(), Theme::default().border());

        // A theme still on style defaults adopts the new style's metrics.
        let mut plain = Theme::default();
        plain.apply_style(ThemeStyle::Compact);
        assert_eq!(plain.metrics, ThemeStyle::Compact.metrics());
        plain.apply_style(ThemeStyle::Glass);
        assert_eq!(plain.metrics, ThemeStyle::Glass.metrics());
    }

    #[test]
    fn same_colors_ignores_hex_spelling() {
        let mut colors = ThemeColors::default();
        assert!(
            colors.same_colors(&ThemePreset::SlateDark.colors()),
            "default palette should match the Slate Dark preset"
        );
        colors.accent = HexColor::new(format!("{}ff", ThemeColors::default().accent.as_str()));
        assert!(colors.same_colors(&ThemeColors::default()));
        assert!(!colors.same_colors(&ThemePreset::Midnight.colors()));
    }

    #[test]
    fn legacy_theme_with_custom_metrics_is_preserved() {
        let dir = temp_theme_dir("custom-metrics");
        let path = dir.join("default.json");
        let custom = LEGACY_STOCK_FILE.replace("\"corner_radius\": 8.0", "\"corner_radius\": 14.0");
        assert_ne!(custom, LEGACY_STOCK_FILE);
        std::fs::write(&path, &custom).expect("write custom metrics theme");

        let (theme, warnings) = Theme::load_or_create(&dir, "default");
        assert_eq!(theme.name, "Tamuco Dark");
        assert_eq!(theme.metrics.corner_radius, 14.0);
        assert!(
            !warnings.iter().any(|w| w.contains("migrated")),
            "customized metrics must not be migrated: {warnings:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read theme"),
            custom,
            "customized legacy theme file was rewritten"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn blend_fade_and_readable_ink_helpers_clamp_their_inputs() {
        let black = Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let white = Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };

        // Blend endpoints keep the colors verbatim; out-of-range t clamps.
        assert_eq!(mix(black, white, 0.0), black);
        assert_eq!(mix(black, white, 1.0), white);
        assert_eq!(mix(black, white, -1.0), black);
        assert_eq!(mix(black, white, 2.0), white);
        let half = mix(black, white, 0.5);
        assert!((half.r - 0.5).abs() < 1e-6 && (half.a - 1.0).abs() < 1e-6);

        // fade only scales alpha and clamps it into range.
        let translucent = Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 0.5,
        };
        let faded = fade(translucent, 0.5);
        assert_eq!((faded.r, faded.g, faded.b), (1.0, 1.0, 1.0));
        assert!((faded.a - 0.25).abs() < 1e-6);
        assert_eq!(fade(white, 0.0).a, 0.0);
        assert_eq!(fade(white, 5.0).a, 1.0);

        // The derived ink flips with the background: dark on white, light on
        // black, and always with full opacity.
        let on_white = readable_on(white);
        let on_black = readable_on(black);
        assert!(relative_luminance(on_white) < 0.1);
        assert!(relative_luminance(on_black) > 0.8);
        assert_eq!(on_white.a, 1.0);
        assert_eq!(on_black.a, 1.0);
        assert!(contrast_ratio(on_white, white) >= 7.0);
        assert!(contrast_ratio(on_black, black) >= 7.0);
    }
}
