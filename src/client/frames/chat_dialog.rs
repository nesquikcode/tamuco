//! In-window modal for creating a chat.
//!
//! The dialog collects a name, an optional description, an optional avatar
//! file (hashed to its sha256 before submit) and a list of members addressed
//! by username or UUID. Submitting stores a [`crate::client::net::ChatCreateRequest`];
//! the session worker sends it and the dialog watches the outcome.

use std::path::PathBuf;

use gpui::{
    App, ClickEvent, Context, Div, ElementId, IntoElement, SharedString, Window, div, prelude::*,
    px,
};
use uuid::Uuid;

use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::theme::Theme;
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{
    Button, ButtonSize, ButtonVariant, Chip, IconButton, KitStyle, Modal,
};
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::TextField;

/// Which text field of the create-chat dialog receives typing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatField {
    Name,
    Description,
    Members,
}

/// One added member: either a UUID or a username that the server resolves.
#[derive(Clone)]
pub struct MemberEntry {
    pub raw: String,
    pub uuid: Option<Uuid>,
    pub username: Option<String>,
}

impl MemberEntry {
    pub fn parse(raw: String) -> Self {
        let raw = raw.trim().to_string();
        if let Ok(uuid) = raw.parse::<Uuid>() {
            Self {
                raw,
                uuid: Some(uuid),
                username: None,
            }
        } else {
            Self {
                raw: raw.clone(),
                uuid: None,
                username: Some(raw),
            }
        }
    }
}

/// Draft state while the create-chat dialog is open.
#[derive(Clone)]
pub struct ChatCreateDraft {
    pub name: String,
    pub description: String,
    pub avatar_path: Option<PathBuf>,
    pub avatar_sha256: Option<String>,
    pub field: ChatField,
    /// Whether one of the text fields owns keyboard focus.
    pub focused: bool,
    /// Caret and selection of the focused field.
    pub edit: TextCursor,
    pub members_raw: String,
    pub members: Vec<MemberEntry>,
    pub error: Option<String>,
    /// `true` while a creation waits for the server response.
    pub pending: bool,
}

impl Default for ChatCreateDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            avatar_path: None,
            avatar_sha256: None,
            field: ChatField::Name,
            focused: false,
            edit: TextCursor::default(),
            members_raw: String::new(),
            members: Vec::new(),
            error: None,
            pending: false,
        }
    }
}

