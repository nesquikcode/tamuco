//! Chat info: avatar, name, description and member list in a Telegram-style
//! panel, with separate pages for editing the chat and for one member's
//! permissions.
//!
//! The panel is opened from the active-chat header. The draft lives in
//! [`MainView`](crate::client::frames::main::MainView); actions queue edits
//! through [`NetState`](crate::client::net::NetState) and the panel stays open
//! until the server acknowledges or rejects them.

use std::collections::HashSet;
use std::path::PathBuf;

use gpui::{Context, Div, IntoElement, SharedString, Stateful, div, prelude::*, px};
use strum::VariantArray;
use uuid::Uuid;

use crate::client::avatar;
use crate::client::config::{ClientConfig, NotificationsConfig};
use crate::client::display;
use crate::client::frames::chatlist;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::net::NetState;
use crate::client::theme::Theme;
use crate::client::widgets::icons::pencil_icon;
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::TextField;
use crate::protocol::chat::{ChatPermissions, ClientChat, ClientChatMember};

/// Which page of the chat-info panel is visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatInfoPage {
    Info,
    Notifications,
    Edit,
    AddMember,
    Permissions,
}

/// Text field of the chat-info panel that receives typing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatInfoField {
    Name,
    Description,
    Member,
}

/// Draft state of the panel, kept while the user edits and while a request is
/// in flight.
#[derive(Clone)]
pub struct ChatInfoDraft {
    pub chat: Uuid,
    pub page: ChatInfoPage,
    /// Editable copy of the chat name.
    pub name: String,
    /// Editable copy of the chat description.
    pub description: String,
    /// Newly picked local avatar; its bytes are uploaded before the update.
    pub avatar_path: Option<PathBuf>,
    /// Hash of [`Self::avatar_path`], or the currently applied chat avatar.
    pub avatar_sha256: Option<String>,
    /// Username or UUID typed on the add-member page.
    pub member_input: String,
    /// Member whose permissions are edited on the permissions page.
    pub permissions_member: Option<Uuid>,
    /// Local copy of the selected member's permissions.
    pub permissions: HashSet<ChatPermissions>,
    pub field: ChatInfoField,
    pub focused: bool,
    pub cursor: TextCursor,
    pub error: Option<String>,
    /// `true` while an update waits for the server response.
    pub pending: bool,
}

impl ChatInfoDraft {
    /// Builds the first page for `chat`; the edit fields start as a copy of
    /// the server state so the form shows what is currently applied.
    pub fn new(chat: &ClientChat) -> Self {
        Self {
            chat: chat.uuid,
            page: ChatInfoPage::Info,
            name: chat.name.clone(),
            description: chat.description.clone().unwrap_or_default(),
            avatar_path: None,
            avatar_sha256: chat.avatar_sha256.clone(),
            member_input: String::new(),
            permissions_member: None,
            permissions: HashSet::new(),
            field: ChatInfoField::Name,
            focused: false,
            cursor: TextCursor::default(),
            error: None,
            pending: false,
        }
    }

    /// Refreshes the editable copies from the authoritative chat snapshot.
    pub fn sync_from(&mut self, chat: &ClientChat) {
        self.name = chat.name.clone();
        self.description = chat.description.clone().unwrap_or_default();
        self.avatar_sha256 = chat.avatar_sha256.clone();
    }
}

