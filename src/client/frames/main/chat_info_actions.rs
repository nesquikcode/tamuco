//! Chat-info panel actions: open/close, page navigation, avatar picking and
//! queueing edits through the network worker.

use gpui::{ClickEvent, Context, Window};
use sha2::Digest;
use std::time::Instant;
use uuid::Uuid;

use crate::client::config::ClientConfig;
use crate::client::frames::chat_info::{ChatInfoDraft, ChatInfoField, ChatInfoPage};
use crate::client::net::{ChatUpdateRequest, NetGlobal, NetState};
use crate::protocol::chat::{ChatPermissions, ClientChatMember};
use strum::VariantArray;

use super::render::hex_bytes;
use super::*;

impl MainView {
    /// Opens the info panel for the selected chat.
    pub fn open_chat_info(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat_uuid) = self.selected_chat else {
            return;
        };
        let Some(server_index) = self.active_server_index(cx.global::<ClientConfig>()) else {
            return;
        };
        let chat = cx
            .global::<NetGlobal>()
            .net
            .chats(server_index)
            .iter()
            .find(|chat| chat.uuid == chat_uuid)
            .cloned();
        let Some(chat) = chat else {
            return;
        };

        self.chat_info = Some(ChatInfoDraft::new(&chat));
        self.chat_info_anim.animate_to_with(
            1.0,
            Instant::now(),
            AnimationSpec::new(OVERLAY_DURATION, Easing::EaseOutCubic),
        );
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// Opens the panel straight on the notification settings, for the
    /// three-dot header button. The info tab stays one click away.
    pub fn open_chat_settings(
        &mut self,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_chat_info(event, window, cx);
        if let Some(draft) = self.chat_info.as_mut() {
            draft.jump_to_page(ChatInfoPage::Notifications);
        }
        cx.notify();
    }

    /// Starts the closing fade. The draft is dropped once the tween settles.
    pub fn close_chat_info(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_chat_info_panel(window, cx);
    }

