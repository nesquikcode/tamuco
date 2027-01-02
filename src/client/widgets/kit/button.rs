//! Buttons: [`Button`] with four emphasis levels and [`IconButton`] for the
//! upcoming icon wave.
//!
//! Both are builders that implement [`IntoElement`]. They hold a [`KitStyle`]
//! snapshot plus plain fields and build the final `Stateful<Div>` only when
//! converted, so chaining `.variant()`, `.size()`, `.disabled()`,
//! `.leading()` and `.on_click()` never needs the theme again.
//!
//! ```ignore
//! Button::new("save", &theme, "Сохранить")
//!     .variant(ButtonVariant::Primary)
//!     .on_click(cx.listener(MainView::save))
//! ```

use std::rc::Rc;

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, IntoElement, Rgba, SharedString, Stateful, Window,
    div, prelude::*, px,
};

use crate::client::theme::{Theme, mix, readable_on};

use super::{KitStyle, LabelAlign, TRANSPARENT};

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Emphasis level of a [`Button`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    /// Filled with the accent color: the main action on a surface.
    Primary,
    /// Elevated neutral fill with a border: the default button.
    Secondary,
    /// No fill until hovered: tertiary actions and inline links.
    Ghost,
    /// Filled with the danger color: destructive actions.
    Danger,
}

/// Size of a [`Button`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSize {
    /// Small: settings rows and dense toolbars.
    Sm,
    /// Medium: the standard control height (`theme.control_height()`).
    Md,
    /// Large: primary dialog actions.
    Lg,
}

struct ButtonStyle {
    bg: Rgba,
    bg_hover: Rgba,
    bg_active: Rgba,
    text: Rgba,
    text_hover: Rgba,
    border: Rgba,
    height: f32,
    padding_x: f32,
    font_size: f32,
    radius: f32,
}

fn resolve_style(
    kit: &KitStyle,
    variant: ButtonVariant,
    size: ButtonSize,
    disabled: bool,
) -> ButtonStyle {
    let (height, padding_x, font_size) = match size {
        ButtonSize::Sm => (
            (kit.control_height * 0.88).round().max(22.0),
            (kit.small_spacing * 1.8).round().max(8.0),
            kit.small_font_size,
        ),
        ButtonSize::Md => (
            kit.control_height,
            kit.spacing + kit.small_spacing,
            kit.font_size,
        ),
        ButtonSize::Lg => (
            (kit.control_height + kit.small_spacing).round(),
            kit.spacing * 2.0,
            kit.font_size + 1.0,
        ),
    };

    let mut style = match variant {
        ButtonVariant::Primary => ButtonStyle {
            bg: kit.accent,
            bg_hover: kit.accent_hover,
            bg_active: kit.accent_pressed,
            text: kit.on_accent,
            text_hover: kit.on_accent,
            border: kit.accent,
            height,
            padding_x,
            font_size,
            radius: kit.control_radius,
        },
        ButtonVariant::Secondary => ButtonStyle {
            bg: kit.surface_alt,
            bg_hover: kit.hover,
            bg_active: kit.selected,
            text: kit.text_primary,
            text_hover: kit.text_primary,
            border: kit.border,
            height,
            padding_x,
            font_size,
            radius: kit.control_radius,
        },
        ButtonVariant::Ghost => ButtonStyle {
            bg: TRANSPARENT,
            bg_hover: kit.hover,
            bg_active: kit.selected,
            text: kit.text_secondary,
            text_hover: kit.text_primary,
            border: TRANSPARENT,
            height,
            padding_x,
            font_size,
            radius: kit.control_radius,
        },
        ButtonVariant::Danger => {
            let ink = readable_on(kit.danger);
            ButtonStyle {
                bg: kit.danger,
                bg_hover: mix(kit.danger, kit.text_primary, 0.14),
                bg_active: mix(kit.danger, kit.panel, 0.22),
                text: ink,
                text_hover: ink,
                border: kit.danger,
                height,
                padding_x,
                font_size,
                radius: kit.control_radius,
            }
        }
    };

    if disabled {
        let faded = match variant {
            ButtonVariant::Primary | ButtonVariant::Danger => {
                crate::client::theme::fade(style.bg, 0.32)
            }
            ButtonVariant::Secondary => crate::client::theme::fade(style.bg, 0.6),
            ButtonVariant::Ghost => TRANSPARENT,
        };
        style.bg = faded;
        style.bg_hover = faded;
        style.bg_active = faded;
        style.text = kit.text_muted;
        style.text_hover = kit.text_muted;
        style.border = match variant {
            ButtonVariant::Secondary => crate::client::theme::fade(style.border, 0.5),
            _ => TRANSPARENT,
        };
    }

    style
}