/// Full-window dimming overlay with the chat-info panel.
pub fn render(
    theme: &Theme,
    layout: Layout,
    chat: &ClientChat,
    draft: &ChatInfoDraft,
    own_uuid: Option<Uuid>,
    server_address: &str,
    net: &NetState,
    appear: f32,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in.
    let panel_width = (420.0_f32.min((layout.width - 32.0).max(280.0))).max(240.0);
    let backdrop = gpui::Rgba {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 0.5 * appear,
    };

    let body = match draft.page {
        ChatInfoPage::Info => info_body(theme, chat, draft, own_uuid, net, cx),
        ChatInfoPage::Notifications => {
            notifications_body(theme, chat, own_uuid, server_address, net, cx)
        }
        ChatInfoPage::Edit => edit_body(theme, draft, cx),
        ChatInfoPage::AddMember => add_member_body(theme, draft, cx),
        ChatInfoPage::Permissions => permissions_body(theme, chat, draft, own_uuid, cx),
    };

    let mut panel = div()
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
        // gpui treats every overlapping hitbox as hovered, so without this the
        // backdrop click handler also fires for clicks inside the panel and
        // closes it on the next frame. Occluding stops hit testing at the
        // panel, leaving the backdrop handler for real outside taps.
        .occlude()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme.metrics.spacing))
                .child(
                    div()
                        .flex_1()
                        .truncate()
                        .text_size(px(theme.metrics.title_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(page_title(draft.page)),
                )
                .child(
                    action_button("chat-info-close", "Закрыть", theme, false)
                        .on_click(cx.listener(MainView::close_chat_info)),
                ),
        );

    // The two top-level pages share one tab row; edit/add-member/permissions
    // are sub-pages reached from the info page and keep the old back button.
    if matches!(draft.page, ChatInfoPage::Info | ChatInfoPage::Notifications) {
        panel = panel.child(tab_row(theme, draft.page, cx));
    }

    panel = panel.child(
        div()
            .id("chat-info-body")
            .flex()
            .flex_col()
            .gap(px(theme.metrics.spacing))
            .min_h(px(0.0))
            .overflow_y_scroll()
            .child(body),
    );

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
            div()
                .id("chat-info-backdrop")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .bg(backdrop)
                .on_click(cx.listener(MainView::close_chat_info)),
        )
        .child(panel)
}

fn page_title(page: ChatInfoPage) -> &'static str {
    match page {
        ChatInfoPage::Info => "Информация о чате",
        ChatInfoPage::Notifications => "Уведомления",
        ChatInfoPage::Edit => "Изменить чат",
        ChatInfoPage::AddMember => "Добавить участника",
        ChatInfoPage::Permissions => "Права участника",
    }
}

/// Display name used both in the member list and as the per-user notification
/// settings key. The protocol carries no author UUID on messages, so the name
/// is the only stable identity shared by both sides.
pub(crate) fn notification_member_name(member: &ClientChatMember) -> String {
    display::user_name(
        member.nickname.as_deref().or(member.username.as_deref()),
        member.uuid,
    )
}

/// Two-tab switch between the info page and the notification settings.
fn tab_row(theme: &Theme, page: ChatInfoPage, cx: &mut Context<MainView>) -> Div {
    let tab = |id: &'static str,
               label: &'static str,
               target: ChatInfoPage,
               cx: &mut Context<MainView>| {
        let active = page == target;
        div()
            .id(id)
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .h(px(32.0))
            .cursor_pointer()
            .border_b_2()
            .border_color(if active {
                theme.colors.accent.rgba()
            } else {
                theme.colors.divider.rgba()
            })
            .text_size(px(theme.metrics.font_size))
            .text_color(if active {
                theme.colors.text_primary.rgba()
            } else {
                theme.colors.text_secondary.rgba()
            })
            .hover(|style| style.bg(theme.colors.hover.rgba()))
            .child(label)
            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
                view.chat_info_set_page(target, window, cx);
            }))
    };

    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .child(tab(
            "chat-info-tab-info",
            "Информация",
            ChatInfoPage::Info,
            cx,
        ))
        .child(tab(
            "chat-info-tab-notifications",
            "Уведомления",
            ChatInfoPage::Notifications,
            cx,
        ))
}

