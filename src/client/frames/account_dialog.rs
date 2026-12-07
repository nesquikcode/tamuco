//! In-window modal for the shared account profile.
//!
//! The profile (nickname + avatar) is stored once in the client config and is
//! used by every server that does not override it.

use std::path::PathBuf;

use gpui::{Context, Div, IntoElement, SharedString, Stateful, div, prelude::*, px};

use crate::client::config::ProfileConfig;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::theme::Theme;
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::TextField;

/// Draft state while the account dialog is open.
#[derive(Clone)]
pub struct AccountDialogDraft {
    pub nickname: String,
    pub avatar: Option<PathBuf>,
    pub error: Option<String>,
    /// Whether the nickname field owns keyboard focus.
    pub focused: bool,
    /// Caret and selection of the nickname field.
    pub edit: TextCursor,
}

impl AccountDialogDraft {
    pub fn new(profile: &ProfileConfig) -> Self {
        Self {
            nickname: profile.nickname.clone().unwrap_or_default(),
            avatar: profile.avatar.clone(),
            error: None,
            focused: false,
            edit: TextCursor::default(),
        }
    }
}

/// Full-window dimming overlay with the centered account form.
pub fn overlay(
    theme: &Theme,
    layout: Layout,
    draft: &AccountDialogDraft,
    appear: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    let panel_width =
        (420.0_f32.min((layout.width - 32.0).max(280.0)) * (0.92 + 0.08 * appear)).max(220.0);
    // The panel is opaque and horizontally centered, so dimming only the strips
    // outside it (plus the corner-radius inset) is enough (drawer pattern).
    let inset = theme.metrics.corner_radius + 1.0;
    let scrim_left = (layout.width - panel_width) / 2.0 - inset;
    let backdrop = gpui::Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5 * appear,
    };

    let avatar_label = draft.avatar.as_ref().map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    });

    let panel = div()
        .w(px(panel_width))
        .opacity(appear)
        .mt(px((1.0 - appear) * 14.0))
        .flex()
        .flex_col()
        .gap(px(theme.metrics.spacing))
        .p(px(theme.metrics.spacing + 4.0))
        .rounded(px(theme.metrics.corner_radius))
        .bg(theme.colors.chat_list.rgba())
        .border_1()
        .border_color(theme.colors.divider.rgba())
        .child(
            div()
                .text_size(px(theme.metrics.title_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child("Account settings"),
        )
        .child(label("Nickname", theme))
        .child(
            TextField::new(
                "account-nickname",
                theme,
                draft.nickname.clone(),
                "Display name",
            )
            .focused(draft.focused)
            .editing(draft.edit)
            .on_activate(field_activate(cx, EditTarget::Account))
            .on_drag(field_drag(cx, EditTarget::Account))
            .on_context(field_context(cx, EditTarget::Account)),
        )
        .child(label("Avatar", theme))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .when_some(avatar_label, |this, label| {
                    this.child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(theme.metrics.small_font_size))
                            .text_color(theme.colors.text_secondary.rgba())
                            .child(label),
                    )
                })
                .child(
                    action_button("account-avatar-pick", "Choose avatar", theme, false)
                        .on_click(cx.listener(MainView::account_dialog_pick_avatar)),
                )
                .when(draft.avatar.is_some(), |this| {
                    this.child(
                        action_button("account-avatar-clear", "Remove", theme, false)
                            .on_click(cx.listener(MainView::account_dialog_clear_avatar)),
                    )
                }),
        )
        .when_some(draft.error.clone(), |this, error| {
            this.child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.danger.rgba())
                    .child(error),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(theme.metrics.small_spacing))
                .child(
                    action_button("account-cancel", "Cancel", theme, false)
                        .on_click(cx.listener(MainView::account_dialog_cancel)),
                )
                .child(
                    action_button("account-save", "Save", theme, true)
                        .on_click(cx.listener(MainView::account_dialog_submit)),
                ),
        );

    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(MainView::dismiss_text_input),
        )
        .child(
            // The panel is opaque and horizontally centered, so dimming only
            // the strips outside it (plus the corner-radius inset) is enough
            // (drawer pattern). The strip is an absolute child behind the
            // scroll container so the centered panel keeps its layout.
            div()
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .h_full()
                .left(px(scrim_left))
                .bg(backdrop),
        )
        .child(
            div()
                .id("account-dialog-scroll")
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .py(px(theme.metrics.spacing))
                .child(panel.flex_shrink_0()),
        )
}

fn label(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .child(text.into())
}

fn action_button(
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
