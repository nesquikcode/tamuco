//! In-window modal for adding a server to the config.
//!
//! The dialog is rendered by [`MainView`] on top of the normal shell while
//! [`ServerDialogDraft`] is present. It edits plain state; the actual config
//! mutation and connection start happen in `MainView::submit_server_dialog`.

use std::path::PathBuf;

use gpui::{
    App, ClickEvent, Context, Div, ElementId, IntoElement, PathBuilder, SharedString, Stateful,
    Window, canvas, div, point, prelude::*, px,
};

use crate::client::config::{ClientConfig, ProfileConfig, ServerConfig};
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::theme::Theme;
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::TextField;

/// Which text field of the server dialog receives typing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogField {
    Name,
    Address,
    Username,
    ProfileNickname,
}

/// Draft state of the add/edit-server dialog, stored in `MainView` while open.
#[derive(Clone)]
pub struct ServerDialogDraft {
    /// `None` = adding a new server, `Some(i)` = editing server `i`.
    pub edit_index: Option<usize>,
    pub name: String,
    pub host_port: String,
    pub username: String,
    /// `false` = use the shared account profile; `true` = this server has its
    /// own nickname/avatar override.
    pub profile_separate: bool,
    pub profile_nickname: String,
    pub profile_avatar: Option<PathBuf>,
    pub field: DialogField,
    /// Whether one of the text fields owns keyboard focus.
    pub focused: bool,
    /// Caret and selection of the focused field.
    pub edit: TextCursor,
    /// `None` = generate a new UUID, `Some(i)` = reuse server `i`'s UUID.
    pub uuid_reuse: Option<usize>,
    /// `None` = new client key, `Some(i)` = pin server `i`'s pinned key.
    pub key_pin: Option<usize>,
    /// Edit mode only: remove the current pinned server key.
    pub clear_pin: bool,
    pub auto_connect: bool,
    /// `true` = the advanced options are expanded.
    pub advanced_open: bool,
    pub error: Option<String>,
}

impl Default for ServerDialogDraft {
    fn default() -> Self {
        Self {
            edit_index: None,
            name: String::new(),
            host_port: String::new(),
            username: String::new(),
            profile_separate: false,
            profile_nickname: String::new(),
            profile_avatar: None,
            field: DialogField::Address,
            focused: false,
            edit: TextCursor::default(),
            uuid_reuse: None,
            key_pin: None,
            clear_pin: false,
            auto_connect: true,
            advanced_open: false,
            error: None,
        }
    }
}

impl ServerDialogDraft {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn edit(index: usize, server: &ServerConfig) -> Self {
        let profile = server.profile.clone();
        Self {
            edit_index: Some(index),
            name: server.name.clone(),
            host_port: server.address(),
            username: server.username.clone().unwrap_or_default(),
            profile_separate: profile.is_some(),
            profile_nickname: profile
                .as_ref()
                .and_then(|profile| profile.nickname.clone())
                .unwrap_or_default(),
            profile_avatar: profile.and_then(|profile| profile.avatar),
            field: DialogField::Name,
            focused: false,
            edit: TextCursor::default(),
            uuid_reuse: None,
            key_pin: None,
            clear_pin: false,
            auto_connect: server.auto_connect,
            advanced_open: server.profile.is_some() || server.pinned_server_key.is_some(),
            error: None,
        }
    }

    /// Moves focus to the next editable field. The profile nickname is only
    /// part of the cycle when a separate profile is enabled and visible.
    pub fn cycle_field(&mut self) {
        self.field = match self.field {
            DialogField::Name => DialogField::Address,
            DialogField::Address => DialogField::Username,
            DialogField::Username if self.profile_separate && self.advanced_open => {
                DialogField::ProfileNickname
            }
            DialogField::Username => DialogField::Name,
            DialogField::ProfileNickname => DialogField::Name,
        };
    }

