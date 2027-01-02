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
use std::time::{Duration, Instant};

use gpui::{Context, Div, IntoElement, ScrollHandle, SharedString, Stateful, div, prelude::*, px};
use strum::VariantArray;
use uuid::Uuid;

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::avatar;
use crate::client::config::{ClientConfig, NotificationsConfig};
use crate::client::display;
use crate::client::frames::chatlist;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag,
};
use crate::client::layout::Layout;
use crate::client::net::NetState;
use crate::client::theme::{Theme, fade};
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{
    Badge, Button, ButtonSize, ButtonVariant, Checkbox, ListRow, SectionHeader, SegmentedControl,
    Switch, change_handler, divider, section_caption,
};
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

/// Duration and curve of the crossfade between the two top-level tab pages.
pub(crate) const TAB_TRANSITION: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(200), Easing::EaseInOutCubic);

/// Horizontal distance, in logical pixels, that the outgoing and incoming
/// pages travel while the tab pages crossfade.
const TAB_SLIDE_DISTANCE: f32 = 28.0;

/// Position of a top-level tab page in the tab row, or `None` for the subpages
/// that are not part of the animated tab pair.
pub(crate) fn tab_index(page: ChatInfoPage) -> Option<f32> {
    match page {
        ChatInfoPage::Info => Some(0.0),
        ChatInfoPage::Notifications => Some(1.0),
        ChatInfoPage::Edit | ChatInfoPage::AddMember | ChatInfoPage::Permissions => None,
    }
}

/// Horizontal offset of one page layer during the tab crossfade, in logical
/// pixels. `progress` runs `0..=1` from the outgoing page to the incoming one;
/// `direction` is `+1` when the target tab is to the right of the outgoing one
/// (the incoming page enters from the right, the outgoing one leaves to the
/// left) and `-1` the other way round.
fn tab_slide_offset(direction: f32, progress: f32, incoming: bool) -> f32 {
    let progress = progress.clamp(0.0, 1.0);
    let direction = direction.clamp(-1.0, 1.0);
    if incoming {
        direction * (1.0 - progress) * TAB_SLIDE_DISTANCE
    } else {
        -direction * progress * TAB_SLIDE_DISTANCE
    }
}

/// Opacity of one page layer during the tab crossfade.
fn tab_fade(progress: f32, incoming: bool) -> f32 {
    let progress = progress.clamp(0.0, 1.0);
    if incoming { progress } else { 1.0 - progress }
}