/// Notification settings page. Everything here is local to this device: chats
/// and members are silenced only for this client, and a silenced member can
/// still send messages.
fn notifications_body(
    theme: &Theme,
    chat: &ClientChat,
    own_uuid: Option<Uuid>,
    server_address: &str,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> Div {
    let settings = cx.global::<ClientConfig>().notifications.clone();
    // Chat-level flag ignores the master switch so the row keeps showing the
    // chat's own state while the master switch is off.
    let chat_key = NotificationsConfig::chat_key(server_address, chat.uuid);
    let chat_enabled = !settings.disabled_chats.contains(&chat_key);

    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(
                    "Уведомления показываются, когда приложение свёрнуто \
                     или открыт другой чат.",
                ),
        )
        .child(notification_toggle_row(
            "chat-info-notify-enabled",
            "Уведомления",
            settings.enabled,
            theme,
            cx.listener(MainView::chat_info_toggle_notifications),
        ));

    if !settings.enabled {
        return body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Уведомления выключены полностью. Включите их, чтобы настроить чат."),
        );
    }

    body = body
        .child(div().w_full().h(px(1.0)).bg(theme.colors.divider.rgba()))
        .child(notification_toggle_row(
            "chat-info-notify-chat",
            "Уведомления в этом чате",
            chat_enabled,
            theme,
            cx.listener(MainView::chat_info_toggle_chat_notifications),
        ));

    if !chat_enabled {
        body = body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Чат отключён: уведомления не приходят от всех участников."),
        );
        return body;
    }

    body = body.child(
        div()
            .pt(px(theme.metrics.small_spacing))
            .text_size(px(theme.metrics.small_font_size))
            .text_color(theme.colors.text_secondary.rgba())
            .child("Уведомления от участников"),
    );

    for member in chat.members.iter() {
        if own_uuid == Some(member.uuid) {
            continue;
        }
        let name = notification_member_name(member);
        let enabled = settings.user_enabled(server_address, chat.uuid, &name);
        let uuid = member.uuid;
        body = body.child(notification_member_row(
            theme,
            member,
            &name,
            enabled,
            net,
            cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                view.chat_info_toggle_member_notifications(uuid, cx);
            }),
        ));
    }

    body.child(
        div()
            .text_size(px(theme.metrics.small_font_size))
            .text_color(theme.colors.text_muted.rgba())
            .child("Выключенный участник не замолкает: он по-прежнему может писать."),
    )
}

fn notification_toggle_row(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    theme: &Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme.metrics.small_spacing))
        .h(px(38.0))
        .px(px(theme.metrics.small_spacing))
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .on_click(on_click)
        .child(
            div()
                .flex_1()
                .truncate()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(label),
        )
        .child(toggle_box(theme, enabled))
}

fn notification_member_row(
    theme: &Theme,
    member: &ClientChatMember,
    name: &str,
    enabled: bool,
    net: &NetState,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(gpui::ElementId::Name(
            format!("chat-info-notify-member-{}", member.uuid).into(),
        ))
        .w_full()
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .h(px(44.0))
        .px(px(theme.metrics.small_spacing))
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .on_click(on_click)
        .child(member_avatar(theme, member, net, 32.0))
        .child(
            div()
                .flex_1()
                .truncate()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(name.to_string()),
        )
        .child(toggle_box(theme, enabled))
}