    pub fn profile(&self) -> Option<ProfileConfig> {
        self.profile_separate.then(|| {
            let nickname = self.profile_nickname.trim();
            ProfileConfig {
                nickname: (!nickname.is_empty()).then(|| nickname.to_string()),
                avatar: self.profile_avatar.clone(),
            }
        })
    }
}

/// Parses `host:port`, also accepting bracketed IPv6 (`[::1]:8080`).
pub fn parse_host_port(input: &str) -> Result<(String, u16), String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("enter an address like 127.0.0.1:8080".to_string());
    }

    let (host, port) = input
        .rsplit_once(':')
        .ok_or_else(|| "use host:port, e.g. 127.0.0.1:8080".to_string())?;
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');

    if host.is_empty() {
        return Err("host is empty".to_string());
    }

    let port: u16 = port
        .trim()
        .parse()
        .map_err(|_| format!("invalid port '{}'", port.trim()))?;
    if port == 0 {
        return Err("port must be between 1 and 65535".to_string());
    }

    Ok((host.to_string(), port))
}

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
        .bg(backdrop)
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(MainView::dismiss_text_input),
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

#[derive(Clone, Copy)]
enum DialogChoice {
    Uuid,
    Key,
}

/// Hand-drawn disclosure arrow. Glyph fonts on Android lack the `▾`/`▸`
/// characters, so the arrow is painted as two strokes instead of text.
fn chevron(open: bool, theme: &Theme) -> impl IntoElement {
    let color = theme.colors.text_secondary.rgba();

    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let cx = left + width / 2.0;
            let cy = top + height / 2.0;
            let half = width * 0.28;
            let depth = height * 0.18;

            let mut builder = PathBuilder::stroke(px(2.0));
            if open {
                builder.move_to(point(px(cx - half), px(cy - depth)));
                builder.line_to(point(px(cx), px(cy + depth)));
                builder.line_to(point(px(cx + half), px(cy - depth)));
            } else {
                builder.move_to(point(px(cx - depth), px(cy - half)));
                builder.line_to(point(px(cx + depth), px(cy)));
                builder.line_to(point(px(cx - depth), px(cy + half)));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(16.0))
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
    let dot = if selected {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };
    let hover = theme.colors.hover.rgba();

    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.0))
        .px(px(theme.metrics.small_spacing + 2.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .bg(bg)
        .text_size(px(theme.metrics.small_font_size))
        .text_color(fg)
        .hover(move |style| style.bg(hover))
        .child(
            div()
                .size(px(8.0))
                .rounded_full()
                .border_1()
                .border_color(dot)
                .when(selected, |this| this.bg(dot)),
        )
        .child(label.into())
}

/// A "reuse from existing server" choice; needs the click index captured.
fn reuse_button(
    id: ElementId,
    label: impl Into<SharedString>,
    selected: bool,
    index: usize,
    choice: DialogChoice,
    theme: &Theme,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
    let view = cx.entity();
    choice_button(id, label, selected, theme).on_click(
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
            let _ = view.update(cx, |view, cx| {
                match choice {
                    DialogChoice::Uuid => view.dialog_set_uuid(Some(index)),
                    DialogChoice::Key => view.dialog_set_key(Some(index)),
                }
                cx.notify();
            });
        },
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_port() {
        assert_eq!(
            parse_host_port("127.0.0.1:8080").unwrap(),
            ("127.0.0.1".to_string(), 8080)
        );
        assert_eq!(
            parse_host_port(" example.com:443 ").unwrap(),
            ("example.com".to_string(), 443)
        );
        assert_eq!(
            parse_host_port("[::1]:9000").unwrap(),
            ("::1".to_string(), 9000)
        );
    }

    #[test]
    fn rejects_bad_addresses() {
        assert!(parse_host_port("").is_err());
        assert!(parse_host_port("example.com").is_err());
        assert!(parse_host_port(":8080").is_err());
        assert!(parse_host_port("host:0").is_err());
        assert!(parse_host_port("host:notaport").is_err());
    }
}
