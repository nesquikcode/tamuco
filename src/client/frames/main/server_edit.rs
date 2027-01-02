//! Add/edit server dialog: field focus, toggles, avatar picking and saving
//! the server entry.
use gpui::{Context, Window};
use std::time::Instant;
use uuid::Uuid;

use crate::client::config::{ClientConfig, ServerConfig};
use crate::client::frames::server_dialog::{self, ServerDialogDraft};
use crate::client::net::NetGlobal;

use super::*;

/// Reveal of the server dialog's "Advanced" section: a short fade with a
/// small downward slide, matching the modal appear curve.
const ADVANCED_REVEAL: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(150), Easing::EaseOutCubic);

impl MainView {
    pub fn open_server_dialog(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut draft = ServerDialogDraft::new();
        draft.focused = true;
        self.server_dialog = Some(draft);
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    /// Opens the edit dialog for `index`, pre-filled from the config.
    pub fn open_server_edit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let config = cx.global::<ClientConfig>();
        let Some(server) = config.servers.get(index) else {
            return;
        };
        let mut draft = ServerDialogDraft::edit(index, server);
        draft.focused = true;
        if let Some(error) = cx.global::<NetGlobal>().net.username_error(index) {
            draft.error = Some(format!("Username rejected: {error}"));
        }
        self.server_dialog = Some(draft);
        self.selected_server = Some(index);
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    pub fn dialog_cancel(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_server_overlay();
        crate::client::keyboard::hide_keyboard();
        // The dialog owned keyboard focus; hand it back so the keyboard
        // shortcuts and the menu keep working after the overlay is gone.
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn dialog_uuid_new(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog_set_uuid(None);
        cx.notify();
    }

    pub fn dialog_key_new(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dialog_set_key(None);
        cx.notify();
    }

    pub fn dialog_set_uuid(&mut self, source: Option<usize>) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.uuid_reuse = source;
            draft.error = None;
        }
    }

