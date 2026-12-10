//! Message composition: attachment queueing and sending the draft.
use gpui::{Context, FollowMode, Window};

use crate::client::config::ClientConfig;
use crate::client::formatting;
use crate::client::net::NetGlobal;
use crate::client::widgets::text_edit::TextCursor;
use crate::protocol::chat::SizedContent;

use super::*;

impl MainView {
    pub fn remove_message_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.message_attachments.len() {
            self.message_attachments.remove(index);
            self.message_error = None;
        }
        cx.notify();
    }

    /// Opens the file picker and queues uploads for every selected file.
    pub fn attach_message_file(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_attach = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config).is_some() && self.selected_chat.is_some()
        };
        if !can_attach {
            return;
        }

        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        let view = cx.entity();
        cx.spawn(async move |_weak, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            let _ = view.update(cx, |view, cx| {
                view.attach_paths(paths, cx);
            });
        })
        .detach();
    }

    pub fn send_message(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_message(window, cx);
    }

    /// Queues the input as a message. Files must be fully uploaded first so a
    /// message never references bytes the server does not have yet.
    pub(super) fn submit_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.selected_chat else {
            return;
        };
        let text = self.message_draft.trim().to_string();
        if text.is_empty() && self.message_attachments.is_empty() {
            return;
        }
        // Protocol ranges describe the trimmed text the reader renders.
        let formatting = formatting::to_protocol(&formatting::trimmed(
            &self.message_formatting,
            &self.message_draft,
        ));

        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let Some(server_index) = server_index else {
            self.message_error = Some("нет активного сервера".to_string());
            cx.notify();
            return;
        };

        let net = cx.global::<NetGlobal>().net.clone();
        if let Some(attachment) = self
            .message_attachments
            .iter()
            .find(|attachment| !net.is_uploaded(server_index, &attachment.sha256))
        {
            let error = net
                .upload_error(server_index, &attachment.sha256)
                .unwrap_or_else(|| "файл ещё загружается".to_string());
            self.message_error = Some(error);
            cx.notify();
            return;
        }

        let attachments = self
            .message_attachments
            .iter()
            .map(|attachment| attachment.attachment.clone())
            .collect::<Vec<_>>();

        net.queue_message(
            server_index,
            chat,
            SizedContent { text },
            formatting,
            attachments,
        );

        self.message_draft.clear();
        self.message_formatting.clear();
        self.message_cursor = TextCursor::default();
        self.message_scroll.reset();
        self.message_attachments.clear();
        self.message_error = None;
        self.message_focused = false;
        self.message_list.set_follow_mode(FollowMode::Tail);
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }
}
