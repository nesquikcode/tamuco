//! Create-chat dialog: open/cancel, field focus, member entry, avatar
//! picking, queueing the request and watching its outcome.
use gpui::{Context, Window};
use sha2::Digest;
use uuid::Uuid;

use crate::client::config::ClientConfig;
use crate::client::frames::chat_dialog::{self, ChatCreateDraft};
use crate::client::net::{ChatCreateRequest, NetGlobal, NetState};
use crate::protocol::chat::ClientChatMember;

use super::render::hex_bytes;
use super::*;

impl MainView {
    /// Opens the create-chat dialog for the active server.
    pub fn open_chat_dialog(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_servers = {
            let config = cx.global::<ClientConfig>();
            !config.servers.is_empty()
        };
        if !has_servers {
            return;
        }
        let mut draft = ChatCreateDraft::default();
        draft.focused = true;
        self.chat_dialog = Some(draft);
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_cancel(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_chat_overlay();
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    pub fn chat_dialog_focus_name(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.field = chat_dialog::ChatField::Name;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_focus_description(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.field = chat_dialog::ChatField::Description;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_focus_members(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.field = chat_dialog::ChatField::Members;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_add_member(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.chat_dialog.as_mut() else {
            return;
        };
        let raw = draft.members_raw.clone();
        if !raw.trim().is_empty() {
            draft.members.push(chat_dialog::MemberEntry::parse(raw));
        }
        draft.members_raw.clear();
        draft.focused = true;
        self.focus_text_input(window, cx);
    }

    pub fn chat_dialog_remove_member_value(&mut self, value: String, cx: &mut Context<Self>) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.members.retain(|entry| entry.raw != value);
        }
        cx.notify();
    }

    /// Opens the platform file picker and hashes the chosen avatar file.
    pub fn chat_dialog_pick_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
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
                if let Some(draft) = view.chat_dialog.as_mut() {
                    match read {
                        Ok(bytes) => {
                            let hash = hex_bytes(&sha2::Sha256::digest(&bytes));
                            draft.avatar_path = Some(path);
                            draft.avatar_sha256 = Some(hash);
                            draft.error = None;
                        }
                        Err(err) => {
                            draft.error = Some(format!("could not read avatar file: {err}"));
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn chat_dialog_clear_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.avatar_path = None;
            draft.avatar_sha256 = None;
        }
        cx.notify();
    }

    pub fn chat_dialog_submit(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_chat_dialog(window, cx);
    }

    /// Queues the chat creation. The dialog watches the worker's outcome and
    /// closes on `NewChat` or shows the failure reason.
    pub(super) fn submit_chat_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.chat_dialog.clone() else {
            return;
        };
        if draft.pending {
            return;
        }

        let name = draft.name.trim();
        if name.is_empty() {
            if let Some(draft) = self.chat_dialog.as_mut() {
                draft.error = Some("enter a chat name".to_string());
            }
            window.focus(&self.key_focus, cx);
            cx.notify();
            return;
        }

        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let Some(server_index) = server_index else {
            if let Some(draft) = self.chat_dialog.as_mut() {
                draft.error = Some("no server configured".to_string());
            }
            cx.notify();
            return;
        };

        let members = draft
            .members
            .iter()
            .map(|entry| ClientChatMember {
                uuid: entry.uuid.unwrap_or_else(Uuid::nil),
                permissions: Default::default(),
                username: entry.username.clone(),
                nickname: None,
                avatar_sha256: None,
            })
            .collect();

        let net = cx.global::<NetGlobal>().net.clone();

        // The server resolves the chat avatar by its hash, so the file must be
        // queued before the creation packet. The session loop sends all
        // pending chunks before `CreateChat`.
        if let (Some(path), Some(sha256)) = (draft.avatar_path.clone(), draft.avatar_sha256.clone())
        {
            if !net.queue_upload(server_index, path, sha256) {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    draft.error = Some("avatar file could not be uploaded".to_string());
                }
                cx.notify();
                return;
            }
        }

        let request = ChatCreateRequest {
            name: name.chars().take(64).collect(),
            unique_name: None,
            description: {
                let description = draft.description.trim();
                (!description.is_empty()).then(|| description.chars().take(1024).collect())
            },
            avatar_sha256: draft.avatar_sha256.clone(),
            members,
        };

        if !net.queue_chat_create(server_index, request) {
            if let Some(draft) = self.chat_dialog.as_mut() {
                draft.error = Some("a chat is already being created".to_string());
            }
            cx.notify();
            return;
        }

        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.pending = true;
            draft.error = None;
        }
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// Watches a submitted creation. A server failure is shown and the dialog
    /// stays open; a `NewChat` closes it.
    pub(super) fn sync_chat_dialog(&mut self, net: &NetState, server_index: usize) {
        let pending = {
            let Some(draft) = self.chat_dialog.as_ref() else {
                return;
            };
            if !draft.pending {
                return;
            }
            net.pending_chat_create(server_index)
        };

        let error = net.chat_create_error(server_index);
        if let Some(draft) = self.chat_dialog.as_mut() {
            if let Some(error) = error {
                draft.error = Some(error);
                draft.pending = false;
                net.clear_chat_create_error(server_index);
                return;
            }
        }

        if !pending {
            self.close_chat_overlay();
            crate::client::keyboard::hide_keyboard();
        }
    }
}
