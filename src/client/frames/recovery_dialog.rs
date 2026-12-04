//! First-connection recovery-password modal.
//!
//! The server returns `ConnectionAccess::REGISTERING` for a new client. The
//! network worker keeps that connection open and waits for a password from
//! this dialog, then sends `SetRecovery`.

use gpui::{Context, Div, IntoElement, SharedString, Stateful, div, prelude::*, px};

use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::net::RegistrationRequest;
use crate::client::theme::Theme;

pub fn overlay(
    theme: &Theme,
    layout: Layout,
    request: &RegistrationRequest,
    password: &str,
    error: Option<&str>,
    pending: bool,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let panel_width = 420.0_f32.min((layout.width - 32.0).max(280.0));
    let backdrop = gpui::Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5,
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

    let placeholder = password.is_empty();
    let shown = if placeholder {
        "recovery password".to_string()
    } else {
        "*".repeat(password.chars().count())
    };
    let field_color = if placeholder {
        theme.colors.text_muted.rgba()
    } else {
        theme.colors.text_primary.rgba()
    };

    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(backdrop)
        .occlude()
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(MainView::focus_keys))
        .child(
            div()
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
                    div()
                        .id("recovery-input")
                        .flex()
                        .items_center()
                        .h(px(36.0))
                        .px(px(theme.metrics.spacing))
                        .rounded(px(6.0))
                        .bg(theme.colors.input.rgba())
                        .border_1()
                        .border_color(theme.colors.accent.rgba())
                        .text_size(px(theme.metrics.font_size))
                        .text_color(field_color)
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(MainView::toggle_recovery_keyboard),
                        )
                        .child(shown)
                        .child(
                            div()
                                .w(px(1.0))
                                .h(px(theme.metrics.font_size + 4.0))
                                .ml(px(1.0))
                                .bg(theme.colors.text_primary.rgba()),
                        ),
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