/// Text button styled from the theme's semantic tokens.
///
/// Interactive states: rest (variant fill), hover (`accent_hover` for accent
/// fills, `hover` otherwise), pressed (`accent_pressed` / `selected`).
/// Disabled buttons drop their click handler and paint muted.
pub struct Button {
    id: ElementId,
    kit: KitStyle,
    label: SharedString,
    variant: ButtonVariant,
    size: ButtonSize,
    disabled: bool,
    full_width: bool,
    fixed_width: Option<f32>,
    label_align: LabelAlign,
    leading: Option<AnyElement>,
    trailing: Option<AnyElement>,
    on_click: Option<ClickHandler>,
}

impl Button {
    /// Creates a secondary, medium button with `label`.
    pub fn new(id: impl Into<ElementId>, theme: &Theme, label: impl Into<SharedString>) -> Self {
        Self::from_kit(id, KitStyle::from_theme(theme), label)
    }

    /// Creates a button from an already snapshotted [`KitStyle`], so composite
    /// widgets (the modal close button) reuse one snapshot per frame.
    pub fn from_kit(
        id: impl Into<ElementId>,
        kit: KitStyle,
        label: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            kit,
            label: label.into(),
            variant: ButtonVariant::Secondary,
            size: ButtonSize::Md,
            disabled: false,
            full_width: false,
            fixed_width: None,
            label_align: LabelAlign::Center,
            leading: None,
            trailing: None,
            on_click: None,
        }
    }

    /// Creates a button with an explicit variant in one call.
    pub fn with_variant(
        id: impl Into<ElementId>,
        theme: &Theme,
        label: impl Into<SharedString>,
        variant: ButtonVariant,
    ) -> Self {
        Self::new(id, theme, label).variant(variant)
    }

    /// Creates a button with an explicit variant from a pre-built
    /// [`KitStyle`] snapshot.
    pub fn from_kit_variant(
        id: impl Into<ElementId>,
        kit: KitStyle,
        label: impl Into<SharedString>,
        variant: ButtonVariant,
    ) -> Self {
        Self::from_kit(id, kit, label).variant(variant)
    }

    /// Sets the emphasis level.
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Sets the size preset.
    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// Disables the button: muted colors and no click handler.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Element slot before the label (icon, status dot).
    pub fn leading(mut self, element: impl IntoElement) -> Self {
        self.leading = Some(element.into_any_element());
        self
    }

    /// Element slot after the label (chevron, counter).
    pub fn trailing(mut self, element: impl IntoElement) -> Self {
        self.trailing = Some(element.into_any_element());
        self
    }

    /// Stretches the button across its container.
    pub fn full_width(mut self) -> Self {
        self.full_width = true;
        self
    }

    /// Fixed pixel width.
    pub fn width(mut self, width: f32) -> Self {
        self.fixed_width = Some(width);
        self
    }

    /// Label alignment inside the button; horizontal padding stays symmetric.
    pub fn label_align(mut self, align: LabelAlign) -> Self {
        self.label_align = align;
        self
    }

    /// Registers the click handler (ignored while disabled).
    pub fn on_click<F>(mut self, handler: F) -> Self
    where
        F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl IntoElement for Button {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            id,
            kit,
            label,
            variant,
            size,
            disabled,
            full_width,
            fixed_width,
            label_align,
            leading,
            trailing,
            on_click,
        } = self;
        let style = resolve_style(&kit, variant, size, disabled);

        let base = div().id(id).flex().items_center();
        let base = match label_align {
            LabelAlign::Center => base.justify_center(),
            LabelAlign::Start => base.justify_start(),
        };
        let mut el: Stateful<Div> = base
            .gap(px(kit.small_spacing))
            .h(px(style.height))
            .px(px(style.padding_x))
            .rounded(px(style.radius))
            .bg(style.bg)
            .border_1()
            .border_color(style.border)
            .text_size(px(style.font_size))
            .text_color(style.text)
            .overflow_hidden();

        if let Some(width) = fixed_width {
            el = el.w(px(width)).flex_shrink_0();
        }
        if full_width {
            el = el.w_full();
        }

        if !disabled {
            let hover = style.bg_hover;
            let text_hover = style.text_hover;
            let active = style.bg_active;
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(text_hover))
                .active(move |s| s.bg(active));
            if let Some(handler) = on_click {
                el = el.on_click(move |event, window, cx| handler(event, window, cx));
            }
        }

        if let Some(leading) = leading {
            el = el.child(leading);
        }
        el = el.child(label);
        if let Some(trailing) = trailing {
            el = el.child(trailing);
        }
        el.into_any_element()
    }
}

