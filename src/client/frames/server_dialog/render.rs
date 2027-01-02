//! The overlay render pass of the add/edit-server dialog.

use gpui::{Context, ElementId, IntoElement, div, prelude::*, px};
use std::time::Instant;

use crate::client::config::ClientConfig;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::theme::Theme;
use crate::client::widgets::kit::{Button, ButtonSize, ButtonVariant, KitStyle, Modal};
use crate::client::widgets::text_input::TextField;

use super::draft::{DialogField, ServerDialogDraft};
use super::widgets::{DialogChoice, chevron, choice_chip, label, reuse_button};

/// Full-window dimming overlay with the centered dialog panel.
///
/// `now` samples the draft's own section tweens (the "Advanced" reveal); the
/// dialog's open/close fade stays `appear`.
pub fn overlay(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    draft: &ServerDialogDraft,
    appear: f32,
    now: Instant,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    let advanced = draft.advanced_anim.value(now).clamp(0.0, 1.0);
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in.
    let panel_width = (420.0_f32.min((layout.width - 32.0).max(280.0))).max(220.0);
    let kit = KitStyle::from_theme(theme);

    let mut uuid_choices = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(kit.small_spacing))
        .child(
            choice_chip(
                ElementId::named_usize("uuid-source", 0),
                "New UUID",
                draft.uuid_reuse.is_none(),
                kit,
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
            kit,
            cx,
        ));
    }

    let mut key_choices = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(kit.small_spacing))
        .child(
            choice_chip(
                ElementId::named_usize("key-source", 0),
                "New key",
                draft.key_pin.is_none(),
                kit,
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
            kit,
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

    let mut modal = Modal::with_kit(
        "server-dialog-scroll",
        "server-dialog-close",
        kit,
        panel_width,
        appear,
    )
    .title(title)
    .on_backdrop(cx.listener(MainView::dismiss_text_input))
    .child(label("Name", kit))
    .child(
        TextField::new("dialog-name", theme, draft.name.clone(), "My server")
            .focused(name_focused)
            .editing(draft.edit)
            .on_activate(field_activate(cx, EditTarget::Server(DialogField::Name)))
            .on_drag(field_drag(cx, EditTarget::Server(DialogField::Name)))
            .on_context(field_context(cx, EditTarget::Server(DialogField::Name))),
    )
    .child(label("Address", kit))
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
    .child(label("Username", kit))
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
        Button::from_kit_variant("dialog-advanced", kit, "Advanced", ButtonVariant::Secondary)
            .size(ButtonSize::Sm)
            .full_width()
            .trailing(chevron(draft.advanced_open, kit))
            .on_click(cx.listener(MainView::dialog_toggle_advanced)),
    );

    // The advanced section stays mounted while its reveal tween fades out, so
    // closing it is a fade + slide instead of a jump. It is one block laid out
    // with the modal's own gap, faded with its paint opacity and shifted a few
    // px down while hidden (opacity + offset only, like the modal itself; no
    // height tween, which would re-wrap every label in the panel per frame).
    if draft.advanced_open || advanced > 0.001 {
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(kit.spacing))
            .opacity(advanced)
            .mt(px((1.0 - advanced) * 8.0));

        section = section.child(label("Profile", kit)).child(
            div()
                .flex()
                .items_center()
                .gap(px(kit.small_spacing))
                .child(
                    choice_chip(
                        ElementId::Name("dialog-profile-shared".into()),
                        "Shared",
                        !draft.profile_separate,
                        kit,
                    )
                    .on_click(cx.listener(MainView::dialog_profile_shared)),
                )
                .child(
                    choice_chip(
                        ElementId::Name("dialog-profile-separate".into()),
                        "Separate",
                        draft.profile_separate,
                        kit,
                    )
                    .on_click(cx.listener(MainView::dialog_profile_separate)),
                ),
        );

        if draft.profile_separate {
            let mut avatar_row = div().flex().items_center().gap(px(kit.small_spacing));
            if let Some(label) = profile_avatar_label {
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
                    "dialog-avatar-pick",
                    kit,
                    "Choose avatar",
                    ButtonVariant::Secondary,
                )
                .size(ButtonSize::Sm)
                .on_click(cx.listener(MainView::dialog_pick_avatar)),
            );
            if draft.profile_avatar.is_some() {
                avatar_row = avatar_row.child(
                    Button::from_kit_variant(
                        "dialog-avatar-clear",
                        kit,
                        "Remove",
                        ButtonVariant::Secondary,
                    )
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(MainView::dialog_clear_avatar)),
                );
            }

            section = section
                .child(label("Nickname", kit))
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
                .child(avatar_row);
        }

        if editing.is_none() {
            section = section
                .child(label("Client UUID", kit))
                .child(uuid_choices)
                .child(label("Server key", kit))
                .child(key_choices);
        } else {
            let pinned = config
                .servers
                .get(editing.unwrap())
                .is_some_and(|server| server.pinned_server_key.is_some());

            if pinned {
                section = section.child(
                    choice_chip(
                        ElementId::Name("dialog-clear-pin".into()),
                        "Clear pinned key",
                        draft.clear_pin,
                        kit,
                    )
                    .on_click(cx.listener(MainView::dialog_toggle_clear_pin)),
                );
            }
        }

        section = section.child(
            choice_chip(
                ElementId::Name("dialog-auto-connect".into()),
                "Connect automatically",
                draft.auto_connect,
                kit,
            )
            .on_click(cx.listener(MainView::dialog_toggle_auto_connect)),
        );

        modal = modal.child(section);
    }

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
            Button::from_kit_variant("dialog-cancel", kit, "Cancel", ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(MainView::dialog_cancel)),
        )
        .footer(
            Button::from_kit_variant(
                "dialog-submit",
                kit,
                if editing.is_some() { "Save" } else { "Add" },
                ButtonVariant::Primary,
            )
            .size(ButtonSize::Sm)
            .on_click(cx.listener(MainView::dialog_submit_click)),
        )
}
