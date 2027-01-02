//! In-window modal for the shared account profile.
//!
//! The profile (nickname + avatar) is stored once in the client config and is
//! used by every server that does not override it.

use std::path::PathBuf;

use gpui::{Context, Div, IntoElement, SharedString, div, prelude::*, px};

use crate::client::config::ProfileConfig;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::theme::Theme;
use crate::client::widgets::kit::{Button, ButtonSize, ButtonVariant, KitStyle, Modal};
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
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in.
    let panel_width = (420.0_f32.min((layout.width - 32.0).max(280.0))).max(220.0);
    let kit = KitStyle::from_theme(theme);

    let avatar_label = draft.avatar.as_ref().map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    });

    let mut avatar_row = div().flex().items_center().gap(px(kit.small_spacing));
    if let Some(label) = avatar_label {
        avatar_row = avatar_row.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_secondary)
                .child(label),
        );
    }
    avatar_row = avatar_row.child(
        Button::from_kit_variant(
            "account-avatar-pick",
            kit,
            "Choose avatar",
            ButtonVariant::Secondary,
        )
        .size(ButtonSize::Sm)
        .on_click(cx.listener(MainView::account_dialog_pick_avatar)),
    );
    if draft.avatar.is_some() {
        avatar_row = avatar_row.child(
            Button::from_kit_variant(
                "account-avatar-clear",
                kit,
                "Remove",
                ButtonVariant::Secondary,
            )
            .size(ButtonSize::Sm)
            .on_click(cx.listener(MainView::account_dialog_clear_avatar)),
        );
    }

    let mut modal = Modal::with_kit(
        "account-dialog-scroll",
        "account-dialog-close",
        kit,
        panel_width,
        appear,
    )
    .title("Account settings")
    .on_backdrop(cx.listener(MainView::dismiss_text_input))
    .child(label("Nickname", kit))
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
    .child(label("Avatar", kit))
    .child(avatar_row);

    if let Some(error) = draft.error.clone() {
        modal = modal.child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.danger)
                .child(error),
        );
    }

    modal
        .footer(
            Button::from_kit_variant("account-cancel", kit, "Cancel", ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(MainView::account_dialog_cancel)),
        )
        .footer(
            Button::from_kit_variant("account-save", kit, "Save", ButtonVariant::Primary)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(MainView::account_dialog_submit)),
        )
}

fn label(text: impl Into<SharedString>, kit: KitStyle) -> Div {
    div()
        .text_size(px(kit.small_font_size))
        .text_color(kit.text_secondary)
        .child(text.into())
}
