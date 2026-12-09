//! Server plugin trait and host.
//!
//! The host owns every loaded plugin and is the only caller of hook methods.
//! Hooks run under [`std::panic::catch_unwind`], so one broken plugin cannot
//! take the server down; the host logs and continues. State, routing and
//! message ordering stay in the core: plugins receive a [`Context`] and act
//! through it.

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use crate::logging::logger::Logger;
use crate::protocol::chat::{Attachments, ServerChat, ServerMessage};
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::plugin::{
    MAX_PLUGIN_ADVERTS, PLUGIN_API_VERSION, PluginAdvert, PluginId, payload_fits,
};
use crate::server::data::ServerVars;
use crate::server::router::RouterHandle;

use super::context::Context;
use super::{Capability, PluginManifest};

/// Message being validated, before the core assigns `sent_at` and stores it.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub chat: Uuid,
    pub author: Uuid,
    pub text: String,
    pub attachments: Vec<Attachments>,
}

/// Decision of the `on_message_before_accept` hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    Accept,
    Reject { reason: String },
}

/// What a plugin answered to its own packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginReply {
    /// No reply. The core sends nothing.
    None,
    /// Opaque payload delivered as `Server::Plugin`.
    Reply(Vec<u8>),
    /// The packet was addressed to this plugin but could not be handled.
    Error(String),
}

/// Host result for `Client::Plugin`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginDispatch {
    /// No plugin with this id is loaded.
    Unknown,
    /// The plugin consumed the packet without a reply.
    Handled,
    Reply {
        plugin_id: PluginId,
        payload: Vec<u8>,
    },
    Error {
        plugin_id: PluginId,
        reason: String,
    },
}

/// One dynamically loaded module. `Send` is required so the host can be
/// shared by connection tasks; the core serializes calls with its own mutex.
pub trait Plugin: Send {
    fn manifest(&self) -> &PluginManifest;

