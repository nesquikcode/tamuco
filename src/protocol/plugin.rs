//! Plugin extension protocol and the manifest shared by both sides.
//!
//! A plugin is identified by a 16-bit [`PluginId`] that is stable across the
//! pair. Everything else travels as an opaque payload inside the reserved
//! `Client::Plugin` / `Server::Plugin` packets, so the core protocol never has
//! to know individual plugin schemas.
//!
//! Three kinds exist (see `docs/PLUGINS.md`):
//! - client-only: never advertised, never sends plugin packets;
//! - server-only: advertised optionally, the client may ignore it;
//! - both: advertised with its `required` flag, the client answers with
//!   [`crate::protocol::packets::packets::Client::PluginHello`].

use serde::{Deserialize, Serialize};

/// Stable wire tag of one plugin. Assigned by the plugin manifest and checked
/// for collisions by the host.
pub type PluginId = u16;

/// Host API version understood by this build. A plugin whose manifest asks for
/// a different version is refused by the host.
pub const PLUGIN_API_VERSION: u16 = 1;

/// Largest plugin payload accepted in one packet. Keeps a misbehaving plugin
/// from allocating an unbounded message.
pub const MAX_PLUGIN_PAYLOAD: usize = 64 * 1024;

/// Largest number of adverts one server may send.
pub const MAX_PLUGIN_ADVERTS: usize = 64;

/// One permission granted at load time. The host enforces it by exposing only
/// the matching operations on its context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Capability {
    /// Read chats, members and messages.
    MessagesRead,
    /// Send messages through the core validation path.
    MessagesWrite,
    /// Reject an incoming message before it is stored.
    MessagesReject,
    /// Read user records.
    UsersRead,
    /// Send protocol packets to connections.
    NetSend,
    /// Read content-addressed file metadata.
    FilesRead,
    /// Store plugin-owned derived files.
    FilesWrite,
    /// Add sections to the client settings page.
    UiSettings,
    /// Add composer commands on the client.
    UiComposer,
    /// Decorate messages on the client.
    UiMessageBadge,
    /// Read the client/server plugin configuration section.
    ConfigRead,
}

impl Capability {
    /// Every capability this build understands, in stable manifest order.
    pub const ALL: [Capability; 11] = [
        Capability::MessagesRead,
        Capability::MessagesWrite,
        Capability::MessagesReject,
        Capability::UsersRead,
        Capability::NetSend,
        Capability::FilesRead,
        Capability::FilesWrite,
        Capability::UiSettings,
        Capability::UiComposer,
        Capability::UiMessageBadge,
        Capability::ConfigRead,
    ];

    /// Stable name used in manifests and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Capability::MessagesRead => "messages.read",
            Capability::MessagesWrite => "messages.write",
            Capability::MessagesReject => "messages.reject",
            Capability::UsersRead => "users.read",
            Capability::NetSend => "net.send",
            Capability::FilesRead => "files.read",
            Capability::FilesWrite => "files.write",
            Capability::UiSettings => "ui.settings",
            Capability::UiComposer => "ui.composer",
            Capability::UiMessageBadge => "ui.message_badge",
            Capability::ConfigRead => "config.read",
        }
    }

    /// Maps a manifest string back to the capability. Unknown names are
    /// refused by the loader instead of being ignored.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.as_str() == name)
    }
}

/// Trust declaration of one plugin instance.
#[derive(Debug, Clone)]
pub struct PluginManifest {
    pub id: PluginId,
    pub name: String,
    /// Host API version this plugin was built against.
    pub api: u16,
    /// `true` makes the plugin part of the handshake requirement for `both`
    /// plugins: a peer without it is refused instead of running without it.
    pub required: bool,
    pub capabilities: Vec<Capability>,
}

impl PluginManifest {
    /// A manifest for the host API this build implements, with no capabilities.
    pub fn new(id: PluginId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            api: PLUGIN_API_VERSION,
            required: false,
            capabilities: Vec::new(),
        }
    }

    pub fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    pub fn capability(mut self, capability: Capability) -> Self {
        self.capabilities.push(capability);
        self
    }

    pub fn has(&self, capability: Capability) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// One line of the server's plugin advertisement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginAdvert {
    pub id: PluginId,
    pub name: String,
    /// `true` for a `both` plugin that refuses to run without the client side.
    pub required: bool,
}

impl PluginAdvert {
    pub fn new(id: PluginId, name: impl Into<String>, required: bool) -> Self {
        Self {
            id,
            name: name.into(),
            required,
        }
    }
}

/// Returns whether `payload` fits the protocol limit.
pub fn payload_fits(payload: &[u8]) -> bool {
    payload.len() <= MAX_PLUGIN_PAYLOAD
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::packets::packets::{Client, Server};

    fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
        postcard::to_extend(value, Vec::new()).unwrap()
    }

    #[test]
    fn plugin_packets_roundtrip() {
        let client = Client::Plugin {
            plugin_id: 42,
            payload: b"hello".to_vec(),
        };
        match postcard::from_bytes::<Client>(&encode(&client)).unwrap() {
            Client::Plugin { plugin_id, payload } => {
                assert_eq!(plugin_id, 42);
                assert_eq!(payload, b"hello");
            }
            other => panic!("unexpected packet: {other:?}"),
        }

        let server = Server::Plugin {
            plugin_id: 7,
            payload: b"world".to_vec(),
        };
        match postcard::from_bytes::<Server>(&encode(&server)).unwrap() {
            Server::Plugin { plugin_id, payload } => {
                assert_eq!(plugin_id, 7);
                assert_eq!(payload, b"world");
            }
            other => panic!("unexpected packet: {other:?}"),
        }

        let hello = Client::PluginHello {
            api: PLUGIN_API_VERSION,
            plugins: vec![1, 2, 3],
        };
        match postcard::from_bytes::<Client>(&encode(&hello)).unwrap() {
            Client::PluginHello { api, plugins } => {
                assert_eq!(api, PLUGIN_API_VERSION);
                assert_eq!(plugins, vec![1, 2, 3]);
            }
            other => panic!("unexpected packet: {other:?}"),
        }
    }

    #[test]
    fn advert_roundtrip_and_payload_limit() {
        let advert = PluginAdvert::new(9, "demo", true);
        let bytes = encode(&advert);
        assert_eq!(
            postcard::from_bytes::<PluginAdvert>(&bytes).unwrap(),
            advert
        );

        assert!(payload_fits(&[0u8; MAX_PLUGIN_PAYLOAD]));
        assert!(!payload_fits(&vec![0u8; MAX_PLUGIN_PAYLOAD + 1]));
    }

    #[test]
    fn capability_names_are_stable_and_reversible() {
        for capability in Capability::ALL {
            assert_eq!(Capability::from_name(capability.as_str()), Some(capability));
        }
        assert_eq!(Capability::from_name("does.not.exist"), None);
    }
}
