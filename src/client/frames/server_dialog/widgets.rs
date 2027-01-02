//! Small helpers shared by the server dialog render pass.

use gpui::{
    App, ClickEvent, Context, Div, ElementId, IntoElement, SharedString, Window, div, prelude::*,
    px,
};

use crate::client::frames::main::MainView;
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{Chip, KitStyle};

#[derive(Clone, Copy)]
pub(super) enum DialogChoice {
    Uuid,
    Key,
}

/// Disclosure arrow from the shared vector icon set.
pub(super) fn chevron(open: bool, kit: KitStyle) -> impl IntoElement {
    icon(
        if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
        kit.text_secondary,
        16.0,
    )
}

pub(super) fn label(text: impl Into<SharedString>, kit: KitStyle) -> Div {
    div()
        .text_size(px(kit.small_font_size))
        .text_color(kit.text_secondary)
        .child(text.into())
}

/// One-of-N choice pill from the UI kit.
pub(super) fn choice_chip(
    id: ElementId,
    label: impl Into<SharedString>,
    selected: bool,
    kit: KitStyle,
) -> Chip {
    Chip::with_kit(id, kit, label).selected(selected)
}

/// A "reuse from existing server" choice; needs the click index captured.
pub(super) fn reuse_button(
    id: ElementId,
    label: impl Into<SharedString>,
    selected: bool,
    index: usize,
    choice: DialogChoice,
    kit: KitStyle,
    cx: &mut Context<MainView>,
) -> Chip {
    let view = cx.entity();
    choice_chip(id, label, selected, kit).on_click(
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| {
                match choice {
                    DialogChoice::Uuid => view.dialog_set_uuid(Some(index)),
                    DialogChoice::Key => view.dialog_set_key(Some(index)),
                }
                cx.notify();
            });
        },
    )
}
