//! The tamuco UI kit: reusable, theme-token-driven widgets.
//!
//! Every component takes a [`Theme`] (usually through `&Theme`) and copies the
//! tokens and metrics it paints with into a small [`KitStyle`] snapshot, so a
//! builder never clones the theme and never parses a hex string while painting.
//! Screens use this kit across the client (settings pages, chat, menus,
//! dialogs); the settings pages remain the reference example.
//!
//! # Components
//!
//! * [`Button`] — text button with [`ButtonVariant`] (Primary, Secondary,
//!   Ghost, Danger) and [`ButtonSize`] (Sm, Md, Lg). Supports a disabled state
//!   and optional leading/trailing element slots (for the icon wave).
//! * [`IconButton`] — square button with an element/label slot; the icon
//!   migration wave draws the shared vector icons inside it.
//! * [`Card`] — the standard elevated surface (`theme.panel_bg()`,
//!   `theme.border()`, `theme.radius()`, style-aware padding/gap). Optional
//!   `.selected()` accent outline and `.on_click()`.
//! * [`Modal`] — full-window overlay shell: scrim from `theme.overlay()`,
//!   scrollable centered panel with a constant `panel_width`, title row with a
//!   close slot, body and footer. The appear animation only changes opacity
//!   and a 14 px offset; the width never animates (keeps LineLayoutCache hot).
//! * [`SettingRow`] — title + optional subtitle on the left, a control element
//!   on the right.
//! * [`ListRow`] — leading element + title/subtitle + trailing element, hover
//!   and selected states; the color editor uses it for its rows.
//! * [`SectionHeader`] / [`section_caption`] / [`Divider`] / [`divider`] —
//!   section structure.
//! * [`Chip`] — selectable pill with an optional color swatch dot.
//! * [`Badge`] with [`BadgeTone`] — small status/tag label on a soft surface.
//! * [`SegmentedControl`] — one-of-N selector (style, window background).
//! * [`Switch`] / [`Checkbox`] — boolean controls (used by the chat info
//!   notification and permission rows).
//! * [`Slider`] — track + fill + thumb, mouse and touch drag, optional title
//!   and value label; `on_change` fires while dragging and `on_commit` once
//!   when the drag ends (either callback alone enables the drag listeners).
//! * [`Spinner`] / [`ProgressBar`] — loading indicators (`ProgressBar` is used
//!   by the updater section; `Spinner` is the only reserved component).
//!
//! # Interactive states
//!
//! Buttons, chips and rows paint the same state ladder: rest uses
//! `surface_alt` / `accent`, hover uses `accent_hover` for accent fills or
//! `hover` for neutral fills, pressed uses `accent_pressed` / `selected`, and
//! text on an accent fill uses `on_accent`. Disabled controls drop their
//! handler and paint with `text_muted`.
//!
//! # Rules for screens
//!
//! * Labels are user-facing Russian strings; identifiers and docs stay English.
//! * Do not paint glyph icons from Unicode characters; pass a shared vector
//!   icon from `widgets::icons` into [`Button::leading`] / [`IconButton::child`].
//! * Prefer these components over hand-built `div()` chains so a theme or style
//!   change reaches every screen.

use gpui::Rgba;

use crate::client::theme::Theme;

pub mod button;
pub mod controls;
pub mod modal;
pub mod surface;

pub use button::{Button, ButtonSize, ButtonVariant, IconButton};
pub use controls::{
    Checkbox, Chip, ProgressBar, SegmentedControl, SettingRow, Slider, Spinner, Switch,
    change_handler, commit_handler, slider_change,
};
pub use modal::Modal;
pub use surface::{
    Badge, BadgeTone, Card, Divider, ListRow, SectionHeader, divider, section_caption,
};

/// Fully transparent color used for borderless components.
pub const TRANSPARENT: Rgba = Rgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