/// Continuous option position of the sliding tab highlight. Without a running
/// transition it rests on the target tab.
fn tab_indicator_position(from: Option<f32>, to: f32, progress: f32) -> f32 {
    match from {
        Some(from) => from + (to - from) * progress.clamp(0.0, 1.0),
        None => to,
    }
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
    /// Outgoing page while the Info <-> Notifications crossfade runs.
    pub tab_from: Option<ChatInfoPage>,
    /// Direction of the running crossfade: `+1` Info -> Notifications, `-1`
    /// back. Zero when no transition runs.
    pub tab_direction: f32,
    /// Crossfade progress from `tab_from` to `page`; settled at `1.0`.
    pub tab_anim: Tween,
    /// Preserved scroll positions of the two tab pages, so switching tabs (or
    /// crossing a transition) never resets or shares the other page's scroll.
    pub info_scroll: ScrollHandle,
    pub notifications_scroll: ScrollHandle,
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
            tab_from: None,
            tab_direction: 0.0,
            tab_anim: Tween::new(1.0),
            info_scroll: ScrollHandle::new(),
            notifications_scroll: ScrollHandle::new(),
        }
    }

    /// Refreshes the editable copies from the authoritative chat snapshot.
    pub fn sync_from(&mut self, chat: &ClientChat) {
        self.name = chat.name.clone();
        self.description = chat.description.clone().unwrap_or_default();
        self.avatar_sha256 = chat.avatar_sha256.clone();
    }

    /// Switches to `page` without the tab crossfade (subpages and programmatic
    /// resets) and settles any running transition.
    pub fn jump_to_page(&mut self, page: ChatInfoPage) {
        self.page = page;
        self.tab_from = None;
        self.tab_direction = 0.0;
        self.tab_anim.set(1.0);
    }

    /// Horizontal animation state of a page switch requested now: a fresh
    /// transition from the current page to `target` for the two tab pages, or
    /// `false` (no transition) when either side is a subpage. Reversing a
    /// running crossfade rewinds it from its current progress so rapid tab
    /// clicks never jump.
    pub fn start_tab_transition(&mut self, target: ChatInfoPage, now: Instant) -> bool {
        let Some(from_idx) = tab_index(self.page) else {
            self.jump_to_page(target);
            return false;
        };
        let Some(to_idx) = tab_index(target) else {
            self.jump_to_page(target);
            return false;
        };
        let running = self.tab_from.is_some() && self.tab_anim.is_animating(now);
        if running && self.tab_from == Some(target) {
            // Reverse: the page currently fading in becomes the outgoing one.
            let progress = self.tab_anim.value(now).clamp(0.0, 1.0);
            self.tab_from = Some(self.page);
            self.tab_anim.set(1.0 - progress);
        } else {
            self.tab_from = Some(self.page);
            self.tab_anim.set(0.0);
        }
        self.tab_direction = if to_idx >= from_idx { 1.0 } else { -1.0 };
        self.tab_anim.animate_to_with(1.0, now, TAB_TRANSITION);
        self.page = target;
        true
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
    now: Instant,
    cx: &mut Context<MainView>,
) -> impl IntoElement {
    let appear = appear.clamp(0.0, 1.0);
    // The panel width stays fixed during the appear animation: animating it
    // changed the wrap width of every label inside the panel on every frame,
    // which missed the line-layout cache for all panel text each frame. The
    // panel still fades and slides in.
    let panel_width = (420.0_f32.min((layout.width - 32.0).max(280.0))).max(240.0);
    // The scrim follows the theme style's overlay token (Glass is lighter) and
    // fades in with the panel.
    let backdrop = fade(theme.overlay(), appear);

    // The Info <-> Notifications switch slides the outgoing page away and the
    // incoming page in from the opposite side while crossfading both. Only
    // offsets and opacity change; both pages keep their full width, so no
    // label is re-wrapped on an animation frame.
    let tab_from = match (draft.page, draft.tab_from) {
        (ChatInfoPage::Info, Some(from @ ChatInfoPage::Notifications))
        | (ChatInfoPage::Notifications, Some(from @ ChatInfoPage::Info)) => Some(from),
        _ => None,
    };
    let progress = if tab_from.is_some() {
        draft.tab_anim.value(now).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let transitioning = tab_from.is_some() && progress < 1.0;
    let indicator_position = match tab_index(draft.page) {
        Some(to) => tab_indicator_position(tab_from.and_then(tab_index), to, progress),
        None => 0.0,
    };

    let body = match draft.page {
        ChatInfoPage::Info => info_body(theme, chat, draft, own_uuid, net, true, cx),
        ChatInfoPage::Notifications => {
            notifications_body(theme, chat, own_uuid, server_address, net, true, cx)
        }
        ChatInfoPage::Edit => edit_body(theme, draft, cx),
        ChatInfoPage::AddMember => add_member_body(theme, draft, cx),
        ChatInfoPage::Permissions => permissions_body(theme, chat, draft, own_uuid, cx),
    };
    let mut active_scroller = match draft.page {
        ChatInfoPage::Info => {
            body_scroller("chat-info-body-info", theme, Some(&draft.info_scroll), body)
        }
        ChatInfoPage::Notifications => body_scroller(
            "chat-info-body-notifications",
            theme,
            Some(&draft.notifications_scroll),
            body,
        ),
        _ => body_scroller("chat-info-body", theme, None, body),
    };

    let content = if transitioning {
        let Some(from) = tab_from else {
            unreachable!("transitioning implies a tab source page");
        };
        let from_body = match from {
            ChatInfoPage::Info => info_body(theme, chat, draft, own_uuid, net, false, cx),
            ChatInfoPage::Notifications => {
                notifications_body(theme, chat, own_uuid, server_address, net, false, cx)
            }
            _ => unreachable!("tab source pages are Info and Notifications"),
        };
        let direction = draft.tab_direction;
        let outgoing_offset = tab_slide_offset(direction, progress, false);
        let incoming_offset = tab_slide_offset(direction, progress, true);
        let outgoing = match from {
            ChatInfoPage::Info => body_scroller(
                "chat-info-body-info",
                theme,
                Some(&draft.info_scroll),
                from_body,
            ),
            ChatInfoPage::Notifications => body_scroller(
                "chat-info-body-notifications",
                theme,
                Some(&draft.notifications_scroll),
                from_body,
            ),
            _ => unreachable!("tab source pages are Info and Notifications"),
        }
        .absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .left(px(outgoing_offset))
        .w_full()
        .opacity(tab_fade(progress, false))
        // Painted below the incoming page and built without click handlers, so
        // a stale click on the fading page cannot act; occluding keeps the
        // same click from reaching the backdrop.
        .occlude();
        active_scroller = active_scroller
            .relative()
            .left(px(incoming_offset))
            .opacity(tab_fade(progress, true));
        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .min_h(px(0.0))
            // Clips the horizontally sliding layers to the panel width.
            .overflow_hidden()
            .child(outgoing)
            .child(active_scroller)
    } else {
        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .min_h(px(0.0))
            .child(active_scroller)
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
        .rounded(px(theme.radius()))
        .bg(theme.panel_bg())
        .border_1()
        .border_color(theme.border())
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
                    Button::new("chat-info-close", theme, "Закрыть")
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Secondary)
                        .on_click(cx.listener(MainView::close_chat_info)),
                ),
        );

    // The two top-level pages share one tab row; edit/add-member/permissions
    // are sub-pages reached from the info page and keep the old back button.
    if matches!(draft.page, ChatInfoPage::Info | ChatInfoPage::Notifications) {
        panel = panel.child(tab_row(theme, draft.page, indicator_position, cx));
    }

    panel = panel.child(content);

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

