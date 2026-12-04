use gpui::{Context, Div, Rgba, div, prelude::*, px};
use uuid::Uuid;

use crate::client::avatar;
use crate::client::config::{ClientConfig, EffectiveProfile};
use crate::client::display;
use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::net::NetState;
use crate::client::theme::Theme;
use crate::protocol::chat::{Attachments, ClientChat, ClientMessage};

pub fn render(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    server_index: Option<usize>,
    chats: &[ClientChat],
    selected_chat: Option<Uuid>,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> Div {
    panel(
        config,
        theme,
        layout.chat_list_width,
        true,
        server_index,
        chats,
        selected_chat,
        false,
        net,
        cx,
    )
}

pub fn render_mobile(
    config: &ClientConfig,
    theme: &Theme,
    layout: Layout,
    server_index: Option<usize>,
    menu_open: bool,
    chats: &[ClientChat],
    selected_chat: Option<Uuid>,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> Div {
    panel(
        config,
        theme,
        layout.width,
        false,
        server_index,
        chats,
        selected_chat,
        menu_open,
        net,
        cx,
    )
}

fn panel(
    config: &ClientConfig,
    theme: &Theme,
    width: f32,
    desktop: bool,
    server_index: Option<usize>,
    chats: &[ClientChat],
    selected_chat: Option<Uuid>,
    menu_open: bool,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> Div {
    let active_name = server_index
        .or_else(|| (!config.servers.is_empty()).then_some(0))
        .and_then(|index| config.servers.get(index))
        .map(|server| server.name.clone())
        .unwrap_or_else(|| "No server".to_string());

    let account_name = account_label(config, server_index);
    let account_initial = account_name
        .chars()
        .next()
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    let account_avatar = profile_avatar_path(config, server_index);
    let has_account_avatar = account_avatar.is_some();

    let account_button = div()
        .id("account-settings")
        .flex()
        .items_center()
        .gap(px(6.0))
        .max_w(px(((width - theme.metrics.spacing * 2.0) * 0.55).max(120.0)))
        .min_w(px(0.0))
        .py(px(2.0))
        .rounded(px(4.0))
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .on_click(cx.listener(MainView::open_account_dialog))
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(28.0))
                .flex_shrink_0()
                .rounded_full()
                .overflow_hidden()
                .bg(theme.colors.input.rgba())
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .when_some(account_avatar, |this, path| {
                    this.child(avatar::element(&path))
                })
                .when(!has_account_avatar, |this| this.child(account_initial)),
        )
        .child(
            div()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child(account_name),
        );

    let server_button = {
        // The name plate: switch server (mobile) or open server settings
        // (desktop). Enlarged on touch-first layouts.
        let mut name_part = div()
            .id("active-server-name")
            .flex()
            .items_center()
            .gap(px(6.0))
            .max_w(px((width * 0.45).max(100.0)))
            .px(px(theme.metrics.small_spacing + 4.0))
            .py(px(if !desktop { 8.0 } else { 3.0 }))
            .text_size(px(if !desktop {
                theme.metrics.font_size
            } else {
                theme.metrics.small_font_size
            }))
            .text_color(theme.colors.text_secondary.rgba())
            .hover(|style| style.bg(theme.colors.hover.rgba()))
            .child(div().truncate().child(active_name));
        if desktop {
            if let Some(index) = server_index {
                name_part = name_part.on_click(cx.listener(
                    move |view, _: &gpui::ClickEvent, window: &mut gpui::Window, cx| {
                        view.open_server_edit(index, window, cx);
                    },
                ));
            }
        } else {
            name_part = name_part.on_click(cx.listener(MainView::toggle_server_menu));
        }

        // One plate, two buttons: the name opens the server menu, the "+"
        // adds a server (the mobile chat list has no server rail to hold a
        // dedicated add button). A dark divider separates the halves.
        let mut button = div()
            .id("active-server-settings")
            .flex()
            .items_center()
            .rounded(px(4.0))
            .bg(if menu_open {
                theme.colors.selected.rgba()
            } else {
                theme.colors.input.rgba()
            })
            .overflow_hidden()
            .child(name_part);
        if !desktop {
            button = button
                .child(
                    div()
                        .self_stretch()
                        .w(px(1.0))
                        .bg(theme.colors.divider.rgba()),
                )
                .child(
                    div()
                        .id("add-server-mobile")
                        .flex()
                        .items_center()
                        .justify_center()
                        .px(px(theme.metrics.spacing))
                        .py(px(8.0))
                        .text_size(px(theme.metrics.title_font_size))
                        .text_color(theme.colors.text_secondary.rgba())
                        .hover(|style| style.bg(theme.colors.hover.rgba()))
                        .on_click(cx.listener(MainView::open_server_dialog))
                        .child("+"),
                );
        }
        button
    };

    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(width))
        .h_full()
        .bg(theme.colors.chat_list.rgba())
        .when(desktop, |this| {
            this.border_r_1().border_color(theme.colors.divider.rgba())
        })
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .h(px(theme.metrics.chat_header_height))
                .px(px(theme.metrics.spacing))
                .gap(px(theme.metrics.small_spacing))
                .border_b_1()
                .border_color(theme.colors.divider.rgba())
                .child(account_button)
                .child(server_button.flex_shrink_0()),
        )
        .child(
            div()
                .id("chat-scroll")
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .when(chats.is_empty(), |this| {
                    this.flex()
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
                })
                .children(chats.iter().enumerate().map(|(row_index, chat)| {
                    let uuid = chat.uuid;
                    let is_active = selected_chat == Some(uuid);
                    div()
                        .id(("chat-row", row_index))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(theme.metrics.spacing))
                        .px(px(theme.metrics.spacing))
                        .py(px(theme.metrics.small_spacing / 2.0 + 2.0))
                        .bg(if is_active {
                            theme.colors.selected.rgba()
                        } else {
                            theme.colors.chat_list.rgba()
                        })
                        .hover(|style| style.bg(theme.colors.hover.rgba()))
                        .on_click(
                            cx.listener(
                                move |view,
                                      _: &gpui::ClickEvent,
                                      window: &mut gpui::Window,
                                      cx: &mut gpui::Context<
                                    crate::client::frames::main::MainView,
                                >| {
                                    view.select_chat(uuid, window, cx);
                                },
                            ),
                        )
                        .child(chat_avatar(
                            chat,
                            net,
                            theme,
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
                                        .child(subtitle(chat, server_index, net)),
                                ),
                        )
                })),
        )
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
                            .on_click(cx.listener(MainView::open_chat_dialog))
                            .child(plus_icon(30.0, theme.colors.text_primary.rgba())),
                    )
                }),
        )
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

