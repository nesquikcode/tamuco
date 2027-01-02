//! Layout surfaces and structure: [`Card`], [`ListRow`], [`SectionHeader`],
//! [`Badge`] and [`Divider`].
//!
//! Every surface paints from the [`KitStyle`] snapshot: `panel` (already
//! style-adjusted for Glass), `border` (style-adjusted), `surface_alt`,
//! `radius` and `control_radius`. None of them allocates per frame beyond the
//! element tree itself and none parses a color while painting.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, IntoElement, Rgba, SharedString, Stateful, Window,
    div, prelude::*, px,
};

use crate::client::theme::{Theme, mix, readable_on};

use super::{KitStyle, TRANSPARENT};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Section title used above groups of cards and rows. Draws a short accent
/// bar to the left of the title; an optional Russian description sits below
/// in the muted text color.
pub struct SectionHeader {
    kit: KitStyle,
    title: SharedString,
    description: Option<SharedString>,
}

impl SectionHeader {
    /// Creates a section header with the given title.
    pub fn new(theme: &Theme, title: impl Into<SharedString>) -> Self {
        Self::with_kit(KitStyle::from_theme(theme), title)
    }

    /// Creates a section header from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(kit: KitStyle, title: impl Into<SharedString>) -> Self {
        Self {
            kit,
            title: title.into(),
            description: None,
        }
    }

    /// Adds a one-line explanation below the title.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }
}

impl IntoElement for SectionHeader {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            kit,
            title,
            description,
        } = self;
        let mut header = div().flex().flex_col().gap(px(2.0)).child(
            div()
                .flex()
                .items_center()
                .gap(px(kit.small_spacing))
                .child(
                    div()
                        .w(px(3.0))
                        .h(px(kit.title_font_size))
                        .rounded(px(2.0))
                        .bg(kit.accent),
                )
                .child(
                    div()
                        .text_size(px(kit.title_font_size))
                        .text_color(kit.text_primary)
                        .child(title),
                ),
        );
        if let Some(description) = description {
            header = header.child(
                div()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_muted)
                    .child(description),
            );
        }
        header.into_any_element()
    }
}

/// Muted caption line, used for hints under a control or group.
pub fn section_caption(theme: &Theme, text: impl Into<SharedString>) -> Div {
    let kit = KitStyle::from_theme(theme);
    div()
        .text_size(px(kit.small_font_size))
        .text_color(kit.text_muted)
        .child(text.into())
}

/// One-pixel horizontal divider in `colors.divider`.
pub fn divider(theme: &Theme) -> Div {
    div()
        .w_full()
        .h(px(1.0))
        .flex_shrink_0()
        .bg(theme.colors.divider.rgba())
}

/// Horizontal divider as a builder element (same paint as [`divider`]).
pub struct Divider {
    color: Rgba,
}

impl Divider {
    /// Creates a divider for `theme`.
    pub fn new(theme: &Theme) -> Self {
        Self {
            color: theme.colors.divider.rgba(),
        }
    }
}

impl IntoElement for Divider {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        div()
            .w_full()
            .h(px(1.0))
            .flex_shrink_0()
            .bg(self.color)
            .into_any_element()
    }
}

/// Elevated surface for grouped settings and content: `theme.panel_bg()`
/// fill, `theme.border()` outline, `theme.radius()` corners and the theme's
/// spacing for padding and gaps.
///
/// `.selected(true)` outlines the card in the accent color; `.on_click()`
/// adds the pointer cursor, a hover outline and the click handler.
pub struct Card {
    id: ElementId,
    kit: KitStyle,
    padding: f32,
    gap: f32,
    fixed_width: Option<f32>,
    selected: bool,
    on_click: Option<ClickHandler>,
    children: Vec<AnyElement>,
}

impl Card {
    /// Creates a card with the theme's default padding and gap.
    pub fn new(id: impl Into<ElementId>, theme: &Theme) -> Self {
        Self::with_kit(id, KitStyle::from_theme(theme))
    }

    /// Creates a card from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(id: impl Into<ElementId>, kit: KitStyle) -> Self {
        Self {
            id: id.into(),
            kit,
            padding: kit.spacing,
            gap: kit.small_spacing,
            fixed_width: None,
            selected: false,
            on_click: None,
            children: Vec::new(),
        }
    }

    /// Overrides the inner padding in pixels.
    pub fn padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self
    }

    /// Fixed pixel width that does not depend on the card's text; content
    /// stays left-aligned inside the padding.
    pub fn width(mut self, width: f32) -> Self {
        self.fixed_width = Some(width);
        self
    }

    /// Overrides the gap between children in pixels.
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    /// Outlines the card with the accent color (selected state).
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Makes the whole card clickable.
    pub fn on_click<F>(mut self, handler: F) -> Self
    where
        F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    {
        self.on_click = Some(Rc::new(handler));
        self
    }

    /// Adds a child element.
    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }
}

impl IntoElement for Card {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            id,
            kit,
            padding,
            gap,
            fixed_width,
            selected,
            on_click,
            children,
        } = self;

        let border = if selected { kit.accent } else { kit.border };
        let active_bg = mix(kit.panel, kit.selected, 0.7);

        let mut card: Stateful<Div> = div()
            .id(id)
            .flex()
            .flex_col()
            .gap(px(gap))
            .p(px(padding))
            .rounded(px(kit.radius))
            .bg(kit.panel)
            .border_1()
            .border_color(border);
        if let Some(width) = fixed_width {
            card = card.w(px(width)).flex_shrink_0();
        }

        if on_click.is_some() {
            card = card
                .cursor_pointer()
                .hover(move |style| style.border_color(kit.accent))
                .active(move |style| style.bg(active_bg));
            if let Some(handler) = on_click {
                card = card.on_click(move |event, window, cx| handler(event, window, cx));
            }
        }

        for child in children {
            card = card.child(child);
        }
        card.into_any_element()
    }
}