/// Scroll container of one chat-info page. The two tab pages track their own
/// [`ScrollHandle`] so each keeps its scroll position while the other one is
/// shown; subpages keep the shared id-based scroll state.
fn body_scroller(
    id: &'static str,
    theme: &Theme,
    handle: Option<&ScrollHandle>,
    body: Div,
) -> Stateful<Div> {
    let mut scroller = div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(theme.metrics.spacing))
        .min_h(px(0.0))
        .overflow_y_scroll();
    if let Some(handle) = handle {
        scroller = scroller.track_scroll(handle);
    }
    scroller.child(body)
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

/// Two-tab switch between the info page and the notification settings. The
/// highlight slides to `selection_position` (a continuous option index) in
/// lockstep with the page crossfade.
fn tab_row(
    theme: &Theme,
    page: ChatInfoPage,
    selection_position: f32,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    SegmentedControl::new("chat-info-tabs", theme, page)
        .option(ChatInfoPage::Info, "Информация")
        .option(ChatInfoPage::Notifications, "Уведомления")
        .selection_position(selection_position)
        .on_select(change_handler(
            cx,
            |view, target: ChatInfoPage, window, cx| {
                view.chat_info_set_page(target, window, cx);
            },
        ))
        .into_any_element()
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
    interactive: bool,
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
        .child(section_caption(
            theme,
            "Уведомления показываются, когда приложение свёрнуто \
             или открыт другой чат.",
        ))
        .child(notification_toggle_row(
            "chat-info-notify-enabled",
            "Уведомления",
            settings.enabled,
            theme,
            interactive,
            cx.listener(MainView::chat_info_toggle_notifications),
        ));

    if !settings.enabled {
        return body.child(section_caption(
            theme,
            "Уведомления выключены полностью. Включите их, чтобы настроить чат.",
        ));
    }

    body = body.child(divider(theme)).child(notification_toggle_row(
        "chat-info-notify-chat",
        "Уведомления в этом чате",
        chat_enabled,
        theme,
        interactive,
        cx.listener(MainView::chat_info_toggle_chat_notifications),
    ));

    if !chat_enabled {
        body = body.child(section_caption(
            theme,
            "Чат отключён: уведомления не приходят от всех участников.",
        ));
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
            interactive,
            cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                view.chat_info_toggle_member_notifications(uuid, cx);
            }),
        ));
    }

    body.child(section_caption(
        theme,
        "Выключенный участник не замолкает: он по-прежнему может писать.",
    ))
}