/// Small square switch shared by the notification rows.
fn toggle_box(theme: &Theme, enabled: bool) -> Div {
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .size(px(20.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(if enabled {
            theme.colors.accent.rgba()
        } else {
            theme.colors.divider.rgba()
        })
        .when(enabled, |this| {
            this.child(
                div()
                    .size(px(10.0))
                    .rounded(px(2.0))
                    .bg(theme.colors.accent.rgba()),
            )
        })
}

/// Body of the first page: centered avatar with an edit button, name,
/// description and the member list starting with "Добавить участника".
fn info_body(
    theme: &Theme,
    chat: &ClientChat,
    draft: &ChatInfoDraft,
    own_uuid: Option<Uuid>,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> Div {
    let avatar_size = 96.0;
    let edit_size = 30.0;
    let description = draft.description.trim();
    let description = if description.is_empty() {
        "Описание не задано".to_string()
    } else {
        description.to_string()
    };

    let mut body = div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .child(
            div()
                .relative()
                .size(px(avatar_size))
                .child(chatlist::chat_avatar(chat, net, theme, avatar_size))
                .child(
                    div()
                        .id("chat-info-avatar-edit")
                        .absolute()
                        .bottom(px(0.0))
                        .right(px(0.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(edit_size))
                        .rounded_full()
                        .bg(theme.colors.accent.rgba())
                        .border_2()
                        .border_color(theme.colors.chat_list.rgba())
                        .cursor_pointer()
                        .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
                        .on_click(cx.listener(MainView::chat_info_open_edit))
                        .child(pencil_icon(theme.colors.text_primary.rgba(), 15.0)),
                ),
        )
        .child(
            div()
                .truncate()
                .text_size(px(theme.metrics.title_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(chat.name.clone()),
        );

    if let Some(unique) = chat.unique_name.as_deref() {
        body = body.child(
            div()
                .truncate()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(format!("@{unique}")),
        );
    }

    body = body
        .child(
            div()
                .w_full()
                .text_align(gpui::TextAlign::Center)
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child(description),
        )
        .child(
            div()
                .w_full()
                .h(px(1.0))
                .my(px(theme.metrics.small_spacing))
                .bg(theme.colors.divider.rgba()),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_secondary.rgba())
                        .child(format!("Участники · {}", chat.members.len())),
                )
                .child(add_member_row(theme, cx)),
        );

    for member in chat.members.iter() {
        let is_own = own_uuid == Some(member.uuid);
        body = body.child(member_row(theme, member, is_own, net, cx));
    }

    body.child(
        div()
            .text_size(px(theme.metrics.small_font_size))
            .text_color(theme.colors.text_muted.rgba())
            .child("Нажмите на участника, чтобы изменить его права."),
    )
}

/// First member row: tappable "add member" entry.
fn add_member_row(theme: &Theme, cx: &mut Context<MainView>) -> Stateful<Div> {
    div()
        .id("chat-info-add-member")
        .w_full()
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .h(px(44.0))
        .px(px(theme.metrics.small_spacing))
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .on_click(cx.listener(MainView::chat_info_open_add_member))
        .child(
            div()
                .flex_shrink_0()
                .relative()
                .size(px(32.0))
                .rounded_full()
                .bg(theme.colors.input.rgba())
                .child(
                    div()
                        .absolute()
                        .top(px(15.0))
                        .left(px(9.0))
                        .w(px(14.0))
                        .h(px(2.0))
                        .rounded_full()
                        .bg(theme.colors.accent.rgba()),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(9.0))
                        .left(px(15.0))
                        .w(px(2.0))
                        .h(px(14.0))
                        .rounded_full()
                        .bg(theme.colors.accent.rgba()),
                ),
        )
        .child(
            div()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.accent.rgba())
                .child("Добавить участника"),
        )
}

fn member_row(
    theme: &Theme,
    member: &ClientChatMember,
    is_own: bool,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let uuid = member.uuid;
    let name = display::user_name(
        member.nickname.as_deref().or(member.username.as_deref()),
        uuid,
    );
    let mut row = div()
        .id(gpui::ElementId::Name(
            format!("chat-info-member-{uuid}").into(),
        ))
        .w_full()
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .h(px(48.0))
        .px(px(theme.metrics.small_spacing))
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
            view.chat_info_select_member(uuid, window, cx);
        }))
        .child(member_avatar(theme, member, net, 36.0))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.0))
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme.metrics.font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(name),
                ),
        );

    if is_own {
        row = row.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("вы"),
        );
    }

    row
}

/// Circular avatar for one chat member with an initial fallback.
fn member_avatar(theme: &Theme, member: &ClientChatMember, net: &NetState, size: f32) -> Div {
    let image = member
        .avatar_sha256
        .as_deref()
        .and_then(|hash| net.cached_file(hash));
    let fallback = display::user_name(
        member.nickname.as_deref().or(member.username.as_deref()),
        member.uuid,
    )
    .chars()
    .next()
    .unwrap_or('?')
    .to_uppercase()
    .to_string();

    let mut avatar = div()
        .flex_shrink_0()
        .size(px(size))
        .rounded_full()
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.colors.input.rgba())
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba());

    if let Some(path) = image {
        avatar = avatar.child(avatar::element(&path));
    } else {
        avatar = avatar.child(fallback);
    }

    avatar
}