    /// Escape closes the panel; on a subpage it returns to the main page first.
    pub fn chat_info_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key != "escape"
            || event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
            || event.keystroke.modifiers.platform
        {
            return false;
        }
        if self.chat_info.as_ref().is_some_and(|draft| {
            !matches!(draft.page, ChatInfoPage::Info | ChatInfoPage::Notifications)
        }) {
            self.chat_info_return_to_info(window, cx);
        } else {
            self.close_chat_info_panel(window, cx);
        }
        true
    }

    fn close_chat_info_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat_info_anim.animate_to_with(
            0.0,
            Instant::now(),
            AnimationSpec::new(OVERLAY_DURATION, Easing::EaseOutCubic),
        );
        if let Some(draft) = self.chat_info.as_mut() {
            draft.focused = false;
        }
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Returns to the main page from any subpage.
    pub fn chat_info_back(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.chat_info_return_to_info(window, cx);
    }

    fn chat_info_return_to_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.chat_info.as_mut() {
            draft.jump_to_page(ChatInfoPage::Info);
            draft.focused = false;
            draft.error = None;
            draft.avatar_path = None;
            draft.member_input.clear();
            draft.permissions_member = None;
        }
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Switches the panel between the info page and the notification settings.
    /// The tab is purely local, so an in-flight profile edit is left alone.
    pub fn chat_info_set_page(
        &mut self,
        page: ChatInfoPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.chat_info.as_mut() else {
            return;
        };
        if draft.pending {
            return;
        }
        if draft.page != page {
            // Info <-> Notifications slides and crossfades (retargeting a
            // running transition smoothly); subpages switch instantly.
            draft.start_tab_transition(page, Instant::now());
        }
        draft.focused = false;
        draft.error = None;
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Address (`host:port`) of the chat's server, used to key notification
    /// settings. Settings are local, so the address is the only identity the
    /// client has for a server between runs.
    fn active_server_address(&self, config: &ClientConfig) -> Option<String> {
        self.active_server_index(config)
            .and_then(|index| config.servers.get(index))
            .map(|server| server.address())
    }

    /// Persists one change to the notification settings. A failed save reverts
    /// the change so the checkbox never lies about what is on disk.
    fn save_notifications_config(
        &self,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut crate::client::config::NotificationsConfig),
    ) {
        let config = cx.global_mut::<ClientConfig>();
        let previous = config.notifications.clone();
        apply(&mut config.notifications);
        config.normalize();
        let mut saved = None;
        if let Err(err) = config.save() {
            config.notifications = previous;
            eprintln!("tamuco: failed to save notification settings: {err}");
        } else {
            saved = Some(config.notifications.clone());
        }
        if let Some(settings) = saved {
            crate::client::notifications::set_settings(settings);
        }
        cx.notify();
    }

    /// Master switch for OS notifications.
    pub fn chat_info_toggle_notifications(
        &mut self,
        _event: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_notifications_config(cx, |settings| {
            settings.enabled = !settings.enabled;
        });
    }

    /// Silences every member of the chat at once.
    pub fn chat_info_toggle_chat_notifications(
        &mut self,
        _event: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.selected_chat else {
            return;
        };
        let Some(address) = self.active_server_address(cx.global::<ClientConfig>()) else {
            return;
        };
        self.save_notifications_config(cx, |settings| {
            let key = crate::client::config::NotificationsConfig::chat_key(&address, chat);
            let enabled = !settings.disabled_chats.contains(&key);
            settings.set_chat_enabled(&address, chat, !enabled);
        });
    }

    /// Silences one member inside the chat. This is not a mute: the member can
    /// still send messages, only the OS notification is suppressed.
    pub fn chat_info_toggle_member_notifications(&mut self, member: Uuid, cx: &mut Context<Self>) {
        let Some(chat_uuid) = self.selected_chat else {
            return;
        };
        let Some(server_index) = self.active_server_index(cx.global::<ClientConfig>()) else {
            return;
        };
        let Some(address) = self.active_server_address(cx.global::<ClientConfig>()) else {
            return;
        };
        let name = cx
            .global::<NetGlobal>()
            .net
            .chats(server_index)
            .iter()
            .find(|chat| chat.uuid == chat_uuid)
            .and_then(|chat| {
                chat.members
                    .iter()
                    .find(|candidate| candidate.uuid == member)
            })
            .map(crate::client::frames::chat_info::notification_member_name);
        let Some(name) = name else {
            return;
        };
        self.save_notifications_config(cx, |settings| {
            let key =
                crate::client::config::NotificationsConfig::user_key(&address, chat_uuid, &name);
            let enabled = !settings.disabled_users.contains(&key);
            settings.set_user_enabled(&address, chat_uuid, &name, !enabled);
        });
    }

    pub fn chat_info_open_edit(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat_uuid) = self.selected_chat else {
            return;
        };
        let Some(server_index) = self.active_server_index(cx.global::<ClientConfig>()) else {
            return;
        };
        let chat = cx
            .global::<NetGlobal>()
            .net
            .chats(server_index)
            .iter()
            .find(|chat| chat.uuid == chat_uuid)
            .cloned();
        let Some(chat) = chat else {
            return;
        };
        if let Some(draft) = self.chat_info.as_mut() {
            draft.sync_from(&chat);
            draft.jump_to_page(ChatInfoPage::Edit);
            draft.field = ChatInfoField::Name;
            draft.focused = false;
            draft.error = None;
            draft.avatar_path = None;
        }
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn chat_info_open_add_member(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_info.as_mut() {
            draft.jump_to_page(ChatInfoPage::AddMember);
            draft.field = ChatInfoField::Member;
            draft.focused = true;
            draft.member_input.clear();
            draft.cursor = TextCursor::default();
            draft.error = None;
        }
        self.focus_text_input(window, cx);
    }

    /// Opens the permissions page for `member_uuid` with the current set as a
    /// local starting point.
    pub fn chat_info_select_member(
        &mut self,
        member_uuid: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(chat_uuid) = self.selected_chat else {
            return;
        };
        let Some(server_index) = self.active_server_index(cx.global::<ClientConfig>()) else {
            return;
        };
        let permissions = cx
            .global::<NetGlobal>()
            .net
            .chats(server_index)
            .iter()
            .find(|chat| chat.uuid == chat_uuid)
            .and_then(|chat| {
                chat.members
                    .iter()
                    .find(|member| member.uuid == member_uuid)
                    .map(|member| member.permissions.clone())
            });
        let Some(permissions) = permissions else {
            return;
        };
        if let Some(draft) = self.chat_info.as_mut() {
            draft.jump_to_page(ChatInfoPage::Permissions);
            draft.permissions_member = Some(member_uuid);
            draft.permissions = permissions;
            draft.focused = false;
            draft.error = None;
        }
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn chat_info_toggle_permission(
        &mut self,
        permission: ChatPermissions,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_info.as_mut() {
            if !draft.permissions.remove(&permission) {
                draft.permissions.insert(permission);
            }
        }
        cx.notify();
    }

    /// Opens the platform picker and hashes the chosen avatar file.
    pub fn chat_info_pick_avatar(
        &mut self,
        _event: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        let view = cx.entity();
        cx.spawn(async move |_weak, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let read = std::fs::read(&path);
            let _ = view.update(cx, |view, cx| {
                if let Some(draft) = view.chat_info.as_mut() {
                    match read {
                        Ok(bytes) => {
                            let hash = hex_bytes(&sha2::Sha256::digest(&bytes));
                            draft.avatar_path = Some(path);
                            draft.avatar_sha256 = Some(hash);
                            draft.error = None;
                        }
                        Err(err) => {
                            draft.error = Some(format!("не удалось прочитать файл: {err}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn chat_info_clear_avatar(
        &mut self,
        _event: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_info.as_mut() {
            draft.avatar_path = None;
            draft.avatar_sha256 = None;
        }
        cx.notify();
    }

    /// Queues the profile edit; an avatar file is uploaded first.
    pub fn chat_info_save_edit(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.chat_info.clone() else {
            return;
        };
        if draft.pending {
            return;
        }
        let name = draft.name.trim();
        if name.is_empty() {
            if let Some(draft) = self.chat_info.as_mut() {
                draft.error = Some("введите название чата".to_string());
            }
            cx.notify();
            return;
        }

        let Some(server_index) = self.active_server_index(cx.global::<ClientConfig>()) else {
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();

        if let Some(path) = draft.avatar_path.clone() {
            let sha256 = draft.avatar_sha256.clone().unwrap_or_default();
            if !net.queue_upload(server_index, path, sha256) {
                if let Some(draft) = self.chat_info.as_mut() {
                    draft.error =
                        Some("не удалось поставить аватар в очередь загрузки".to_string());
                }
                cx.notify();
                return;
            }
        }

        let description = draft.description.trim();
        let request = ChatUpdateRequest::Profile {
            name: name.chars().take(64).collect(),
            description: (!description.is_empty())
                .then(|| description.chars().take(1024).collect()),
            avatar_sha256: draft.avatar_sha256.clone(),
        };
        if !net.queue_chat_update(server_index, draft.chat, request) {
            if let Some(draft) = self.chat_info.as_mut() {
                draft.error = Some("изменение уже отправлено".to_string());
            }
            cx.notify();
            return;
        }

        if let Some(draft) = self.chat_info.as_mut() {
            draft.pending = true;
            draft.focused = false;
            draft.error = None;
        }
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Queues adding the typed username or UUID.
    pub fn chat_info_add_member(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.chat_info.clone() else {
            return;
        };
        if draft.pending {
            return;
        }
        let raw = draft.member_input.trim().to_string();
        if raw.is_empty() {
            if let Some(draft) = self.chat_info.as_mut() {
                draft.error = Some("введите имя пользователя или UUID".to_string());
            }
            cx.notify();
            return;
        }

        let Some(server_index) = self.active_server_index(cx.global::<ClientConfig>()) else {
            return;
        };
        let (uuid, username) = match raw.parse::<Uuid>() {
            Ok(uuid) => (uuid, None),
            Err(_) => (Uuid::nil(), Some(raw)),
        };
        let member = ClientChatMember {
            uuid,
            permissions: Default::default(),
            username,
            nickname: None,
            avatar_sha256: None,
        };
        let net = cx.global::<NetGlobal>().net.clone();
        if !net.queue_chat_update(
            server_index,
            draft.chat,
            ChatUpdateRequest::AddMember(member),
        ) {
            if let Some(draft) = self.chat_info.as_mut() {
                draft.error = Some("изменение уже отправлено".to_string());
            }
            cx.notify();
            return;
        }

        if let Some(draft) = self.chat_info.as_mut() {
            draft.pending = true;
            draft.focused = false;
            draft.error = None;
        }
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    pub fn chat_info_save_permissions(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.chat_info.clone() else {
            return;
        };
        if draft.pending {
            return;
        }
        let Some(member) = draft.permissions_member else {
            return;
        };
        let Some(server_index) = self.active_server_index(cx.global::<ClientConfig>()) else {
            return;
        };
        // Keep the wire order stable so retries serialize identically.
        let permissions: Vec<ChatPermissions> = ChatPermissions::VARIANTS
            .iter()
            .copied()
            .filter(|permission| draft.permissions.contains(permission))
            .collect();
        let net = cx.global::<NetGlobal>().net.clone();
        if !net.queue_chat_update(
            server_index,
            draft.chat,
            ChatUpdateRequest::SetPermissions {
                member,
                permissions,
            },
        ) {
            if let Some(draft) = self.chat_info.as_mut() {
                draft.error = Some("изменение уже отправлено".to_string());
            }
            cx.notify();
            return;
        }

        if let Some(draft) = self.chat_info.as_mut() {
            draft.pending = true;
            draft.error = None;
        }
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// Applies the worker's outcome and closes the panel when its chat is gone.
    pub(super) fn sync_chat_info(&mut self, net: &NetState, server_index: usize) {
        let Some(chat_uuid) = self.chat_info.as_ref().map(|draft| draft.chat) else {
            return;
        };
        let chat = net
            .chats(server_index)
            .iter()
            .find(|chat| chat.uuid == chat_uuid)
            .cloned();
        let Some(chat) = chat else {
            self.chat_info = None;
            self.chat_info_anim.set(0.0);
            return;
        };
        let Some(draft) = self.chat_info.as_mut() else {
            return;
        };

        if let Some(error) = net.chat_update_error(server_index, draft.chat) {
            draft.error = Some(error);
            draft.pending = false;
            net.clear_chat_update_error(server_index, draft.chat);
            return;
        }
        if !draft.pending || net.pending_chat_update(server_index, draft.chat) {
            return;
        }

        // The update went through: leave the subpage and refresh the form from
        // the authoritative snapshot.
        draft.pending = false;
        draft.jump_to_page(ChatInfoPage::Info);
        draft.focused = false;
        draft.avatar_path = None;
        draft.member_input.clear();
        draft.permissions_member = None;
        draft.error = None;
        draft.sync_from(&chat);
    }
}