/// Notification row: the whole row toggles, the kit switch mirrors the state.
/// A passive row (the outgoing page of the tab crossfade) keeps its look but
/// attaches no click handler, so a click on the fading copy does nothing.
fn notification_toggle_row(
    id: &'static str,
    label: &'static str,
    enabled: bool,
    theme: &Theme,
    interactive: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> ListRow {
    let row = ListRow::new(id, theme, label).trailing(Switch::new(
        format!("{id}-switch"),
        theme,
        enabled,
    ));
    if interactive {
        row.on_click(on_click)
    } else {
        row
    }
}

fn notification_member_row(
    theme: &Theme,
    member: &ClientChatMember,
    name: &str,
    enabled: bool,
    net: &NetState,
    interactive: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
) -> ListRow {
    let row = ListRow::new(
        gpui::ElementId::Name(format!("chat-info-notify-member-{}", member.uuid).into()),
        theme,
        name.to_string(),
    )
    .leading(member_avatar(theme, member, net, 32.0))
    .trailing(Switch::new(
        format!("chat-info-notify-member-{}-switch", member.uuid),
        theme,
        enabled,
    ));
    if interactive {
        row.on_click(on_click)
    } else {
        row
    }
}

/// Body of the first page: centered avatar with an edit button, name,
/// description and the member list starting with "Добавить участника".
fn info_body(
    theme: &Theme,
    chat: &ClientChat,
    draft: &ChatInfoDraft,
    own_uuid: Option<Uuid>,
    net: &NetState,
    interactive: bool,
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
                .child({
                    let edit = div()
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
                        .border_color(theme.panel_bg())
                        .child(icon(Icon::Pencil, theme.colors.on_accent.rgba(), 15.0));
                    if interactive {
                        edit.cursor_pointer()
                            .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
                            .on_click(cx.listener(MainView::chat_info_open_edit))
                    } else {
                        edit
                    }
                }),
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

    // The member list is left-aligned and full width. The root column centres
    // only the avatar, name and description above; the list lives in its own
    // full-width column with the default stretch alignment, so every row
    // spans the panel and its content starts at the left edge.
    let mut members = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(SectionHeader::new(
            theme,
            format!("Участники · {}", chat.members.len()),
        ))
        .child(add_member_row(theme, interactive, cx));
    for member in chat.members.iter() {
        let is_own = own_uuid == Some(member.uuid);
        members = members.child(member_row(theme, member, is_own, net, interactive, cx));
    }
    members = members.child(section_caption(
        theme,
        "Нажмите на участника, чтобы изменить его права.",
    ));

    body = body
        .child(
            div()
                .w_full()
                .text_align(gpui::TextAlign::Center)
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child(description),
        )
        .child(divider(theme).my(px(theme.metrics.small_spacing)))
        .child(members);

    body
}

/// First member row: tappable "add member" entry. Passive (outgoing page of
/// the tab crossfade) keeps the look but attaches no click handler.
fn add_member_row(theme: &Theme, interactive: bool, cx: &mut Context<MainView>) -> ListRow {
    let row = ListRow::new("chat-info-add-member", theme, "Добавить участника").leading(
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .size(px(32.0))
            .rounded_full()
            .bg(theme.colors.input.rgba())
            .child(icon(Icon::Plus, theme.colors.accent.rgba(), 16.0)),
    );
    if interactive {
        row.on_click(cx.listener(MainView::chat_info_open_add_member))
    } else {
        row
    }
}

fn member_row(
    theme: &Theme,
    member: &ClientChatMember,
    is_own: bool,
    net: &NetState,
    interactive: bool,
    cx: &mut Context<MainView>,
) -> ListRow {
    let uuid = member.uuid;
    let name = display::user_name(
        member.nickname.as_deref().or(member.username.as_deref()),
        uuid,
    );
    let mut row = ListRow::new(
        gpui::ElementId::Name(format!("chat-info-member-{uuid}").into()),
        theme,
        name,
    )
    .leading(member_avatar(theme, member, net, 36.0));
    if interactive {
        row = row.on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
            view.chat_info_select_member(uuid, window, cx);
        }));
    }

    if is_own {
        row = row.trailing(Badge::new(theme, "вы"));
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
        .bg(theme.colors.surface_alt.rgba())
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
        .child(section_caption(theme, "Название"))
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
        .child(section_caption(theme, "Описание"))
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
        .child(section_caption(theme, "Аватар"))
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
        .child(section_caption(theme, "Имя пользователя или UUID"))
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
        return div().child(section_caption(theme, "Участник не выбран"));
    };
    let Some(member) = chat
        .members
        .iter()
        .find(|member| member.uuid == member_uuid)
    else {
        return div().child(section_caption(theme, "Участник не найден"));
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
) -> ListRow {
    let id = format!("chat-info-permission-{permission:?}");
    ListRow::new(
        gpui::ElementId::Name(id.into()),
        theme,
        permission_label(permission),
    )
    .trailing(Checkbox::new(
        format!("chat-info-permission-check-{permission:?}"),
        theme,
        enabled,
    ))
    .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
        view.chat_info_toggle_permission(permission, cx);
    }))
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

