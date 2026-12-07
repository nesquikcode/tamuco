//! In-window modal for creating a chat.
//!
//! The dialog collects a name, an optional description, an optional avatar
//! file (hashed to its sha256 before submit) and a list of members addressed
//! by username or UUID. Submitting stores a [`crate::client::net::ChatCreateRequest`];
//! the session worker sends it and the dialog watches the outcome.

use std::path::PathBuf;

use gpui::{
    App, ClickEvent, Context, Div, ElementId, IntoElement, SharedString, Stateful, Window, div,
    prelude::*, px,
};
use uuid::Uuid;

use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::theme::Theme;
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
    let panel_width =
        (440.0_f32.min((layout.width - 32.0).max(300.0)) * (0.92 + 0.08 * appear)).max(240.0);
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

    let name_focused = draft.focused && draft.field == ChatField::Name;
    let description_focused = draft.focused && draft.field == ChatField::Description;
    let members_focused = draft.focused && draft.field == ChatField::Members;

    let avatar_label = draft.avatar_path.as_ref().map(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string())
    });

    let mut field_area = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .child(label("Name", theme))
        .child(
            TextField::new("chat-name", theme, draft.name.clone(), "Chat name")
                .focused(name_focused)
                .editing(draft.edit)
                .on_activate(field_activate(cx, EditTarget::Chat(ChatField::Name)))
                .on_drag(field_drag(cx, EditTarget::Chat(ChatField::Name)))
                .on_context(field_context(cx, EditTarget::Chat(ChatField::Name))),
        )
        .child(label("Description", theme))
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
        .child(label("Avatar", theme))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .child(
                    choice_button(
                        ElementId::Name("chat-avatar-choose".into()),
                        "Choose avatar",
                        draft.avatar_path.is_some(),
                        theme,
                    )
                    .on_click(cx.listener(MainView::chat_dialog_pick_avatar)),
                )
                .when(
                    draft.avatar_path.is_some() || draft.avatar_sha256.is_some(),
                    |this| {
                        this.child(
                            choice_button(
                                ElementId::Name("chat-avatar-none".into()),
                                "None",
                                draft.avatar_path.is_none(),
                                theme,
                            )
                            .on_click(cx.listener(MainView::chat_dialog_clear_avatar)),
                        )
                    },
                )
                .when_some(avatar_label, |this, label| {
                    this.child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_size(px(theme.metrics.small_font_size))
                            .text_color(theme.colors.text_secondary.rgba())
                            .child(label),
                    )
                }),
        )
        .child(label("Members", theme))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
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
                    action_button("chat-member-add", "Add", theme, false)
                        .on_click(cx.listener(MainView::chat_dialog_add_member)),
                ),
        );

    for entry in &draft.members {
        let index = entry.raw.clone();
        field_area = field_area.child(member_chip(index, theme, cx));
    }

    let field_area = field_area.when_some(draft.error.clone(), |this, error| {
        this.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .child(error),
        )
    });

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
            // The panel is opaque and horizontally centered, so dimming only
            // the strips outside it (plus the corner-radius inset) is enough
            // (drawer pattern). The strip is an absolute child behind the
            // panel so the centering container keeps its full hit area.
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
                .w(px(panel_width))
                .opacity(appear)
                .mt(px((1.0 - appear) * 14.0))
                .max_h(px((layout.height - 40.0).max(240.0)))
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
                        .child("New chat"),
                )
                .child(field_area)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(theme.metrics.small_spacing))
                        .child(
                            action_button("chat-cancel", "Cancel", theme, false)
                                .on_click(cx.listener(MainView::chat_dialog_cancel)),
                        )
                        .child(
                            action_button(
                                "chat-submit",
                                if draft.pending {
                                    "Creating…"
                                } else {
                                    "Create"
                                },
                                theme,
                                true,
                            )
                            .on_click(cx.listener(MainView::chat_dialog_submit)),
                        ),
                ),
        )
}

fn member_chip(raw: String, theme: &Theme, cx: &mut Context<MainView>) -> impl IntoElement {
    let view = cx.entity();
    let chip_id = gpui::ElementId::Name(format!("chat-member-chip-{raw}").into());
    let remove_id = gpui::ElementId::Name(format!("chat-member-remove-{raw}").into());
    div()
        .id(chip_id)
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .px(px(theme.metrics.small_spacing + 2.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .bg(theme.colors.input.rgba())
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .child(raw.clone())
        .child(
            div()
                .id(remove_id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(16.0))
                .rounded(px(3.0))
                .text_color(theme.colors.text_muted.rgba())
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    cx.stop_propagation();
                    let value = raw.clone();
                    let _ = view.update(cx, |view, cx| {
                        view.chat_dialog_remove_member_value(value, cx);
                    });
                })
                .child("×"),
        )
}

fn label(text: impl Into<SharedString>, theme: &Theme) -> Div {
    div()
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .child(text.into())
}

fn choice_button(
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
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(28.0))
        .px(px(theme.metrics.spacing))
        .rounded(px(4.0))
        .bg(bg)
        .text_size(px(theme.metrics.small_font_size))
        .text_color(fg)
        .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
        .child(label.into())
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
    let fg = if primary {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_secondary.rgba()
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(30.0))
        .px(px(theme.metrics.spacing))
        .rounded(px(4.0))
        .bg(bg)
        .text_size(px(theme.metrics.small_font_size))
        .text_color(fg)
        .hover(|style| style.bg(hover))
        .child(label.into())
}
