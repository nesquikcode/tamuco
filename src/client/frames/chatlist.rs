use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Div, ListState, Rgba, SharedString, WeakEntity, canvas, div, list, prelude::*, px};
use uuid::Uuid;

use crate::client::avatar;
use crate::client::config::ClientConfig;
use crate::client::display;
use crate::client::frames::main::{MainView, drawer_width, register_drawer_gesture, view_listener};
use crate::client::layout::Layout;
use crate::client::net::NetState;
use crate::client::theme::Theme;
use crate::protocol::chat::ClientChat;

pub fn render(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    server_index: Option<usize>,
    chats: &Arc<Vec<ClientChat>>,
    selected_chat: Option<Uuid>,
    net: &Arc<NetState>,
    list_state: &ListState,
    view: &WeakEntity<MainView>,
) -> Div {
    panel(
        config,
        theme,
        layout.chat_list_width,
        true,
        server_index,
        chats,
        selected_chat,
        net,
        list_state,
        view,
    )
}

pub fn render_mobile(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    server_index: Option<usize>,
    chats: &Arc<Vec<ClientChat>>,
    selected_chat: Option<Uuid>,
    net: &Arc<NetState>,
    list_state: &ListState,
    view: &WeakEntity<MainView>,
) -> Div {
    panel(
        config,
        theme,
        layout.width,
        false,
        server_index,
        chats,
        selected_chat,
        net,
        list_state,
        view,
    )
}

fn panel(
    config: &ClientConfig,
    theme: &Theme,
    width: f32,
    desktop: bool,
    server_index: Option<usize>,
    chats: &Arc<Vec<ClientChat>>,
    selected_chat: Option<Uuid>,
    net: &Arc<NetState>,
    list_state: &ListState,
    view: &WeakEntity<MainView>,
) -> Div {
    // Only the rows inside the viewport are built. The list keeps the scroll
    // position while mobile unmounts the whole chat list behind the chat pane.
    let rows: gpui::AnyElement = if chats.is_empty() {
        div()
            .flex()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(theme.metrics.small_spacing))
            .px(px(theme.metrics.spacing))
            .child(
                div()
                    .text_color(theme.colors.text_secondary.rgba())
                    .text_size(px(theme.metrics.font_size))
                    .child(empty_hint()),
            )
            .into_any_element()
    } else {
        let theme = theme.clone();
        let chats = chats.clone();
        let net = net.clone();
        let view = view.clone();
        list(list_state.clone(), move |row_index, _window, _cx| {
            let chat = &chats[row_index];
            let uuid = chat.uuid;
            let is_active = selected_chat == Some(uuid);
            let row = div()
                .id(("chat-row", row_index))
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme.metrics.spacing))
                .px(px(theme.metrics.spacing))
                .py(px(theme.metrics.small_spacing / 2.0 + 2.0))
                // The panel behind the list already paints `chat_list`, so a
                // row only has to paint the selected one: a full-width fill
                // per visible row was 19 screens' worth of overdraw over the
                // panel colour, and the hover style still covers the rest.
                .when(is_active, |row| row.bg(theme.colors.selected.rgba()))
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(view_listener(
                    &view,
                    move |view, _: &gpui::ClickEvent, window, cx| {
                        view.select_chat(uuid, window, cx);
                    },
                ))
                .child(chat_avatar(
                    chat,
                    net.as_ref(),
                    &theme,
                    (theme.metrics.avatar_size - 4.0).max(28.0),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(theme.metrics.font_size))
                                .text_color(theme.colors.text_primary.rgba())
                                .truncate()
                                .child(chat.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(theme.metrics.small_font_size))
                                .text_color(theme.colors.text_muted.rgba())
                                .truncate()
                                .child(subtitle(chat, server_index, net.as_ref())),
                        ),
                );
            row.into_any_element()
        })
        .flex()
        .flex_1()
        .min_h(px(0.0))
        .into_any_element()
    };

    let mut panel = div()
        .flex()
        .flex_col()
        .relative()
        .flex_shrink_0()
        .w(px(width))
        .h_full()
        .bg(theme.colors.chat_list.rgba())
        // A border is painted as a second quad over the whole element with
        // `border_widths`, so `border_r_1()` on this panel was another
        // full-height quad for a 1 px line. An absolutely positioned line
        // covers the same pixels for 1/width of the fill.
        .when(desktop, |this| {
            this.child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .right(px(0.0))
                    .w(px(1.0))
                    .h_full()
                    .bg(theme.colors.divider.rgba()),
            )
        })
        .child(rows)
        .child(
            // Circular "+" button pinned to the bottom-left inside the panel,
            // to create a chat in the active server. Hidden with no servers.
            // The row mirrors the horizontal inset so the button sits the same
            // distance from the left edge and the bottom edge.
            div()
                .flex()
                .items_center()
                .px(px(theme.metrics.spacing))
                .pb(px(theme.metrics.spacing))
                .when(!config.servers.is_empty(), |this| {
                    this.child(
                        div()
                            .id("create-chat")
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .size(px(52.0))
                            .rounded_full()
                            .bg(theme.colors.accent.rgba())
                            .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
                            .on_click(view_listener(&view, MainView::open_chat_dialog))
                            .child(plus_icon(30.0, theme.colors.text_primary.rgba())),
                    )
                }),
        );

    if !desktop {
        // The mobile chat list is the surface the settings-drawer swipe starts
        // on. The canvas paints nothing and has no hitbox, so rows keep their
        // clicks and the list keeps its scroll; it only registers the window
        // listener that follows touch pans (see `register_drawer_gesture`).
        let view = view.clone();
        let panel_width = drawer_width(width);
        panel = panel.child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    // The open drawer covers the top bar as well, so the swipe
                    // surface starts at the window top rather than the list's.
                    let height = f32::from(window.viewport_size().height);
                    let left = f32::from(bounds.origin.x);
                    register_drawer_gesture(
                        window,
                        &view,
                        (left, 0.0, panel_width, height),
                        panel_width,
                    );
                },
            )
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .size_full(),
        );
    }

    panel
}

