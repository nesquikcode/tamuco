//! First-connection recovery-password modal.
//!
//! The server returns `ConnectionAccess::REGISTERING` for a new client. The
//! network worker keeps that connection open and waits for a password from
//! this dialog, then sends `SetRecovery`.

use gpui::{Context, IntoElement, div, prelude::*, px};

use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::net::RegistrationRequest;
use crate::client::theme::Theme;
use crate::client::widgets::kit::{Button, ButtonSize, ButtonVariant, KitStyle, Modal};
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::TextField;

pub fn overlay(
    theme: &Theme,
    layout: Layout,
    request: &RegistrationRequest,
    password: &str,
    cursor: TextCursor,
    error: Option<&str>,
    pending: bool,
    focused: bool,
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

    let title = if request.recovery {
        "Enter recovery password"
    } else {
        "Set recovery password"
    };
    let context = if request.recovery {
        format!("Existing key for {}", request.name)
    } else {
        format!("First connection to {}", request.name)
    };
    let action = if request.recovery {
        "Recover"
    } else {
        "Set password"
    };
    let busy = if request.recovery {
        "Recovering..."
    } else {
        "Setting..."
    };

    let mut modal = Modal::with_kit(
        "recovery-scroll",
        "recovery-close",
        kit,
        panel_width,
        appear,
    )
    .title(title)
    .on_backdrop(cx.listener(MainView::dismiss_text_input))
    .child(
        div()
            .text_size(px(kit.small_font_size))
            .text_color(kit.text_secondary)
            .child(context),
    )
    .child(
        div()
            .text_size(px(kit.small_font_size))
            .text_color(kit.text_muted)
            .child(request.address.clone()),
    )
    .child(
        TextField::new(
            "recovery-input",
            theme,
            password.to_string(),
            "recovery password",
        )
        .masked()
        .focused(focused)
        .editing(cursor)
        .on_activate(field_activate(cx, EditTarget::Recovery))
        .on_drag(field_drag(cx, EditTarget::Recovery))
        .on_context(field_context(cx, EditTarget::Recovery)),
    );

    if let Some(error) = error {
        modal = modal.child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.danger)
                .child(error.to_string()),
        );
    }

    modal.footer(
        Button::from_kit_variant(
            "recovery-submit",
            kit,
            if pending { busy } else { action },
            ButtonVariant::Primary,
        )
        .size(ButtonSize::Sm)
        .disabled(pending)
        .on_click(cx.listener(MainView::submit_recovery_click)),
    )
}
