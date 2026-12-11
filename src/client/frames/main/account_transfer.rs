//! Account transfer panel actions: opening it for one server and copying the
//! generated `tamuco://account/...` link.
use gpui::{ClipboardItem, Context, Window};

use crate::client::config::ClientConfig;
use crate::client::frames::account_transfer::{AccountTransferDraft, QrGrid};
use crate::client::links::{AccountLink, account_link};
use crate::client::net::NetGlobal;

use super::*;

impl MainView {
    /// Builds the transfer link for `index` and opens the panel. The link is
    /// only available after the first connection created a client key: without
    /// that key the server would treat the new device as a different user.
    pub(crate) fn open_account_transfer(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (server, nickname) = {
            let config = cx.global::<ClientConfig>();
            let Some(server) = config.servers.get(index).cloned() else {
                return;
            };
            let nickname = cx.global::<NetGlobal>().net.profile_for(index).nickname;
            (server, nickname)
        };

        let net = cx.global::<NetGlobal>().net.clone();
        let mut draft = AccountTransferDraft::new(
            server.name.clone(),
            server.address(),
            nickname,
            server.username.clone(),
            server.client_uuid(),
        );

        match net.client_key(&server) {
            Ok(key) => {
                let account = AccountLink {
                    host: server.host.clone(),
                    port: server.port,
                    name: server.name.clone(),
                    username: server.username.clone(),
                    nickname: draft.nickname.clone(),
                    uuid: server.client_uuid(),
                    key,
                    pinned_server_key: server.pinned_key().ok().flatten(),
                };
                match account_link(&account) {
                    Some(link) => {
                        draft.qr = QrGrid::encode(&link).map(std::rc::Rc::new);
                        if draft.qr.is_none() {
                            draft.error = Some("Не удалось построить QR-код ссылки.".to_string());
                        }
                        draft.link = Some(link);
                    }
                    None => {
                        draft.error = Some("Не удалось закодировать ссылку.".to_string());
                    }
                }
            }
            Err(err) => {
                eprintln!("tamuco: account transfer: {err}");
                draft.error = Some(
                    "Ключ аккаунта ещё не создан. Подключитесь к серверу и повторите.".to_string(),
                );
            }
        }

        self.account_transfer = Some(draft);
        self.begin_open_overlay();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn account_transfer_close(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_account_transfer(window, cx);
    }

    pub(super) fn close_account_transfer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = self.account_transfer.take() {
            self.start_overlay_close(ClosingOverlay::Transfer(draft));
        }
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn account_transfer_copy(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.account_transfer.as_mut() else {
            return;
        };
        let Some(link) = draft.link.clone() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(link));
        draft.copied = true;
        cx.notify();
    }
}
