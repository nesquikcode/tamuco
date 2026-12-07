//! Small hand-built controls shared by the server dialog render pass.

use gpui::{
    App, ClickEvent, Context, Div, ElementId, IntoElement, PathBuilder, SharedString, Stateful,
    Window, canvas, div, point, prelude::*, px,
};

use crate::client::frames::main::MainView;
use crate::client::theme::Theme;

#[derive(Clone, Copy)]
pub(super) enum DialogChoice {
    Uuid,
    Key,
}

/// Hand-drawn disclosure arrow. Glyph fonts on Android lack the `▾`/`▸`
/// characters, so the arrow is painted as two strokes instead of text.
pub(super) fn chevron(open: bool, theme: &Theme) -> impl IntoElement {
    let color = theme.colors.text_secondary.rgba();

    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let cx = left + width / 2.0;
            let cy = top + height / 2.0;
            let half = width * 0.28;
            let depth = height * 0.18;

            let mut builder = PathBuilder::stroke(px(2.0));
            if open {
                builder.move_to(point(px(cx - half), px(cy - depth)));
                builder.line_to(point(px(cx), px(cy + depth)));
                builder.line_to(point(px(cx + half), px(cy - depth)));
            } else {
                builder.move_to(point(px(cx - depth), px(cy - half)));
                builder.line_to(point(px(cx + depth), px(cy)));
                builder.line_to(point(px(cx - depth), px(cy + half)));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(16.0))
}

pub(super) fn label(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .child(text.into())
}

pub(super) fn choice_button(
    id: ElementId,
    label: impl Into<SharedString>,
    selected: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let bg = if selected {
        theme.colors.accent.rgba()
    } else {
        theme.colors.input.rgba()
    };
    let fg = if selected {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_secondary.rgba()
    };
    let dot = if selected {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };
    let hover = theme.colors.hover.rgba();

    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.0))
        .px(px(theme.metrics.small_spacing + 2.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .bg(bg)
        .text_size(px(theme.metrics.small_font_size))
        .text_color(fg)
        .hover(move |style| style.bg(hover))
        .child(
            div()
                .size(px(8.0))
                .rounded_full()
                .border_1()
                .border_color(dot)
                .when(selected, |this| this.bg(dot)),
        )
        .child(label.into())
}

/// A "reuse from existing server" choice; needs the click index captured.
pub(super) fn reuse_button(
    id: ElementId,
    label: impl Into<SharedString>,
    selected: bool,
    index: usize,
    choice: DialogChoice,
    theme: &Theme,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
    let view = cx.entity();
    choice_button(id, label, selected, theme).on_click(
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

pub(super) fn action_button(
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
