//! Host context handed to a server plugin for one hook call.
//!
//! The context is created per call, borrowed from the core state, and never
//! stored by a plugin. Every operation checks the capability granted in the
//! plugin manifest, so a plugin without `messages.read` cannot read history
//! even though the core state is in the same process.

use std::path::Path;

use uuid::Uuid;

use crate::logging::logger::Logger;
use crate::protocol::chat::{
    Attachments, ServerChat, ServerMessage, ServerUser, SizedContent, TextFormatting,
};
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::packets::packets::Server;
use crate::server::data::{AcceptedMessage, ServerVars};
use crate::server::router::RouterHandle;

use super::Capability;

/// What a plugin may do during one call.
pub struct Context<'a> {
    /// Authenticated user whose packet triggered the call.
    pub caller: Uuid,
    pub access: ConnectionAccess,
    /// Server clock, so plugins do not need their own timer for stamps.
    pub now_ms: u64,
    pub log: &'a Logger,
    state: &'a mut ServerVars,
    router: &'a RouterHandle,
    capabilities: &'a [Capability],
}

impl<'a> Context<'a> {
    pub(super) fn new(
        caller: Uuid,
        access: ConnectionAccess,
        state: &'a mut ServerVars,
        router: &'a RouterHandle,
        log: &'a Logger,
        capabilities: &'a [Capability],
        now_ms: u64,
    ) -> Self {
        Self {
            caller,
            access,
            now_ms,
            log,
            state,
            router,
            capabilities,
        }
    }

    /// Whether this plugin holds `capability`.
    pub fn has_capability(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }

    /// Chat record by UUID. Requires `messages.read`.
    pub fn chat(&self, chat: Uuid) -> Option<&ServerChat> {
        if !self.has_capability(Capability::MessagesRead) {
            return None;
        }
        self.state.chats.get(&chat)
    }

    /// Chats `user` belongs to. Requires `messages.read`.
    pub fn chats_for(&self, user: Uuid) -> Vec<&ServerChat> {
        if !self.has_capability(Capability::MessagesRead) {
            return Vec::new();
        }
        self.state
            .chats
            .values()
            .filter(|chat| chat.contains_user(user))
            .collect()
    }

    /// User record by UUID. Requires `users.read`.
    pub fn user(&self, user: Uuid) -> Option<&ServerUser> {
        if !self.has_capability(Capability::UsersRead) {
            return None;
        }
        self.state.users.get(&user)
    }

    /// Stored messages of one chat. Requires `messages.read`.
    pub fn messages(&self, chat: Uuid) -> Option<&[ServerMessage]> {
        if !self.has_capability(Capability::MessagesRead) {
            return None;
        }
        self.state.messages.get(&chat).map(Vec::as_slice)
    }

    /// Sends one packet through the core router. Requires `net.send`.
    pub fn send(&self, recipient: Uuid, packet: Server) -> bool {
        if !self.has_capability(Capability::NetSend) {
            return false;
        }
        self.router.send_to(recipient, packet)
    }

    /// Stores a message as `caller` through the core validation and ordering
    /// path, then broadcasts it to the chat. Requires `messages.write`.
    ///
    /// `client_msg_id` is the plugin's own dedup key (usually a fresh UUID).
    pub fn send_message(
        &mut self,
        chat: Uuid,
        client_msg_id: Uuid,
        content: SizedContent,
        formatting: Vec<TextFormatting>,
        attachments: Vec<Attachments>,
    ) -> Result<AcceptedMessage, String> {
        if !self.has_capability(Capability::MessagesWrite) {
            return Err("missing capability messages.write".to_string());
        }

        let accepted = self.state.accept_message(
            self.caller,
            chat,
            client_msg_id,
            content,
            formatting,
            attachments,
        )?;

        if !accepted.duplicate {
            let _ = self.router.send_to(
                self.caller,
                Server::NewMessage {
                    message: accepted.message.to_client(true),
                    client_msg_id: None,
                },
            );
            for recipient in self.state.chat_recipient_uuids(chat, self.caller) {
                let _ = self.router.send_to(
                    recipient,
                    Server::NewMessage {
                        message: accepted.message.to_client(false),
                        client_msg_id: None,
                    },
                );
            }
        }

        Ok(accepted)
    }

    /// Content-addressed file directory. Requires `files.read`.
    pub fn files_dir(&self) -> Option<&Path> {
        if !self.has_capability(Capability::FilesRead) {
            return None;
        }
        Some(&self.state.files_dir)
    }
}
