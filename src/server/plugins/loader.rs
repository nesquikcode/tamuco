//! Server-side dynamic plugin loader.
//!
//! Mirrors the client loader: scan a directory, resolve the ABI entry symbol,
//! validate the manifest and adapt every module to the server [`Plugin`] trait.
//! The library stays loaded until the wrapper is dropped.
//!
//! Capability enforcement lives at this wrapper and in [`PluginHost`]: a
//! rewrite is applied only with `messages.write`, a rejection only with
//! `messages.reject`, and the ABI exposes no state access, so capability-gated
//! context operations stay available only to in-process plugins.

use std::path::Path;

use uuid::Uuid;

use tamuco_plugin_sdk::{
    ChatInfo, Command as SdkCommand, DraftDecision, DraftMessage, PluginReply as SdkPluginReply,
    PluginUuid, StoredMessage, op,
};

use crate::logging::logger::Logger;
use crate::protocol::chat::{ServerChat, ServerMessage};
use crate::protocol::plugin::{Capability, PluginManifest};

use super::{HookOutcome, NewMessage, Plugin, PluginHost, PluginReply};

/// One native module adapted to the server [`Plugin`] trait.
struct LoadedPlugin {
    native: crate::plugin_loader::NativePlugin,
    manifest: PluginManifest,
}

impl LoadedPlugin {
    fn new(native: crate::plugin_loader::NativePlugin) -> Result<Self, String> {
        let path = native.path().display().to_string();
        let raw = native
            .manifest()
            .map_err(|error| format!("{path}: failed to read manifest: {error}"))?;
        let manifest =
            crate::plugin_loader::host_manifest(raw).map_err(|error| format!("{path}: {error}"))?;
        Ok(Self { native, manifest })
    }
}

impl Plugin for LoadedPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn on_startup(&mut self, _ctx: &mut super::Context<'_>) {
        let _ = self.native.call::<(), Vec<SdkCommand>>(op::STARTUP, &());
    }

    fn on_shutdown(&mut self, _ctx: &mut super::Context<'_>) {
        let _ = self.native.call::<(), ()>(op::SHUTDOWN, &());
    }

    fn on_message_before_accept(
        &mut self,
        _ctx: &mut super::Context<'_>,
        message: &mut NewMessage,
    ) -> HookOutcome {
        let draft = DraftMessage {
            chat: convert_uuid(message.chat),
            author: convert_uuid(message.author),
            text: message.text.clone(),
            attachment_count: u32::try_from(message.attachments.len()).unwrap_or(u32::MAX),
        };
        let decision = match self
            .native
            .call::<DraftMessage, DraftDecision>(op::BEFORE_ACCEPT, &draft)
        {
            Ok(decision) => decision,
            Err(_) => DraftDecision::accept(),
        };

        if let Some(text) = decision.text
            && self.manifest.has(Capability::MessagesWrite)
        {
            message.text = text;
        }
        if let Some(reason) = decision.reject_reason
            && self.manifest.has(Capability::MessagesReject)
        {
            return HookOutcome::Reject { reason };
        }
        HookOutcome::Accept
    }

    fn on_message_after_accept(&mut self, _ctx: &super::Context<'_>, message: &ServerMessage) {
        let stored = StoredMessage {
            chat: convert_uuid(message.chat_uuid),
            author: convert_uuid(message.uuids.real_uuid),
            sent_at: message.sent_at,
            text: message.content.text.clone(),
        };
        let _ = self
            .native
            .call::<StoredMessage, ()>(op::AFTER_ACCEPT, &stored);
    }

    fn on_chat_created(&mut self, _ctx: &super::Context<'_>, chat: &ServerChat) {
        let info = ChatInfo {
            id: convert_uuid(chat.uuid),
            title: chat.name.clone(),
        };
        let _ = self.native.call::<ChatInfo, ()>(op::CHAT_CREATED, &info);
    }

    fn on_plugin_packet(&mut self, _ctx: &mut super::Context<'_>, payload: &[u8]) -> PluginReply {
        match self
            .native
            .call::<[u8], SdkPluginReply>(op::PLUGIN_PACKET, payload)
        {
            Ok(SdkPluginReply::None) => PluginReply::None,
            Ok(SdkPluginReply::Reply(payload)) => PluginReply::Reply(payload),
            Ok(SdkPluginReply::Error(reason)) => PluginReply::Error(reason),
            Err(error) => PluginReply::Error(error.to_string()),
        }
    }
}

/// Scans `directory` and returns server plugin wrappers ready for
/// [`PluginHost::new`].
pub fn load_plugins(directory: &Path, log: &Logger) -> Vec<Box<dyn Plugin>> {
    let mut plugins: Vec<Box<dyn Plugin>> = Vec::new();
    for native in crate::plugin_loader::load_native_plugins(directory, log) {
        let path = native.path().display().to_string();
        match LoadedPlugin::new(native) {
            Ok(plugin) => plugins.push(Box::new(plugin)),
            Err(error) => log.warn(&format!("skipping plugin {path}: {error}")),
        }
    }
    plugins
}

/// Like [`load_plugins`], but validates the host. A failure is logged and the
/// server starts with an empty host, exactly as if no plugin were installed.
pub fn load_host(directory: &Path, log: &Logger) -> PluginHost {
    match PluginHost::new(load_plugins(directory, log)) {
        Ok(host) => host,
        Err(error) => {
            log.error(&format!("failed to build plugin host: {error}"));
            PluginHost::empty()
        }
    }
}

fn convert_uuid(uuid: Uuid) -> PluginUuid {
    PluginUuid(*uuid.as_bytes())
}