/// Copyable snapshot of the theme tokens and metrics the kit paints with.
///
/// Build it once per frame (`let kit = KitStyle::from_theme(theme);`) and pass
/// it to builders so a widget never keeps a reference to the theme or clones
/// its color strings. All color fields are already parsed [`Rgba`] values.
#[derive(Clone, Copy, Debug)]
pub struct KitStyle {
    pub accent: Rgba,
    pub accent_hover: Rgba,
    pub accent_pressed: Rgba,
    pub accent_soft: Rgba,
    pub on_accent: Rgba,
    pub focus_ring: Rgba,
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub success: Rgba,
    pub success_soft: Rgba,
    pub warning: Rgba,
    pub warning_soft: Rgba,
    /// Elevated card/dialog background, already style-adjusted.
    pub panel: Rgba,
    /// Secondary/inset surface.
    pub surface_alt: Rgba,
    /// Card/control border, already style-adjusted.
    pub border: Rgba,
    pub divider: Rgba,
    pub input: Rgba,
    pub hover: Rgba,
    pub selected: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_muted: Rgba,
    pub shadow: Rgba,
    /// Modal scrim color, already style-adjusted (includes its alpha).
    pub overlay: Rgba,
    pub transparent: Rgba,
    pub spacing: f32,
    pub small_spacing: f32,
    pub radius: f32,
    pub control_radius: f32,
    pub control_height: f32,
    pub font_size: f32,
    pub small_font_size: f32,
    pub title_font_size: f32,
    pub glass: bool,
    pub compact: bool,
}

impl KitStyle {
    /// Copies the tokens of `theme` into a compact snapshot.
    pub fn from_theme(theme: &Theme) -> Self {
        let colors = &theme.colors;
        Self {
            accent: colors.accent.rgba(),
            accent_hover: colors.accent_hover.rgba(),
            accent_pressed: colors.accent_pressed.rgba(),
            accent_soft: colors.accent_soft.rgba(),
            on_accent: colors.on_accent.rgba(),
            focus_ring: theme.focus_ring(),
            danger: colors.danger.rgba(),
            danger_soft: colors.danger_soft.rgba(),
            success: colors.success.rgba(),
            success_soft: colors.success_soft.rgba(),
            warning: colors.warning.rgba(),
            warning_soft: colors.warning_soft.rgba(),
            panel: theme.panel_bg(),
            surface_alt: colors.surface_alt.rgba(),
            border: theme.border(),
            divider: colors.divider.rgba(),
            input: colors.input.rgba(),
            hover: colors.hover.rgba(),
            selected: colors.selected.rgba(),
            text_primary: colors.text_primary.rgba(),
            text_secondary: colors.text_secondary.rgba(),
            text_muted: colors.text_muted.rgba(),
            shadow: theme.shadow(),
            overlay: theme.overlay(),
            transparent: TRANSPARENT,
            spacing: theme.metrics.spacing,
            small_spacing: theme.metrics.small_spacing,
            radius: theme.radius(),
            control_radius: theme.control_radius(),
            control_height: theme.control_height(),
            font_size: theme.metrics.font_size,
            small_font_size: theme.metrics.small_font_size,
            title_font_size: theme.metrics.title_font_size,
            glass: theme.is_glass(),
            compact: theme.is_compact(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kit_style_snapshot_matches_the_theme_tokens() {
        let theme = Theme::default();
        let kit = KitStyle::from_theme(&theme);
        assert_eq!(kit.accent, theme.colors.accent.rgba());
        assert_eq!(kit.accent_pressed, theme.colors.accent_pressed.rgba());
        assert_eq!(kit.on_accent, theme.colors.on_accent.rgba());
        assert_eq!(kit.panel, theme.panel_bg());
        assert_eq!(kit.border, theme.border());
        assert_eq!(kit.overlay, theme.overlay());
        assert_eq!(kit.radius, theme.radius());
        assert_eq!(kit.control_radius, theme.control_radius());
        assert_eq!(kit.control_height, theme.control_height());
        assert_eq!(kit.font_size, theme.metrics.font_size);
        assert_eq!(kit.small_font_size, theme.metrics.small_font_size);
        assert!(!kit.glass && !kit.compact);

        // Style changes reach the snapshot through the helpers, not the raw
        // tokens.
        let mut glass = Theme::default();
        glass.apply_style(crate::client::theme::ThemeStyle::Glass);
        let glass_kit = KitStyle::from_theme(&glass);
        assert!(glass_kit.glass);
        assert!(glass_kit.panel.a < kit.panel.a);
        assert_ne!(glass_kit.border, kit.border);
    }
}