    /// Called once when the host starts, before any connection is served.
    fn on_startup(&mut self, _ctx: &mut Context<'_>) {}

    /// Called once on shutdown. Keep it short.
    fn on_shutdown(&mut self, _ctx: &mut Context<'_>) {}

    /// Moderation/automation seam: rewrite `message` or reject it.
    fn on_message_before_accept(
        &mut self,
        _ctx: &mut Context<'_>,
        _message: &mut NewMessage,
    ) -> HookOutcome {
        HookOutcome::Accept
    }

    /// Notification after the core stored and ordered a message.
    fn on_message_after_accept(&mut self, _ctx: &Context<'_>, _message: &ServerMessage) {}

    /// Notification after a chat was created.
    fn on_chat_created(&mut self, _ctx: &Context<'_>, _chat: &ServerChat) {}

    /// A `Client::Plugin` payload addressed to this plugin.
    fn on_plugin_packet(&mut self, _ctx: &mut Context<'_>, _payload: &[u8]) -> PluginReply {
        PluginReply::None
    }
}

/// Owns every loaded server plugin.
pub struct PluginHost {
    plugins: Vec<Box<dyn Plugin>>,
}

impl PluginHost {
    /// Validates manifests: unique ids, the host API version and the advert
    /// limit. Returns an error instead of loading a mismatched plugin.
    pub fn new(plugins: Vec<Box<dyn Plugin>>) -> Result<Self, String> {
        if plugins.len() > MAX_PLUGIN_ADVERTS {
            return Err(format!(
                "too many plugins: {} (maximum {MAX_PLUGIN_ADVERTS})",
                plugins.len()
            ));
        }

        let mut ids = HashSet::new();
        for plugin in &plugins {
            let manifest = plugin.manifest();
            if manifest.api != PLUGIN_API_VERSION {
                return Err(format!(
                    "plugin '{}' targets host api {}, this build implements {PLUGIN_API_VERSION}",
                    manifest.name, manifest.api
                ));
            }
            if !ids.insert(manifest.id) {
                return Err(format!(
                    "duplicate plugin id {} ('{}')",
                    manifest.id, manifest.name
                ));
            }
        }

        Ok(Self { plugins })
    }

    /// A host with no plugins. The core behaves exactly as before.
    pub fn empty() -> Self {
        Self {
            plugins: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }

    /// Advertisement sent to clients right after `ConnectionAccept`.
    pub fn adverts(&self) -> Vec<PluginAdvert> {
        self.plugins
            .iter()
            .map(|plugin| {
                let manifest = plugin.manifest();
                PluginAdvert::new(manifest.id, manifest.name.clone(), manifest.required)
            })
            .collect()
    }

    /// Ids of plugins that must exist on both sides (`required`).
    pub fn required(&self) -> Vec<PluginId> {
        self.plugins
            .iter()
            .filter(|plugin| plugin.manifest().required)
            .map(|plugin| plugin.manifest().id)
            .collect()
    }

    /// Required ids missing from the set the client reported.
    pub fn missing_required(&self, installed: &[PluginId]) -> Vec<PluginId> {
        let installed: HashSet<PluginId> = installed.iter().copied().collect();
        self.required()
            .into_iter()
            .filter(|id| !installed.contains(id))
            .collect()
    }

    pub fn startup(&mut self, state: &mut ServerVars, router: &RouterHandle, log: &Logger) {
        let now = now_ms();
        for plugin in &mut self.plugins {
            with_context(
                plugin,
                Uuid::nil(),
                ConnectionAccess::FULL,
                state,
                router,
                log,
                now,
                |plugin, ctx| plugin.on_startup(ctx),
            );
        }
    }

    pub fn shutdown(&mut self, state: &mut ServerVars, router: &RouterHandle, log: &Logger) {
        let now = now_ms();
        for plugin in &mut self.plugins {
            with_context(
                plugin,
                Uuid::nil(),
                ConnectionAccess::FULL,
                state,
                router,
                log,
                now,
                |plugin, ctx| plugin.on_shutdown(ctx),
            );
        }
    }

    /// Runs moderation hooks in load order. The first rejection wins.
    pub fn before_accept(
        &mut self,
        caller: Uuid,
        access: ConnectionAccess,
        state: &mut ServerVars,
        router: &RouterHandle,
        log: &Logger,
        message: &mut NewMessage,
    ) -> HookOutcome {
        let now = now_ms();
        for plugin in &mut self.plugins {
            let outcome = with_context(
                plugin,
                caller,
                access,
                state,
                router,
                log,
                now,
                |plugin, ctx| plugin.on_message_before_accept(ctx, message),
            );
            match outcome {
                Some(HookOutcome::Reject { reason }) => {
                    if plugin.manifest().has(Capability::MessagesReject) {
                        return HookOutcome::Reject { reason };
                    }
                    log.warn(&format!(
                        "plugin '{}' tried to reject a message without messages.reject",
                        plugin.manifest().name
                    ));
                }
                Some(HookOutcome::Accept) | None => {}
            }
        }
        HookOutcome::Accept
    }

    pub fn after_accept(
        &mut self,
        caller: Uuid,
        access: ConnectionAccess,
        state: &mut ServerVars,
        router: &RouterHandle,
        log: &Logger,
        message: &ServerMessage,
    ) {
        let now = now_ms();
        for plugin in &mut self.plugins {
            with_context(
                plugin,
                caller,
                access,
                state,
                router,
                log,
                now,
                |plugin, ctx| plugin.on_message_after_accept(ctx, message),
            );
        }
    }

    pub fn chat_created(
        &mut self,
        caller: Uuid,
        access: ConnectionAccess,
        state: &mut ServerVars,
        router: &RouterHandle,
        log: &Logger,
        chat: &ServerChat,
    ) {
        let now = now_ms();
        for plugin in &mut self.plugins {
            with_context(
                plugin,
                caller,
                access,
                state,
                router,
                log,
                now,
                |plugin, ctx| plugin.on_chat_created(ctx, chat),
            );
        }
    }

    /// Routes one `Client::Plugin` payload to its owner.
    pub fn handle_packet(
        &mut self,
        caller: Uuid,
        access: ConnectionAccess,
        state: &mut ServerVars,
        router: &RouterHandle,
        log: &Logger,
        plugin_id: PluginId,
        payload: &[u8],
    ) -> PluginDispatch {
        let Some(index) = self
            .plugins
            .iter()
            .position(|plugin| plugin.manifest().id == plugin_id)
        else {
            return PluginDispatch::Unknown;
        };

        if !payload_fits(payload) {
            return PluginDispatch::Error {
                plugin_id,
                reason: format!(
                    "plugin payload exceeds {} bytes",
                    crate::protocol::plugin::MAX_PLUGIN_PAYLOAD
                ),
            };
        }

        let now = now_ms();
        let plugin = &mut self.plugins[index];
        match with_context(
            plugin,
            caller,
            access,
            state,
            router,
            log,
            now,
            |plugin, ctx| plugin.on_plugin_packet(ctx, payload),
        ) {
            Some(PluginReply::None) | None => PluginDispatch::Handled,
            Some(PluginReply::Reply(payload)) => PluginDispatch::Reply { plugin_id, payload },
            Some(PluginReply::Error(reason)) => PluginDispatch::Error { plugin_id, reason },
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// Builds the capability-scoped context and runs `call` under a panic guard.
fn with_context<T>(
    plugin: &mut Box<dyn Plugin>,
    caller: Uuid,
    access: ConnectionAccess,
    state: &mut ServerVars,
    router: &RouterHandle,
    log: &Logger,
    now: u64,
    call: impl FnOnce(&mut Box<dyn Plugin>, &mut Context<'_>) -> T,
) -> Option<T> {
    let capabilities = plugin.manifest().capabilities.clone();
    let name = plugin.manifest().name.clone();
    let mut ctx = Context::new(caller, access, state, router, log, &capabilities, now);

    match catch_unwind(AssertUnwindSafe(|| call(plugin, &mut ctx))) {
        Ok(value) => Some(value),
        Err(_) => {
            log.warn(&format!("plugin '{name}' panicked; hook skipped"));
            None
        }
    }
}
