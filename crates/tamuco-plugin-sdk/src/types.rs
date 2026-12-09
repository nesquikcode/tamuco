//! Serializable data crossing the plugin ABI.
//!
//! Every type in this module is encoded with postcard by the SDK shim. The
//! layout is part of the stable contract: append enum variants and add fields
//! with serde defaults, never reorder or remove them. UUIDs travel as raw
//! 16-byte arrays so the SDK does not depend on the host's UUID crate.

use serde::{Deserialize, Serialize};

/// One plugin identifier. Stable across the client/server pair.
pub type PluginId = u16;

/// Stable wire identity of one chat or user. Mirrors `uuid::Uuid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PluginUuid(pub [u8; 16]);

impl PluginUuid {
    pub const NIL: Self = Self([0; 16]);

    pub fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl From<[u8; 16]> for PluginUuid {
    fn from(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

/// Trust declaration returned by the plugin at load time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub id: PluginId,
    pub name: String,
    /// Host API version the plugin was built against.
    pub api: u16,
    /// `true` makes the plugin part of the client/server handshake.
    pub required: bool,
    /// Capability names such as `messages.write`. Unknown names are refused by
    /// the host instead of being ignored.
    pub capabilities: Vec<String>,
}

impl Manifest {
    /// Checks the host API version and every capability name against the
    /// caller's known strings. The host remains authoritative: this helper only
    /// keeps the failure mode identical on both sides.
    pub fn validate(
        &self,
        host_api: u16,
        known_capabilities: &[&str],
    ) -> Result<(), ManifestError> {
        if self.api != host_api {
            return Err(ManifestError::ApiMismatch {
                plugin: self.api,
                host: host_api,
            });
        }
        if let Some(unknown) = self
            .capabilities
            .iter()
            .find(|name| !known_capabilities.contains(&name.as_str()))
        {
            return Err(ManifestError::UnknownCapability(unknown.clone()));
        }
        Ok(())
    }
}

/// Why a manifest was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    ApiMismatch { plugin: u16, host: u16 },
    UnknownCapability(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::ApiMismatch { plugin, host } => {
                write!(
                    formatter,
                    "plugin targets host api {plugin}, this host implements {host}"
                )
            }
            ManifestError::UnknownCapability(name) => {
                write!(formatter, "unknown plugin capability '{name}'")
            }
        }
    }
}

impl std::error::Error for ManifestError {}

/// An action a client plugin asks the UI thread to perform. Mirrors
/// `client::plugins::Command`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Command {
    SendText { chat: PluginUuid, text: String },
    SetComposerText { chat: PluginUuid, text: String },
    Notify { text: String },
    OpenChat { chat: PluginUuid },
    RefreshChats,
}

/// One row of a settings section. Mirrors `client::plugins::SettingsRow`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SettingsRow {
    Text(String),
    Button { label: String, command: Command },
}

/// Declarative settings block. Mirrors `client::plugins::SettingsSection`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsSection {
    pub title: String,
    pub rows: Vec<SettingsRow>,
}

/// One `Server::Plugin` payload delivered to a client plugin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerEvent {
    pub server_index: u64,
    pub plugin_id: PluginId,
    pub payload: Vec<u8>,
}

/// Message draft offered to the `on_message_before_accept` hook. Attachments
/// are summarised by count: the stable ABI does not expose the core attachment
/// model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftMessage {
    pub chat: PluginUuid,
    pub author: PluginUuid,
    pub text: String,
    pub attachment_count: u32,
}

/// Result of the before-accept hook. An empty `reject_reason` accepts; a
/// `text` rewrite is applied only when the plugin holds `messages.write`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftDecision {
    pub reject_reason: Option<String>,
    pub text: Option<String>,
}

impl DraftDecision {
    pub fn accept() -> Self {
        Self {
            reject_reason: None,
            text: None,
        }
    }

    pub fn reject(reason: impl Into<String>) -> Self {
        Self {
            reject_reason: Some(reason.into()),
            text: None,
        }
    }
}

/// A message after the core stored and ordered it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredMessage {
    pub chat: PluginUuid,
    pub author: PluginUuid,
    pub sent_at: u64,
    pub text: String,
}

/// A chat after the core created it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatInfo {
    pub id: PluginUuid,
    pub title: String,
}

/// Answer to a plugin-addressed packet on the server side.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginReply {
    None,
    Reply(Vec<u8>),
    Error(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_commands_and_settings_roundtrip() {
        let manifest = Manifest {
            id: 7,
            name: "demo".to_string(),
            api: 1,
            required: true,
            capabilities: vec!["messages.write".to_string(), "ui.settings".to_string()],
        };
        let encoded = postcard::to_allocvec(&manifest).unwrap();
        assert_eq!(
            postcard::from_bytes::<Manifest>(&encoded).unwrap(),
            manifest
        );

        let commands = vec![
            Command::SendText {
                chat: PluginUuid::new([1; 16]),
                text: "hello".to_string(),
            },
            Command::Notify {
                text: "note".to_string(),
            },
            Command::RefreshChats,
        ];
        let encoded = postcard::to_allocvec(&commands).unwrap();
        assert_eq!(
            postcard::from_bytes::<Vec<Command>>(&encoded).unwrap(),
            commands
        );

        let section = SettingsSection {
            title: "Demo".to_string(),
            rows: vec![
                SettingsRow::Text("line".to_string()),
                SettingsRow::Button {
                    label: "Echo".to_string(),
                    command: Command::OpenChat {
                        chat: PluginUuid::new([2; 16]),
                    },
                },
            ],
        };
        let encoded = postcard::to_allocvec(&section).unwrap();
        assert_eq!(
            postcard::from_bytes::<SettingsSection>(&encoded).unwrap(),
            section
        );
    }

    #[test]
    fn manifest_validation_rejects_api_and_capability_mismatches() {
        let mut manifest = Manifest {
            id: 1,
            name: "demo".to_string(),
            api: 1,
            required: false,
            capabilities: vec!["messages.read".to_string()],
        };
        assert!(manifest.validate(1, &["messages.read"]).is_ok());

        manifest.api = 2;
        assert!(matches!(
            manifest.validate(1, &["messages.read"]),
            Err(ManifestError::ApiMismatch { plugin: 2, host: 1 })
        ));

        manifest.api = 1;
        manifest.capabilities.push("unknown.cap".to_string());
        assert!(matches!(
            manifest.validate(1, &["messages.read"]),
            Err(ManifestError::UnknownCapability(name)) if name == "unknown.cap"
        ));
    }
}
