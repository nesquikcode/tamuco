//! Account dialog actions: open/cancel, field focus, avatar picking and
//! saving the profile.
use gpui::{Context, Window};

use crate::client::config::ClientConfig;
use crate::client::frames::account_dialog::AccountDialogDraft;
use crate::client::net::NetGlobal;

use super::*;

impl MainView {
    pub fn open_account_dialog(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_account_dialog_now(window, cx);
    }

    pub(super) fn open_account_dialog_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = cx.global::<ClientConfig>().profile.clone();
        let mut draft = AccountDialogDraft::new(&profile);
        draft.focused = true;
        self.account_dialog = Some(draft);
        self.server_dialog = None;
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    pub fn account_dialog_cancel(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_account_overlay();
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    pub fn account_dialog_focus_nickname(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.account_dialog.as_mut() {
            draft.focused = true;
        }
        self.focus_text_input(window, cx);
    }

    pub fn account_dialog_pick_avatar(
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
                if let Some(draft) = view.account_dialog.as_mut() {
                    draft.avatar = Some(path);
                    draft.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn account_dialog_clear_avatar(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.account_dialog.as_mut() {
            draft.avatar = None;
            draft.error = None;
        }
        cx.notify();
    }

    pub fn account_dialog_submit(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_account_dialog(window, cx);
    }

    pub(super) fn submit_account_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.account_dialog.clone() else {
            return;
        };

        let nickname = draft.nickname.trim();
        let profile = crate::client::config::ProfileConfig {
            nickname: (!nickname.is_empty()).then(|| nickname.to_string()),
            avatar: draft.avatar.clone(),
        };
        let save_result = {
            let config = cx.global_mut::<ClientConfig>();
            let previous = config.profile.clone();
            config.profile = profile;
            config.normalize();
            let normalized = config.profile.clone();
            match config.save() {
                Ok(()) => Ok(normalized),
                Err(err) => {
                    config.profile = previous;
                    Err(err)
                }
            }
        };

        let profile = match save_result {
            Ok(profile) => profile,
            Err(err) => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    draft.error = Some(format!("failed to save config: {err}"));
                }
                cx.notify();
                return;
            }
        };

        let net = cx.global::<NetGlobal>().net.clone();
        net.set_global_profile(profile);
        self.close_account_overlay();
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        window.refresh();
        cx.notify();
    }
}