    pub fn dialog_set_key(&mut self, source: Option<usize>) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.key_pin = source;
            draft.error = None;
        }
    }

    pub fn dialog_focus_name(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.field = server_dialog::DialogField::Name;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn dialog_focus_address(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.field = server_dialog::DialogField::Address;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn dialog_focus_username(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.field = server_dialog::DialogField::Username;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn dialog_focus_profile_nickname(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.field = server_dialog::DialogField::ProfileNickname;
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn dialog_profile_shared(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.profile_separate = false;
            if draft.field == server_dialog::DialogField::ProfileNickname {
                draft.field = server_dialog::DialogField::Username;
            }
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_profile_separate(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.profile_separate = true;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_toggle_advanced(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.advanced_open = !draft.advanced_open;
            if !draft.advanced_open && draft.field == server_dialog::DialogField::ProfileNickname {
                draft.field = server_dialog::DialogField::Username;
            }
            draft.error = None;
            // The advanced section fades and slides in/out; the tween is read
            // in the dialog's render pass and keeps the frame loop alive while
            // it runs.
            draft.advanced_anim.animate_to_with(
                if draft.advanced_open { 1.0 } else { 0.0 },
                Instant::now(),
                ADVANCED_REVEAL,
            );
        }
        cx.notify();
    }

    pub fn dialog_pick_avatar(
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
            let _ = view.update(cx, |view, cx| {
                if let Some(draft) = view.server_dialog.as_mut() {
                    draft.profile_avatar = Some(path);
                    draft.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn dialog_clear_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.profile_avatar = None;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_toggle_auto_connect(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.auto_connect = !draft.auto_connect;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_toggle_clear_pin(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.clear_pin = !draft.clear_pin;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn dialog_submit_click(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_server_dialog(window, cx);
    }

    /// Validates the draft, writes the config and starts or restarts the
    /// connection worker. In edit mode the old entry is restored if saving
    /// fails.
    pub(super) fn submit_server_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.server_dialog.clone() else {
            return;
        };

        let (host, port) = match server_dialog::parse_host_port(&draft.host_port) {
            Ok(address) => address,
            Err(err) => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.error = Some(err);
                }
                cx.notify();
                return;
            }
        };

        let name = {
            let trimmed = draft.name.trim();
            if trimmed.is_empty() {
                format!("{host}:{port}")
            } else {
                trimmed.chars().take(128).collect()
            }
        };

        let username = match draft.username.trim() {
            "" => None,
            raw => match crate::protocol::validate_username(raw) {
                Ok(username) => Some(username),
                Err(err) => {
                    if let Some(draft) = self.server_dialog.as_mut() {
                        draft.error = Some(err);
                    }
                    cx.notify();
                    return;
                }
            },
        };
        let profile = draft.profile();

        if let Some(index) = draft.edit_index {
            self.save_server_edit(index, name, host, port, draft, window, cx);
            return;
        }

        let config = cx.global_mut::<ClientConfig>();

        let uuid = match draft.uuid_reuse {
            None => Uuid::new_v4(),
            Some(index) => config
                .servers
                .get(index)
                .and_then(|server| server.client_uuid)
                .unwrap_or_else(Uuid::new_v4),
        };
        let pinned_key = match draft.key_pin {
            None => None,
            Some(index) => config
                .servers
                .get(index)
                .and_then(|server| server.pinned_server_key.clone()),
        };

        let server = ServerConfig {
            name,
            host,
            port,
            username,
            profile,
            client_uuid: Some(uuid),
            pinned_server_key: pinned_key,
            auto_connect: draft.auto_connect,
        };

        let config_index = config.servers.len();
        config.servers.push(server);
        config.normalize();
        let server = config.servers[config_index].clone();

        if let Err(err) = config.save() {
            config.servers.pop();
            if let Some(draft) = self.server_dialog.as_mut() {
                draft.error = Some(format!("failed to save config: {err}"));
            }
            cx.notify();
            return;
        }

        let net = cx.global::<NetGlobal>().net.clone();
        net.add_server(config_index, server);

        self.selected_server = Some(config_index);
        self.remember_server(cx);
        self.close_server_overlay();
        crate::client::keyboard::hide_keyboard();
        window.refresh();
        cx.notify();
    }

    fn save_server_edit(
        &mut self,
        index: usize,
        name: String,
        host: String,
        port: u16,
        draft: server_dialog::ServerDialogDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(previous) = cx.global::<ClientConfig>().servers.get(index).cloned() else {
            self.close_server_overlay();
            crate::client::keyboard::hide_keyboard();
            cx.notify();
            return;
        };

        let mut updated = previous.clone();
        updated.name = name;
        updated.host = host;
        updated.port = port;
        updated.username = match draft.username.trim() {
            "" => None,
            raw => match crate::protocol::validate_username(raw) {
                Ok(username) => Some(username),
                Err(err) => {
                    if let Some(draft) = self.server_dialog.as_mut() {
                        draft.error = Some(err);
                    }
                    cx.notify();
                    return;
                }
            },
        };
        updated.profile = draft.profile();
        updated.auto_connect = draft.auto_connect;
        if draft.clear_pin {
            updated.pinned_server_key = None;
        }

        let save_result = {
            let config = cx.global_mut::<ClientConfig>();
            config.servers[index] = updated;
            config.normalize();
            let normalized = config.servers[index].clone();
            match config.save() {
                Ok(()) => Ok(normalized),
                Err(err) => {
                    config.servers[index] = previous.clone();
                    Err(err)
                }
            }
        };

        let updated = match save_result {
            Ok(updated) => updated,
            Err(err) => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.error = Some(format!("failed to save config: {err}"));
                }
                cx.notify();
                return;
            }
        };

        let net = cx.global::<NetGlobal>().net.clone();
        let only_name = previous.host == updated.host
            && previous.port == updated.port
            && previous.username == updated.username
            && previous.profile == updated.profile
            && previous.auto_connect == updated.auto_connect
            && previous.pinned_server_key == updated.pinned_server_key
            && previous.client_uuid == updated.client_uuid;
        if only_name {
            net.rename_server(index, updated.name);
        } else {
            net.update_server(index, updated);
        }

        self.selected_server = Some(index);
        self.remember_server(cx);
        self.close_server_overlay();
        crate::client::keyboard::hide_keyboard();
        window.refresh();
        cx.notify();
    }
}