fn effective_profile(config: &ClientConfig, server_index: Option<usize>) -> EffectiveProfile {
    match active_server_index(config, server_index) {
        Some(index) => config.profile_for(index),
        None => EffectiveProfile {
            nickname: config.profile.nickname.clone(),
            avatar: config.profile.avatar.clone(),
        },
    }
}

fn profile_avatar_path(
    config: &ClientConfig,
    server_index: Option<usize>,
) -> Option<std::path::PathBuf> {
    effective_profile(config, server_index)
        .avatar
        .filter(|path| path.exists())
}

/// Header identity label: nickname first, then the server handle, then the
/// tail of this client's real UUID.
fn account_label(config: &ClientConfig, server_index: Option<usize>) -> String {
    let index = active_server_index(config, server_index);
    let profile = effective_profile(config, server_index);

    if let Some(nickname) = profile
        .nickname
        .filter(|nickname| !nickname.trim().is_empty())
    {
        return nickname;
    }
    if let Some(username) = index.and_then(|index| config.username_for(index)) {
        return username;
    }
    if let Some(uuid) = index
        .and_then(|index| config.servers.get(index))
        .and_then(|server| server.client_uuid)
    {
        return display::short_uuid(uuid);
    }

    "Account".to_string()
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

fn subtitle(chat: &ClientChat, server_index: Option<usize>, net: &NetState) -> String {
    let Some(message) = server_index.and_then(|index| net.last_message(index, chat.uuid)) else {
        return "Нет сообщений".to_string();
    };

    format!(
        "{}: {}",
        display::user_name(Some(&message.author.text), message.uuid),
        message_summary(&message)
    )
}

fn message_summary(message: &ClientMessage) -> String {
    let text = message.content.text.trim();
    if !text.is_empty() {
        return text.split_whitespace().collect::<Vec<_>>().join(" ");
    }

    match message.attachments.first() {
        Some(Attachments::Photo { .. })
        | Some(Attachments::PhotoUrl { .. })
        | Some(Attachments::PhotoFile { .. }) => "Фотография".to_string(),
        Some(Attachments::Video { .. }) => "Видео".to_string(),
        Some(Attachments::Audio { name, .. }) if !name.trim().is_empty() => name.clone(),
        Some(Attachments::Audio { .. }) => "Аудио".to_string(),
        Some(Attachments::File { name, .. }) if !name.trim().is_empty() => name.clone(),
        Some(Attachments::File { .. }) => "Файл".to_string(),
        None => "Сообщение".to_string(),
    }
}