/// Edit page: name, description, avatar controls and a save action.
fn edit_body(theme: &Theme, draft: &ChatInfoDraft, cx: &mut Context<MainView>) -> Div {
    let name_focused = draft.focused && draft.field == ChatInfoField::Name;
    let description_focused = draft.focused && draft.field == ChatInfoField::Description;
    let avatar_label = draft.avatar_path.as_ref().and_then(|path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    });

    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(label("Название", theme))
        .child(
            TextField::new("chat-info-name", theme, draft.name.clone(), "Название чата")
                .focused(name_focused)
                .editing(draft.cursor)
                .on_activate(field_activate(
                    cx,
                    EditTarget::ChatInfo(ChatInfoField::Name),
                ))
                .on_drag(field_drag(cx, EditTarget::ChatInfo(ChatInfoField::Name)))
                .on_context(field_context(cx, EditTarget::ChatInfo(ChatInfoField::Name))),
        )
        .child(label("Описание", theme))
        .child(
            TextField::new(
                "chat-info-description",
                theme,
                draft.description.clone(),
                "Описание необязательно",
            )
            .focused(description_focused)
            .editing(draft.cursor)
            .on_activate(field_activate(
                cx,
                EditTarget::ChatInfo(ChatInfoField::Description),
            ))
            .on_drag(field_drag(
                cx,
                EditTarget::ChatInfo(ChatInfoField::Description),
            ))
            .on_context(field_context(
                cx,
                EditTarget::ChatInfo(ChatInfoField::Description),
            )),
        )
        .child(label("Аватар", theme))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .child(
                    action_button("chat-info-avatar-pick", "Выбрать", theme, false)
                        .on_click(cx.listener(MainView::chat_info_pick_avatar)),
                )
                .child(
                    action_button("chat-info-avatar-clear", "Удалить", theme, false)
                        .on_click(cx.listener(MainView::chat_info_clear_avatar)),
                )
                .when_some(avatar_label, |this, label| {
                    this.child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_size(px(theme.metrics.small_font_size))
                            .text_color(theme.colors.text_muted.rgba())
                            .child(label),
                    )
                }),
        );

    if let Some(error) = draft.error.as_deref() {
        body = body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .child(error.to_string()),
        );
    }

    body.gap(px(theme.metrics.small_spacing)).child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(theme.metrics.small_spacing))
            .pt(px(theme.metrics.small_spacing))
            .child(
                action_button("chat-info-edit-cancel", "Отмена", theme, false)
                    .on_click(cx.listener(MainView::chat_info_back)),
            )
            .child(
                action_button(
                    "chat-info-edit-save",
                    if draft.pending {
                        "Сохранение…"
                    } else {
                        "Сохранить"
                    },
                    theme,
                    true,
                )
                .on_click(cx.listener(MainView::chat_info_save_edit)),
            ),
    )
}

/// Add-member page: username or UUID plus an add action.
fn add_member_body(theme: &Theme, draft: &ChatInfoDraft, cx: &mut Context<MainView>) -> Div {
    let focused = draft.focused && draft.field == ChatInfoField::Member;
    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(label("Имя пользователя или UUID", theme))
        .child(
            TextField::new(
                "chat-info-member",
                theme,
                draft.member_input.clone(),
                "username или UUID",
            )
            .focused(focused)
            .editing(draft.cursor)
            .on_activate(field_activate(
                cx,
                EditTarget::ChatInfo(ChatInfoField::Member),
            ))
            .on_drag(field_drag(cx, EditTarget::ChatInfo(ChatInfoField::Member)))
            .on_context(field_context(
                cx,
                EditTarget::ChatInfo(ChatInfoField::Member),
            )),
        );

    if let Some(error) = draft.error.as_deref() {
        body = body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .child(error.to_string()),
        );
    }

    body.child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(theme.metrics.small_spacing))
            .pt(px(theme.metrics.small_spacing))
            .child(
                action_button("chat-info-member-cancel", "Назад", theme, false)
                    .on_click(cx.listener(MainView::chat_info_back)),
            )
            .child(
                action_button(
                    "chat-info-member-add",
                    if draft.pending {
                        "Добавление…"
                    } else {
                        "Добавить"
                    },
                    theme,
                    true,
                )
                .on_click(cx.listener(MainView::chat_info_add_member)),
            ),
    )
}