/// Full-window dimming overlay with the centered chat form.
pub fn overlay(
    theme: &Theme,
    layout: Layout,
    draft: &ChatCreateDraft,
    appear: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in.
    let panel_width = (440.0_f32.min((layout.width - 32.0).max(300.0))).max(240.0);
    let kit = KitStyle::from_theme(theme);

    let name_focused = draft.focused && draft.field == ChatField::Name;
    let description_focused = draft.focused && draft.field == ChatField::Description;
    let members_focused = draft.focused && draft.field == ChatField::Members;

    let avatar_label = draft.avatar_path.as_ref().map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    });

    let mut avatar_row = div()
        .flex()
        .items_center()
        .gap(px(kit.small_spacing))
        .child(
            Chip::with_kit(
                ElementId::Name("chat-avatar-choose".into()),
                kit,
                "Choose avatar",
            )
            .selected(draft.avatar_path.is_some())
            .on_click(cx.listener(MainView::chat_dialog_pick_avatar)),
        );
    if draft.avatar_path.is_some() || draft.avatar_sha256.is_some() {
        avatar_row = avatar_row.child(
            Chip::with_kit(ElementId::Name("chat-avatar-none".into()), kit, "None")
                .selected(draft.avatar_path.is_none())
                .on_click(cx.listener(MainView::chat_dialog_clear_avatar)),
        );
    }
    if let Some(label) = avatar_label {
        avatar_row = avatar_row.child(
            div()
                .flex_1()
                .truncate()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_secondary)
                .child(label),
        );
    }

    let mut field_area = div()
        .flex()
        .flex_col()
        .child(label("Name", kit))
        .child(
            TextField::new("chat-name", theme, draft.name.clone(), "Chat name")
                .focused(name_focused)
                .editing(draft.edit)
                .on_activate(field_activate(cx, EditTarget::Chat(ChatField::Name)))
                .on_drag(field_drag(cx, EditTarget::Chat(ChatField::Name)))
                .on_context(field_context(cx, EditTarget::Chat(ChatField::Name))),
        )
        .child(label("Description", kit))
        .child(
            TextField::new(
                "chat-description",
                theme,
                draft.description.clone(),
                "Optional description",
            )
            .focused(description_focused)
            .editing(draft.edit)
            .on_activate(field_activate(cx, EditTarget::Chat(ChatField::Description)))
            .on_drag(field_drag(cx, EditTarget::Chat(ChatField::Description)))
            .on_context(field_context(cx, EditTarget::Chat(ChatField::Description))),
        )
        .child(label("Avatar", kit))
        .child(avatar_row)
        .child(label("Members", kit))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(kit.small_spacing))
                .child(
                    TextField::new(
                        "chat-members",
                        theme,
                        draft.members_raw.clone(),
                        "username or UUID",
                    )
                    .focused(members_focused)
                    .editing(draft.edit)
                    .grow()
                    .on_activate(field_activate(cx, EditTarget::Chat(ChatField::Members)))
                    .on_drag(field_drag(cx, EditTarget::Chat(ChatField::Members)))
                    .on_context(field_context(cx, EditTarget::Chat(ChatField::Members))),
                )
                .child(
                    Button::from_kit_variant(
                        "chat-member-add",
                        kit,
                        "Add",
                        ButtonVariant::Secondary,
                    )
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(MainView::chat_dialog_add_member)),
                ),
        );

    for entry in &draft.members {
        let index = entry.raw.clone();
        field_area = field_area.child(member_chip(index, kit, cx));
    }

    if let Some(error) = draft.error.clone() {
        field_area = field_area.child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.danger)
                .child(error),
        );
    }

    Modal::with_kit(
        "chat-dialog-scroll",
        "chat-dialog-close",
        kit,
        panel_width,
        appear,
    )
    .title("New chat")
    .on_backdrop(cx.listener(MainView::dismiss_text_input))
    .child(field_area)
    .footer(
        Button::from_kit_variant("chat-cancel", kit, "Cancel", ButtonVariant::Secondary)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(MainView::chat_dialog_cancel)),
    )
    .footer(
        Button::from_kit_variant(
            "chat-submit",
            kit,
            if draft.pending {
                "Creating…"
            } else {
                "Create"
            },
            ButtonVariant::Primary,
        )
        .size(ButtonSize::Sm)
        .on_click(cx.listener(MainView::chat_dialog_submit)),
    )
}

fn member_chip(raw: String, kit: KitStyle, cx: &mut Context<MainView>) -> impl IntoElement {
    let view = cx.entity();
    let chip_id = ElementId::Name(format!("chat-member-chip-{raw}").into());
    let remove_id = ElementId::Name(format!("chat-member-remove-{raw}").into());
    div()
        .id(chip_id)
        .flex()
        .items_center()
        .gap(px(kit.small_spacing))
        .pl(px(kit.small_spacing + 2.0))
        .pr(px(2.0))
        .py(px(2.0))
        .rounded(px(kit.control_radius))
        .bg(kit.input)
        .text_size(px(kit.small_font_size))
        .text_color(kit.text_secondary)
        .child(raw.clone())
        .child(
            IconButton::with_kit(remove_id, kit)
                .size(20.0)
                .child(icon(Icon::Close, kit.text_muted, 10.0))
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    let value = raw.clone();
                    let _ = view.update(cx, |view, cx| {
                        view.chat_dialog_remove_member_value(value, cx);
                    });
                }),
        )
}

fn label(text: impl Into<SharedString>, kit: KitStyle) -> Div {
    div()
        .text_size(px(kit.small_font_size))
        .text_color(kit.text_secondary)
        .child(text.into())
}