/// Row with a leading element, a title (and optional subtitle) and a trailing
/// element. Used by the color editor and any list of settings entries.
///
/// Selected rows fill with `colors.selected` and outline with the accent;
/// clickable rows highlight with `colors.hover` on hover.
pub struct ListRow {
    id: ElementId,
    kit: KitStyle,
    title: SharedString,
    subtitle: Option<SharedString>,
    leading: Option<AnyElement>,
    trailing: Option<AnyElement>,
    selected: bool,
    on_click: Option<ClickHandler>,
}

impl ListRow {
    /// Creates a row with a title.
    pub fn new(id: impl Into<ElementId>, theme: &Theme, title: impl Into<SharedString>) -> Self {
        Self::with_kit(id, KitStyle::from_theme(theme), title)
    }

    /// Creates a row from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(
        id: impl Into<ElementId>,
        kit: KitStyle,
        title: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            kit,
            title: title.into(),
            subtitle: None,
            leading: None,
            trailing: None,
            selected: false,
            on_click: None,
        }
    }

    /// Secondary line under the title.
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// Element before the title column (swatch, dot, icon slot).
    pub fn leading(mut self, element: impl IntoElement) -> Self {
        self.leading = Some(element.into_any_element());
        self
    }

    /// Element after the title column (field, chevron, badge).
    pub fn trailing(mut self, element: impl IntoElement) -> Self {
        self.trailing = Some(element.into_any_element());
        self
    }

    /// Marks the row as selected.
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Registers the click handler for the whole row.
    pub fn on_click<F>(mut self, handler: F) -> Self
    where
        F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl IntoElement for ListRow {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            id,
            kit,
            title,
            subtitle,
            leading,
            trailing,
            selected,
            on_click,
        } = self;

        let bg = if selected { kit.selected } else { TRANSPARENT };
        let border = if selected { kit.accent } else { TRANSPARENT };
        let hover = kit.hover;
        let active = kit.selected;

        let mut row: Stateful<Div> = div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(kit.small_spacing))
            .px(px(kit.small_spacing))
            .py(px(kit.small_spacing))
            .rounded(px(kit.control_radius))
            .bg(bg)
            .border_1()
            .border_color(border);

        if on_click.is_some() {
            row = row
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .active(move |style| style.bg(active));
            if let Some(handler) = on_click {
                row = row.on_click(move |event, window, cx| handler(event, window, cx));
            }
        }

        if let Some(leading) = leading {
            row = row.child(leading);
        }
        let mut text = div().flex().flex_col().flex_1().min_w(px(0.0)).child(
            div()
                .truncate()
                .text_size(px(kit.font_size))
                .text_color(kit.text_primary)
                .child(title),
        );
        if let Some(subtitle) = subtitle {
            text = text.child(
                div()
                    .truncate()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_muted)
                    .child(subtitle),
            );
        }
        row = row.child(text);
        if let Some(trailing) = trailing {
            row = row.child(trailing);
        }
        row.into_any_element()
    }
}

/// Tone of a [`Badge`]: picks the soft background and the matching ink.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    /// Neutral grey chip: no semantic meaning.
    Neutral,
    /// Accent-tinted chip: current selection, new item.
    Accent,
    /// Success-tinted chip.
    Success,
    /// Warning-tinted chip.
    Warning,
    /// Danger-tinted chip.
    Danger,
}

/// Small rounded label on a soft background: statuses, tags, counts.
pub struct Badge {
    kit: KitStyle,
    label: SharedString,
    tone: BadgeTone,
}

impl Badge {
    /// Creates a neutral badge.
    pub fn new(theme: &Theme, label: impl Into<SharedString>) -> Self {
        Self::with_kit(KitStyle::from_theme(theme), label)
    }

    /// Creates a neutral badge from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(kit: KitStyle, label: impl Into<SharedString>) -> Self {
        Self {
            kit,
            label: label.into(),
            tone: BadgeTone::Neutral,
        }
    }

    /// Sets the semantic tone.
    pub fn tone(mut self, tone: BadgeTone) -> Self {
        self.tone = tone;
        self
    }
}

impl IntoElement for Badge {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self { kit, label, tone } = self;
        let (bg, fg): (Rgba, Rgba) = match tone {
            BadgeTone::Neutral => (kit.surface_alt, kit.text_secondary),
            BadgeTone::Accent => (kit.accent_soft, readable_on(kit.accent_soft)),
            BadgeTone::Success => (kit.success_soft, kit.success),
            BadgeTone::Warning => (kit.warning_soft, kit.warning),
            BadgeTone::Danger => (kit.danger_soft, kit.danger),
        };
        div()
            .flex()
            .items_center()
            .px(px(kit.small_spacing))
            .py(px(2.0))
            .rounded(px(kit.control_radius))
            .bg(bg)
            .text_size(px(kit.small_font_size))
            .text_color(fg)
            .child(label)
            .into_any_element()
    }
}
