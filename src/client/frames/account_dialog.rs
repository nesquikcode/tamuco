//! In-window modal for the shared account profile.
//!
//! The profile (nickname + avatar) is stored once in the client config and is
//! used by every server that does not override it.

use std::path::PathBuf;

use gpui::{Context, Div, IntoElement, SharedString, Stateful, div, prelude::*, px};

use crate::client::config::ProfileConfig;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::theme::Theme;

/// Draft state while the account dialog is open.
#[derive(Clone)]
pub struct AccountDialogDraft {
    pub nickname: String,
    pub avatar: Option<PathBuf>,
    pub error: Option<String>,
}

impl AccountDialogDraft {
    pub fn new(profile: &ProfileConfig) -> Self {
        Self {
            nickname: profile.nickname.clone().unwrap_or_default(),
            avatar: profile.avatar.clone(),
            error: None,
        }
    }
}

/// Full-window dimming overlay with the centered account form.
pub fn overlay(
    theme: &Theme,
    layout: Layout,
    draft: &AccountDialogDraft,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let panel_width = 420.0_f32.min((layout.width - 32.0).max(280.0));
    let backdrop = gpui::Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5,
    };

    let nickname_placeholder = draft.nickname.is_empty();
    let nickname_text = if nickname_placeholder {
        "Display name".to_string()
    } else {
        draft.nickname.clone()
    };
    let nickname_color = if nickname_placeholder {
        theme.colors.text_muted.rgba()
    } else {
        theme.colors.text_primary.rgba()
    };

    let avatar_label = draft.avatar.as_ref().map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    });

    let panel = div()
        .w(px(panel_width))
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
            field_box("account-nickname", theme)
                .text_color(nickname_color)
                .child(nickname_text)
                .child(caret(theme))
                .on_click(cx.listener(MainView::account_dialog_focus_nickname)),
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
        .bg(backdrop)
        .occlude()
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

fn field_box(id: &'static str, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(36.0))
        .px(px(theme.metrics.spacing))
        .rounded(px(6.0))
        .bg(theme.colors.input.rgba())
        .border_1()
        .border_color(theme.colors.accent.rgba())
        .text_size(px(theme.metrics.font_size))
}

fn caret(theme: &Theme) -> Div {
    div()
        .w(px(1.0))
        .h(px(theme.metrics.font_size + 4.0))
        .ml(px(1.0))
        .bg(theme.colors.text_primary.rgba())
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
