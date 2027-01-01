//! First-connection recovery-password modal.
//!
//! The server returns `ConnectionAccess::REGISTERING` for a new client. The
//! network worker keeps that connection open and waits for a password from
//! this dialog, then sends `SetRecovery`.

use gpui::{Context, Div, IntoElement, SharedString, Stateful, div, prelude::*, px};

use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::net::RegistrationRequest;
use crate::client::theme::Theme;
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
    let backdrop = gpui::Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5 * appear,
    };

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

    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(MainView::dismiss_text_input),
        )
        .child(
            // Dim the whole backdrop. The panel is opaque and is painted above
            // this child, so clipping the scrim to the panel strip left the
            // margins and the area above/below a content-sized panel bright;
            // one full-window blend while a modal is open is exact.
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .bg(backdrop),
        )
        .child(
            div()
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
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_secondary.rgba())
                        .child(context),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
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
                )
                .when_some(error.map(str::to_string), |this, error| {
                    this.child(
                        div()
                            .text_size(px(theme.metrics.small_font_size))
                            .text_color(theme.colors.danger.rgba())
                            .child(error),
                    )
                })
                .child(
                    div().flex().items_center().justify_end().child(
                        action_button(
                            "recovery-submit",
                            if pending { busy } else { action },
                            theme,
                        )
                        .when(!pending, |this| {
                            this.on_click(cx.listener(MainView::submit_recovery_click))
                        }),
                    ),
                ),
        )
}

fn action_button(id: &'static str, label: impl Into<SharedString>, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .px(px(theme.metrics.spacing + 2.0))
        .py(px(5.0))
        .rounded(px(4.0))
        .bg(theme.colors.accent.rgba())
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_primary.rgba())
        .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
        .child(label.into())
}
