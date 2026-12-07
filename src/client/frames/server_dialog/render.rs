//! The overlay render pass of the add/edit-server dialog.

use gpui::{Context, ElementId, IntoElement, div, prelude::*, px};

use crate::client::config::ClientConfig;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::theme::Theme;
use crate::client::widgets::text_input::TextField;

use super::draft::{DialogField, ServerDialogDraft};
use super::widgets::{DialogChoice, action_button, chevron, choice_button, label, reuse_button};

/// Full-window dimming overlay with the centered dialog panel.
pub fn overlay(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    draft: &ServerDialogDraft,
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

    let mut uuid_choices = div()
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .child(
            choice_button(
                ElementId::named_usize("uuid-source", 0),
                "New UUID",
                draft.uuid_reuse.is_none(),
                theme,
            )
            .on_click(cx.listener(MainView::dialog_uuid_new)),
        );

    for (index, server) in config.servers.iter().enumerate() {
        uuid_choices = uuid_choices.child(reuse_button(
            ElementId::named_usize("uuid-source", index + 1),
            server.name.clone(),
            draft.uuid_reuse == Some(index),
            index,
            DialogChoice::Uuid,
            theme,
            cx,
        ));
    }

    let mut key_choices = div()
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .child(
            choice_button(
                ElementId::named_usize("key-source", 0),
                "New key",
                draft.key_pin.is_none(),
                theme,
            )
            .on_click(cx.listener(MainView::dialog_key_new)),
        );

    for (index, server) in config.servers.iter().enumerate() {
        if server.pinned_server_key.is_none() {
            continue;
        }
        key_choices = key_choices.child(reuse_button(
            ElementId::named_usize("key-source", index + 1),
            server.name.clone(),
            draft.key_pin == Some(index),
            index,
            DialogChoice::Key,
            theme,
            cx,
        ));
    }

    let editing = draft.edit_index;
    let title = if editing.is_some() {
        "Edit server"
    } else {
        "Add server"
    };

    let name_focused = draft.focused && draft.field == DialogField::Name;
    let host_focused = draft.focused && draft.field == DialogField::Address;
    let username_focused = draft.focused && draft.field == DialogField::Username;
    let profile_nickname_focused = draft.focused && draft.field == DialogField::ProfileNickname;

    let profile_avatar_label = draft.profile_avatar.as_ref().map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    });

    let mut panel = div()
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
        .child(label("Name", theme))
        .child(
            TextField::new("dialog-name", theme, draft.name.clone(), "My server")
                .focused(name_focused)
                .editing(draft.edit)
                .on_activate(field_activate(cx, EditTarget::Server(DialogField::Name)))
                .on_drag(field_drag(cx, EditTarget::Server(DialogField::Name)))
                .on_context(field_context(cx, EditTarget::Server(DialogField::Name))),
        )
        .child(label("Address", theme))
        .child(
            TextField::new(
                "dialog-address",
                theme,
                draft.host_port.clone(),
                "127.0.0.1:8080",
            )
            .focused(host_focused)
            .editing(draft.edit)
            .on_activate(field_activate(cx, EditTarget::Server(DialogField::Address)))
            .on_drag(field_drag(cx, EditTarget::Server(DialogField::Address)))
            .on_context(field_context(cx, EditTarget::Server(DialogField::Address))),
        )
        .child(label("Username", theme))
        .child(
            TextField::new("dialog-username", theme, draft.username.clone(), "optional")
                .focused(username_focused)
                .editing(draft.edit)
                .on_activate(field_activate(
                    cx,
                    EditTarget::Server(DialogField::Username),
                ))
                .on_drag(field_drag(cx, EditTarget::Server(DialogField::Username)))
                .on_context(field_context(cx, EditTarget::Server(DialogField::Username))),
        )
        .child(
            div()
                .id("dialog-advanced")
                .flex()
                .items_center()
                .justify_between()
                .h(px(32.0))
                .px(px(theme.metrics.spacing))
                .rounded(px(6.0))
                .bg(theme.colors.input.rgba())
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(cx.listener(MainView::dialog_toggle_advanced))
                .child("Advanced")
                .child(chevron(draft.advanced_open, theme)),
        );

    if draft.advanced_open {
        panel = panel.child(label("Profile", theme)).child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .child(
                    choice_button(
                        ElementId::Name("dialog-profile-shared".into()),
                        "Shared",
                        !draft.profile_separate,
                        theme,
                    )
                    .on_click(cx.listener(MainView::dialog_profile_shared)),
                )
                .child(
                    choice_button(
                        ElementId::Name("dialog-profile-separate".into()),
                        "Separate",
                        draft.profile_separate,
                        theme,
                    )
                    .on_click(cx.listener(MainView::dialog_profile_separate)),
                ),
        );

        if draft.profile_separate {
            panel = panel
                .child(label("Nickname", theme))
                .child(
                    TextField::new(
                        "dialog-profile-nickname",
                        theme,
                        draft.profile_nickname.clone(),
                        "optional",
                    )
                    .focused(profile_nickname_focused)
                    .editing(draft.edit)
                    .on_activate(field_activate(
                        cx,
                        EditTarget::Server(DialogField::ProfileNickname),
                    ))
                    .on_drag(field_drag(
                        cx,
                        EditTarget::Server(DialogField::ProfileNickname),
                    ))
                    .on_context(field_context(
                        cx,
                        EditTarget::Server(DialogField::ProfileNickname),
                    )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme.metrics.small_spacing))
                        .when_some(profile_avatar_label, |this, label| {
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
                            action_button("dialog-avatar-pick", "Choose avatar", theme, false)
                                .on_click(cx.listener(MainView::dialog_pick_avatar)),
                        )
                        .when(draft.profile_avatar.is_some(), |this| {
                            this.child(
                                action_button("dialog-avatar-clear", "Remove", theme, false)
                                    .on_click(cx.listener(MainView::dialog_clear_avatar)),
                            )
                        }),
                );
        }

        if editing.is_none() {
            panel = panel
                .child(label("Client UUID", theme))
                .child(uuid_choices)
                .child(label("Server key", theme))
                .child(key_choices);
        } else {
            let pinned = config
                .servers
                .get(editing.unwrap())
                .is_some_and(|server| server.pinned_server_key.is_some());

            panel = panel.when(pinned, |this| {
                this.child(
                    choice_button(
                        ElementId::Name("dialog-clear-pin".into()),
                        "Clear pinned key",
                        draft.clear_pin,
                        theme,
                    )
                    .on_click(cx.listener(MainView::dialog_toggle_clear_pin)),
                )
            });
        }

        panel = panel.child(
            choice_button(
                ElementId::Name("dialog-auto-connect".into()),
                "Connect automatically",
                draft.auto_connect,
                theme,
            )
            .on_click(cx.listener(MainView::dialog_toggle_auto_connect)),
        );
    }

    panel = panel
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
                    action_button("dialog-cancel", "Cancel", theme, false)
                        .on_click(cx.listener(MainView::dialog_cancel)),
                )
                .child(
                    action_button(
                        "dialog-submit",
                        if editing.is_some() { "Save" } else { "Add" },
                        theme,
                        true,
                    )
                    .on_click(cx.listener(MainView::dialog_submit_click)),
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
                .id("server-dialog-scroll")
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .items_center()
                .py(px(theme.metrics.spacing))
                .child(panel.flex_shrink_0()),
        )
}