fn action_button(
    id: &'static str,
    label: impl Into<SharedString>,
    theme: &Theme,
    primary: bool,
) -> Button {
    let variant = if primary {
        ButtonVariant::Primary
    } else {
        ButtonVariant::Secondary
    };
    Button::new(id, theme, label)
        .size(ButtonSize::Sm)
        .variant(variant)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_slide_moves_layers_in_opposite_directions() {
        // Moving Info -> Notifications (direction +1): the incoming page
        // starts on the right and settles at rest, the outgoing page leaves to
        // the left; the opacities crossfade in the same progress.
        assert_eq!(tab_slide_offset(1.0, 0.0, true), TAB_SLIDE_DISTANCE);
        assert_eq!(tab_slide_offset(1.0, 0.0, false), 0.0);
        assert_eq!(tab_slide_offset(1.0, 1.0, true), 0.0);
        assert_eq!(tab_slide_offset(1.0, 1.0, false), -TAB_SLIDE_DISTANCE);
        assert_eq!(tab_slide_offset(1.0, 0.5, true), TAB_SLIDE_DISTANCE / 2.0);
        assert_eq!(tab_slide_offset(1.0, 0.5, false), -TAB_SLIDE_DISTANCE / 2.0);

        // Moving back (direction -1) mirrors the motion.
        assert_eq!(tab_slide_offset(-1.0, 0.0, true), -TAB_SLIDE_DISTANCE);
        assert_eq!(tab_slide_offset(-1.0, 1.0, false), TAB_SLIDE_DISTANCE);

        // Progress and direction clamp so overshoot cannot park a page past
        // its resting position.
        assert_eq!(tab_slide_offset(5.0, 2.0, false), -TAB_SLIDE_DISTANCE);
        assert_eq!(tab_slide_offset(-5.0, -1.0, true), -TAB_SLIDE_DISTANCE);
    }

    #[test]
    fn tab_fade_crossfades_the_two_layers() {
        assert_eq!(tab_fade(0.0, true), 0.0);
        assert_eq!(tab_fade(0.0, false), 1.0);
        assert_eq!(tab_fade(0.25, true), 0.25);
        assert_eq!(tab_fade(0.25, false), 0.75);
        assert_eq!(tab_fade(1.0, true), 1.0);
        assert_eq!(tab_fade(1.0, false), 0.0);
        // Incoming + outgoing opacity always sum to one.
        for step in 0..=10 {
            let p = step as f32 / 10.0;
            assert!((tab_fade(p, true) + tab_fade(p, false) - 1.0).abs() < 1e-6);
        }
        // Out of range values clamp to a valid opacity.
        assert_eq!(tab_fade(-2.0, false), 1.0);
        assert_eq!(tab_fade(3.0, true), 1.0);
    }

    #[test]
    fn tab_indicator_follows_the_transition_progress() {
        assert_eq!(tab_indicator_position(None, 1.0, 0.0), 1.0);
        assert_eq!(tab_indicator_position(Some(0.0), 1.0, 0.0), 0.0);
        assert_eq!(tab_indicator_position(Some(0.0), 1.0, 0.5), 0.5);
        assert_eq!(tab_indicator_position(Some(0.0), 1.0, 1.0), 1.0);
        assert_eq!(tab_indicator_position(Some(1.0), 0.0, 0.25), 0.75);
        // Clamped progress never pushes the highlight past a tab.
        assert_eq!(tab_indicator_position(Some(0.0), 1.0, 4.0), 1.0);
        assert_eq!(tab_indicator_position(Some(1.0), 0.0, -4.0), 1.0);
    }

    #[test]
    fn tab_index_maps_only_the_two_tab_pages() {
        assert_eq!(tab_index(ChatInfoPage::Info), Some(0.0));
        assert_eq!(tab_index(ChatInfoPage::Notifications), Some(1.0));
        assert_eq!(tab_index(ChatInfoPage::Edit), None);
        assert_eq!(tab_index(ChatInfoPage::AddMember), None);
        assert_eq!(tab_index(ChatInfoPage::Permissions), None);
    }
}