fn empty_hint() -> &'static str {
    "Chats will appear here after connecting"
}

/// Hand-drawn "+" for the create-chat button. A text glyph sits on the font's
/// line box, which left it visibly high inside the circle on Android; two
/// centered bars are optically exact on every platform.
fn plus_icon(size: f32, color: Rgba) -> Div {
    let thickness = (size * 0.13).max(2.0);
    let length = size * 0.8;
    let bar_offset = (size - length) / 2.0;
    let cross_offset = (size - thickness) / 2.0;

    div()
        .flex_shrink_0()
        .relative()
        .size(px(size))
        .child(
            div()
                .absolute()
                .left(px(bar_offset))
                .top(px(cross_offset))
                .w(px(length))
                .h(px(thickness))
                .rounded(px(thickness / 2.0))
                .bg(color),
        )
        .child(
            div()
                .absolute()
                .left(px(cross_offset))
                .top(px(bar_offset))
                .w(px(thickness))
                .h(px(length))
                .rounded(px(thickness / 2.0))
                .bg(color),
        )
}

fn active_server_index(config: &ClientConfig, server_index: Option<usize>) -> Option<usize> {
    server_index.or_else(|| (!config.servers.is_empty()).then_some(0))
}

/// Nickname override for one server, borrowed from the config so reading the
/// profile does not clone it on every frame. Precedence matches
/// [`ClientConfig::profile_for`]: the active server's override, then the
/// shared profile. With no servers configured the shared profile still wins,
/// so an account set up before the first server shows up in the drawer.
fn effective_nickname(config: &ClientConfig, server_index: Option<usize>) -> Option<&str> {
    active_server_index(config, server_index)
        .and_then(|index| config.servers.get(index))
        .and_then(|server| server.profile.as_ref())
        .and_then(|profile| profile.nickname.as_deref())
        .or(config.profile.nickname.as_deref())
}

/// Avatar path override for one server, borrowed from the config. Same
/// server-override-then-shared-profile fallback as `effective_nickname`.
fn effective_avatar(config: &ClientConfig, server_index: Option<usize>) -> Option<&Path> {
    active_server_index(config, server_index)
        .and_then(|index| config.servers.get(index))
        .and_then(|server| server.profile.as_ref())
        .and_then(|profile| profile.avatar.as_deref())
        .or(config.profile.avatar.as_deref())
}

fn profile_avatar_path(config: &ClientConfig, server_index: Option<usize>) -> Option<PathBuf> {
    let path = effective_avatar(config, server_index)?;
    avatar::path_exists(path).then(|| path.to_path_buf())
}

/// Header identity label: nickname first, then the server handle, then the
/// tail of this client's real UUID.
fn account_label_text(
    nickname: Option<&str>,
    username: Option<&str>,
    uuid: Option<Uuid>,
) -> String {
    if let Some(nickname) = nickname.filter(|nickname| !nickname.trim().is_empty()) {
        return nickname.to_string();
    }
    if let Some(username) = username {
        return username.to_string();
    }
    if let Some(uuid) = uuid {
        return display::short_uuid(uuid);
    }

    "Account".to_string()
}