/// Square icon button: pass an element into [`IconButton::child`] (or a short
/// text fallback into [`IconButton::label`]) and wire
/// [`IconButton::on_click`].
pub struct IconButton {
    id: ElementId,
    kit: KitStyle,
    variant: ButtonVariant,
    size: f32,
    disabled: bool,
    child: Option<AnyElement>,
    label: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl IconButton {
    /// Creates a ghost icon button sized to the theme's control height.
    pub fn new(id: impl Into<ElementId>, theme: &Theme) -> Self {
        Self::with_kit(id, KitStyle::from_theme(theme))
    }

    /// Creates a ghost icon button from a pre-built [`KitStyle`] snapshot.
    pub fn with_kit(id: impl Into<ElementId>, kit: KitStyle) -> Self {
        Self {
            id: id.into(),
            kit,
            variant: ButtonVariant::Ghost,
            size: kit.control_height,
            disabled: false,
            child: None,
            label: None,
            on_click: None,
        }
    }

    /// Sets the emphasis level (Ghost is the default).
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// Square edge length in pixels.
    pub fn size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    /// Disables the button.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Element drawn inside the square (the future icon slot).
    pub fn child(mut self, element: impl IntoElement) -> Self {
        self.child = Some(element.into_any_element());
        self
    }

    /// Accessible label or short text fallback shown when no child is set.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Registers the click handler (ignored while disabled).
    pub fn on_click<F>(mut self, handler: F) -> Self
    where
        F: Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl IntoElement for IconButton {
    type Element = AnyElement;

    fn into_element(self) -> Self::Element {
        let Self {
            id,
            kit,
            variant,
            size,
            disabled,
            child,
            label,
            on_click,
        } = self;
        let style = resolve_style(&kit, variant, ButtonSize::Md, disabled);

        let mut el: Stateful<Div> = div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .size(px(size))
            .flex_shrink_0()
            .rounded(px(kit.control_radius))
            .bg(style.bg)
            .border_1()
            .border_color(style.border)
            .text_size(px(kit.small_font_size))
            .text_color(style.text);

        if !disabled {
            let hover = style.bg_hover;
            let text_hover = style.text_hover;
            let active = style.bg_active;
            el = el
                .cursor_pointer()
                .hover(move |s| s.bg(hover).text_color(text_hover))
                .active(move |s| s.bg(active));
            if let Some(handler) = on_click {
                el = el.on_click(move |event, window, cx| handler(event, window, cx));
            }
        }

        if let Some(child) = child {
            el = el.child(child);
        } else if let Some(label) = label {
            el = el.child(label);
        }
        el.into_any_element()
    }
}