/// Permissions page: one toggle row per permission flag.
fn permissions_body(
    theme: &Theme,
    chat: &ClientChat,
    draft: &ChatInfoDraft,
    own_uuid: Option<Uuid>,
    cx: &mut Context<MainView>,
) -> Div {
    let Some(member_uuid) = draft.permissions_member else {
        return div().child(label("Участник не выбран", theme));
    };
    let Some(member) = chat
        .members
        .iter()
        .find(|member| member.uuid == member_uuid)
    else {
        return div().child(label("Участник не найден", theme));
    };
    let name = display::user_name(
        member.nickname.as_deref().or(member.username.as_deref()),
        member.uuid,
    );
    let is_own = own_uuid == Some(member_uuid);

    let mut body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(
            div()
                .truncate()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(name),
        );

    if is_own {
        body = body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Нельзя изменить собственные права."),
        );
    } else {
        for permission in ChatPermissions::VARIANTS.iter().copied() {
            let enabled = draft.permissions.contains(&permission);
            body = body.child(permission_row(theme, permission, enabled, cx));
        }
    }

    if let Some(error) = draft.error.as_deref() {
        body = body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .child(error.to_string()),
        );
    }

    body.child(
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(theme.metrics.small_spacing))
            .pt(px(theme.metrics.small_spacing))
            .child(
                action_button("chat-info-permissions-cancel", "Назад", theme, false)
                    .on_click(cx.listener(MainView::chat_info_back)),
            )
            .when(!is_own, |this| {
                this.child(
                    action_button(
                        "chat-info-permissions-save",
                        if draft.pending {
                            "Сохранение…"
                        } else {
                            "Сохранить"
                        },
                        theme,
                        true,
                    )
                    .on_click(cx.listener(MainView::chat_info_save_permissions)),
                )
            }),
    )
}

fn permission_row(
    theme: &Theme,
    permission: ChatPermissions,
    enabled: bool,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
    let id = format!("chat-info-permission-{permission:?}");
    div()
        .id(gpui::ElementId::Name(id.into()))
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme.metrics.small_spacing))
        .h(px(38.0))
        .px(px(theme.metrics.small_spacing))
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
            view.chat_info_toggle_permission(permission, cx);
        }))
        .child(
            div()
                .flex_1()
                .truncate()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(permission_label(permission)),
        )
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .size(px(20.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(if enabled {
                    theme.colors.accent.rgba()
                } else {
                    theme.colors.divider.rgba()
                })
                .when(enabled, |this| {
                    this.child(
                        div()
                            .size(px(10.0))
                            .rounded(px(2.0))
                            .bg(theme.colors.accent.rgba()),
                    )
                }),
        )
}

/// Russian label of one permission flag.
pub fn permission_label(permission: ChatPermissions) -> &'static str {
    match permission {
        ChatPermissions::WatchHistory => "Просмотр истории",
        ChatPermissions::SendText => "Отправка текста",
        ChatPermissions::FormatText => "Форматирование текста",
        ChatPermissions::SendPhoto => "Отправка фото",
        ChatPermissions::SendAnimation => "Отправка GIF",
        ChatPermissions::SendVideo => "Отправка видео",
        ChatPermissions::SendFile => "Отправка файлов",
        ChatPermissions::ChangeChatName => "Изменение названия",
        ChatPermissions::ChangeChatDescription => "Изменение описания",
        ChatPermissions::ChangeChatAvatar => "Изменение аватара",
        ChatPermissions::AddChatMember => "Добавление участников",
        ChatPermissions::KickChatMember => "Исключение участников",
        ChatPermissions::MuteChatMember => "Мут участников",
        ChatPermissions::UnmuteChatMember => "Размут участников",
        ChatPermissions::ChangeUserPermissions => "Изменение прав",
    }
}

fn label(text: &'static str, theme: &Theme) -> Div {
    div()
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .child(text)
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
        .hover(move |style| style.bg(hover))
        .child(label.into())
}