/// `@handle` shown under the nickname. Falls back to the short client UUID
/// when no explicit username is configured for the active server.
fn account_handle_text(username: Option<&str>, uuid: Option<Uuid>) -> String {
    if let Some(username) = username {
        return format!("@{username}");
    }
    if let Some(uuid) = uuid {
        return format!("@{}", display::short_uuid(uuid));
    }

    "@account".to_string()
}

/// Cached account card text and the config values it was built from.
///
/// The settings drawer renders its card every frame while open; formatting the
/// label and handle allocated on every call. The text only changes when the
/// nickname, username or client UUID changes, so the last result is kept per
/// thread (the drawer renders on the UI thread).
struct CachedAccountText {
    index: Option<usize>,
    nickname: Option<String>,
    username: Option<String>,
    uuid: Option<Uuid>,
    label: String,
    handle: String,
}

impl CachedAccountText {
    fn matches(
        &self,
        index: Option<usize>,
        nickname: Option<&str>,
        username: Option<&str>,
        uuid: Option<Uuid>,
    ) -> bool {
        self.index == index
            && self.nickname.as_deref() == nickname
            && self.username.as_deref() == username
            && self.uuid == uuid
    }
}

std::thread_local! {
    static ACCOUNT_TEXT: RefCell<Option<CachedAccountText>> = const { RefCell::new(None) };
}

/// Nickname, `@handle` and optional avatar for the active server.
pub(crate) fn account_identity(
    config: &ClientConfig,
    server_index: Option<usize>,
) -> (String, String, Option<PathBuf>) {
    let index = active_server_index(config, server_index);
    let server = index.and_then(|index| config.servers.get(index));
    let nickname = effective_nickname(config, server_index);
    let username = server.and_then(|server| server.username.as_deref());
    let uuid = server.and_then(|server| server.client_uuid);

    let (label, handle) = ACCOUNT_TEXT.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(cached) = cache.as_ref() {
            if cached.matches(index, nickname, username, uuid) {
                return (cached.label.clone(), cached.handle.clone());
            }
        }
        let label = account_label_text(nickname, username, uuid);
        let handle = account_handle_text(username, uuid);
        *cache = Some(CachedAccountText {
            index,
            nickname: nickname.map(str::to_string),
            username: username.map(str::to_string),
            uuid,
            label: label.clone(),
            handle: handle.clone(),
        });
        (label, handle)
    });

    (label, handle, profile_avatar_path(config, server_index))
}

pub(crate) fn chat_avatar(chat: &ClientChat, net: &NetState, theme: &Theme, size: f32) -> Div {
    let image = chat
        .avatar_sha256
        .as_deref()
        .and_then(|hash| net.cached_file(hash));

    let fallback = chat
        .name
        .trim()
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();

    let mut avatar = div()
        .flex_shrink_0()
        .size(px(size))
        .rounded(px(size / 2.0))
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.colors.accent.rgba())
        .text_size(px(theme.metrics.font_size))
        .text_color(theme.colors.text_primary.rgba());

    if let Some(path) = image {
        avatar = avatar.child(avatar::element(&path));
    } else {
        avatar = avatar.child(fallback);
    }

    avatar
}

fn subtitle(chat: &ClientChat, server_index: Option<usize>, net: &NetState) -> SharedString {
    SharedString::from(net.chat_subtitle(server_index, chat.uuid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::config::{ProfileConfig, ServerConfig};

    #[test]
    fn account_identity_falls_back_to_the_shared_profile_without_servers() {
        let mut config = ClientConfig::default();
        config.profile.nickname = Some("nick".to_string());
        config.profile.avatar = Some(PathBuf::from("avatar.png"));

        assert_eq!(effective_nickname(&config, None), Some("nick"));
        assert_eq!(
            effective_avatar(&config, None),
            Some(Path::new("avatar.png"))
        );

        let (label, handle, _) = account_identity(&config, None);
        assert_eq!(label, "nick");
        assert_eq!(handle, "@account");
    }

    #[test]
    fn account_identity_prefers_the_server_profile_override() {
        let mut config = ClientConfig::default();
        config.profile.nickname = Some("shared".to_string());
        config.servers.push(ServerConfig {
            username: Some("handle".to_string()),
            profile: Some(ProfileConfig {
                nickname: Some("server-nick".to_string()),
                avatar: Some(PathBuf::from("server.png")),
            }),
            ..ServerConfig::default()
        });

        assert_eq!(effective_nickname(&config, None), Some("server-nick"));
        assert_eq!(
            effective_avatar(&config, None),
            Some(Path::new("server.png"))
        );

        let (label, handle, _) = account_identity(&config, None);
        assert_eq!(label, "server-nick");
        assert_eq!(handle, "@handle");
    }
}
