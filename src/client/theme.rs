//! JSON themes: colors as hex strings and numeric UI metrics.

use gpui::Rgba;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

use crate::client::config::{DEFAULT_THEME_NAME, sanitize_file_stem, save_json_atomic};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Theme {
    pub name: String,
    pub colors: ThemeColors,
    pub metrics: ThemeMetrics,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            name: "Tamuco Dark".to_string(),
            colors: ThemeColors::default(),
            metrics: ThemeMetrics::default(),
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

        match serde_json::from_str::<Self>(&raw) {
            Ok(mut theme) => {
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

        for (field, color) in self.colors.entries() {
            if !color.is_valid() {
                warnings.push(format!(
                    "theme color '{field}' is not valid hex: '{}'",
                    color.as_str()
                ));
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeColors {
    pub window_background: HexColor,
    pub top_bar: HexColor,
    pub rail: HexColor,
    pub chat_list: HexColor,
    pub chat: HexColor,
    pub input: HexColor,
    /// Background of a message sent by this client.
    pub message_own: HexColor,
    /// Background of a message sent by anyone else.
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
}

impl Default for ThemeColors {
    fn default() -> Self {
        Self {
            window_background: HexColor::new("#313338"),
            top_bar: HexColor::new("#1e1f22"),
            rail: HexColor::new("#1e1f22"),
            chat_list: HexColor::new("#2b2d31"),
            chat: HexColor::new("#313338"),
            input: HexColor::new("#383a40"),
            message_own: HexColor::new("#3b82f6"),
            message_other: HexColor::new("#383a40"),
            text_primary: HexColor::new("#f2f3f5"),
            text_secondary: HexColor::new("#b5bac1"),
            text_muted: HexColor::new("#949ba4"),
            accent: HexColor::new("#5865f2"),
            accent_hover: HexColor::new("#4752c4"),
            hover: HexColor::new("#35373c"),
            selected: HexColor::new("#404249"),
            divider: HexColor::new("#26272b"),
            danger: HexColor::new("#da373c"),
            success: HexColor::new("#23a55a"),
            warning: HexColor::new("#f0b232"),
        }
    }
}

impl ThemeColors {
    /// Field names and values in the order used by the theme editor.
    pub fn entries(&self) -> [(&'static str, &HexColor); 19] {
        [
            ("window_background", &self.window_background),
            ("top_bar", &self.top_bar),
            ("rail", &self.rail),
            ("chat_list", &self.chat_list),
            ("chat", &self.chat),
            ("input", &self.input),
            ("message_own", &self.message_own),
            ("message_other", &self.message_other),
            ("text_primary", &self.text_primary),
            ("text_secondary", &self.text_secondary),
            ("text_muted", &self.text_muted),
            ("accent", &self.accent),
            ("accent_hover", &self.accent_hover),
            ("hover", &self.hover),
            ("selected", &self.selected),
            ("divider", &self.divider),
            ("danger", &self.danger),
            ("success", &self.success),
            ("warning", &self.warning),
        ]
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
            6 => &mut self.message_own,
            7 => &mut self.message_other,
            8 => &mut self.text_primary,
            9 => &mut self.text_secondary,
            10 => &mut self.text_muted,
            11 => &mut self.accent,
            12 => &mut self.accent_hover,
            13 => &mut self.hover,
            14 => &mut self.selected,
            15 => &mut self.divider,
            16 => &mut self.danger,
            17 => &mut self.success,
            18 => &mut self.warning,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeMetrics {
    pub top_bar_height: f32,
    /// Height of the chat-list header that holds the account and server
    /// buttons. Taller than the window top bar so the plates have room.
    pub chat_header_height: f32,
    pub status_bar_height: f32,
    pub message_input_height: f32,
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
            spacing: 10.0,
            small_spacing: 6.0,
            corner_radius: 8.0,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    fn from(color: HexColor) -> Self {
        color.value
    }
}

/// Accepts `#RGB`, `#RGBA`, `#RRGGBB` and `#RRGGBBAA`, with or without `#`.
pub fn parse_hex_color(input: &str) -> Option<Rgba> {
    let value = input.trim().trim_start_matches('#');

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
    }
}
