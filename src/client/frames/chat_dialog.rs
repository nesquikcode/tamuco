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

use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::theme::Theme;

/// Which text field of the create-chat dialog receives typing.
#[derive(Clone, Copy, PartialEq, Eq)]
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
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let panel_width = 440.0_f32.min((layout.width - 32.0).max(300.0));
    let backdrop = gpui::Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5,
    };

    let name_focused = draft.field == ChatField::Name;
    let description_focused = draft.field == ChatField::Description;
    let members_focused = draft.field == ChatField::Members;

    let name_placeholder = draft.name.is_empty();
    let name_text = if name_placeholder {
        "Chat name".to_string()
    } else {
        draft.name.clone()
    };

    let description_placeholder = draft.description.is_empty();
    let description_text = if description_placeholder {
        "Optional description".to_string()
    } else {
        draft.description.clone()
    };

    let members_placeholder = draft.members_raw.is_empty();
    let members_text = if members_placeholder {
        "username or UUID".to_string()
    } else {
        draft.members_raw.clone()
    };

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
            field_box("chat-name", name_focused, theme)
                .text_color(if name_placeholder {
                    theme.colors.text_muted.rgba()
                } else {
                    theme.colors.text_primary.rgba()
                })
                .child(name_text)
                .when(name_focused, |this| this.child(caret(theme)))
                .on_click(cx.listener(MainView::chat_dialog_focus_name)),
        )
        .child(label("Description", theme))
        .child(
            field_box("chat-description", description_focused, theme)
                .text_color(if description_placeholder {
                    theme.colors.text_muted.rgba()
                } else {
                    theme.colors.text_primary.rgba()
                })
                .child(description_text)
                .when(description_focused, |this| this.child(caret(theme)))
                .on_click(cx.listener(MainView::chat_dialog_focus_description)),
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
                    field_box("chat-members", members_focused, theme)
                        .flex_1()
                        .text_color(if members_placeholder {
                            theme.colors.text_muted.rgba()
                        } else {
                            theme.colors.text_primary.rgba()
                        })
                        .child(members_text)
                        .when(members_focused, |this| this.child(caret(theme)))
                        .on_click(cx.listener(MainView::chat_dialog_focus_members)),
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
        .bg(backdrop)
        .occlude()
        .child(
            div()
                .w(px(panel_width))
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

fn field_box(id: &'static str, focused: bool, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .h(px(36.0))
        .px(px(theme.metrics.spacing))
        .rounded(px(6.0))
        .bg(theme.colors.input.rgba())
        .border_1()
        .border_color(if focused {
            theme.colors.accent.rgba()
        } else {
            theme.colors.divider.rgba()
        })
        .text_size(px(theme.metrics.font_size))
}

fn caret(theme: &Theme) -> Div {
    div()
        .w(px(1.0))
        .h(px(theme.metrics.font_size + 4.0))
        .ml(px(1.0))
        .bg(theme.colors.text_primary.rgba())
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
