//! Client plugin API.
//!
//! A client plugin reacts to server plugin packets and contributes declarative
//! UI slots. It never touches gpui entities directly: outgoing actions are
//! [`Command`] values and UI is described with [`SettingsSection`] rows, so the
//! same API can later be hosted out of process.
//!
//! Client-only plugins use `on_server_event` never (the server does not know
//! them); `both` plugins receive the payload of their `Server::Plugin` packets
//! here. The loader is not part of this module: anything that produces
//! `Vec<Box<dyn Plugin>>` can call [`PluginHost::new`].

use uuid::Uuid;

use crate::protocol::plugin::{MAX_PLUGIN_ADVERTS, PLUGIN_API_VERSION, PluginId, PluginManifest};

#[cfg(feature = "plugin-loader")]
mod loader;
#[cfg(feature = "plugin-loader")]
pub use loader::{load_from_config, load_host, load_plugins};

/// One `Server::Plugin` payload as delivered by the network worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEvent {
    /// Index of the server in the client config.
    pub server_index: usize,
    pub plugin_id: PluginId,
    pub payload: Vec<u8>,
}

/// An action a plugin asks the client to perform. Commands are queued and
/// applied by the UI thread, never executed on a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Send text to a chat through the normal composer path.
    SendText { chat: Uuid, text: String },
    /// Replace the draft of a chat with `text`.
    SetComposerText { chat: Uuid, text: String },
    /// Show a one-line notice to the user.
    Notify { text: String },
    /// Switch to a chat in the active server.
    OpenChat { chat: Uuid },
    /// Re-read the chat list from the local network state.
    RefreshChats,
}

/// One row of a plugin settings section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsRow {
    /// Plain explanatory text.
    Text(String),
    /// A button that emits its command when clicked.
    Button { label: String, command: Command },
}

/// Declarative settings block contributed by a plugin. Only rendered when the
/// plugin holds `ui.settings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsSection {
    pub title: String,
    pub rows: Vec<SettingsRow>,
}

/// One dynamically loaded client module.
pub trait Plugin: Send {
    fn manifest(&self) -> &PluginManifest;

    /// Called once when the host is installed.
    fn on_startup(&mut self) -> Vec<Command> {
        Vec::new()
    }

    /// Called once when the host is dropped.
    fn on_shutdown(&mut self) {}

    /// A plugin packet from the server. Returns commands for the UI thread.
    fn on_server_event(&mut self, _event: &ServerEvent) -> Vec<Command> {
        Vec::new()
    }

    /// Settings blocks shown on the appearance page. Requires `ui.settings`
    /// to be honoured by the UI.
    fn settings_sections(&self) -> Vec<SettingsSection> {
        Vec::new()
    }
}

/// Owns every loaded client plugin.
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

        let mut ids = Vec::new();
        for plugin in &plugins {
            let manifest = plugin.manifest();
            if manifest.api != PLUGIN_API_VERSION {
                return Err(format!(
                    "plugin '{}' targets host api {}, this build implements {PLUGIN_API_VERSION}",
                    manifest.name, manifest.api
                ));
            }
            if ids.contains(&manifest.id) {
                return Err(format!(
                    "duplicate plugin id {} ('{}')",
                    manifest.id, manifest.name
                ));
            }
            ids.push(manifest.id);
        }

        Ok(Self { plugins })
    }

    /// A host with no plugins.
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

    /// Ids this client loaded, reported in `Client::PluginHello`.
    pub fn ids(&self) -> Vec<PluginId> {
        self.plugins
            .iter()
            .map(|plugin| plugin.manifest().id)
            .collect()
    }

    /// Manifests of the loaded plugins, in load order. The settings page lists
    /// them by name/id/API version without exposing the trait objects.
    pub fn manifests(&self) -> impl Iterator<Item = &PluginManifest> {
        self.plugins.iter().map(|plugin| plugin.manifest())
    }

    /// Whether the client loaded the plugin with this id.
    pub fn has(&self, id: PluginId) -> bool {
        self.plugins.iter().any(|plugin| plugin.manifest().id == id)
    }

    pub fn startup(&mut self) -> Vec<Command> {
        let mut commands = Vec::new();
        for plugin in &mut self.plugins {
            commands.extend(plugin.on_startup());
        }
        commands
    }

    pub fn shutdown(&mut self) {
        for plugin in &mut self.plugins {
            plugin.on_shutdown();
        }
    }

    /// Delivers one server plugin packet and collects UI commands.
    pub fn on_server_event(&mut self, event: &ServerEvent) -> Vec<Command> {
        let Some(plugin) = self
            .plugins
            .iter_mut()
            .find(|plugin| plugin.manifest().id == event.plugin_id)
        else {
            return Vec::new();
        };
        plugin.on_server_event(event)
    }

    /// All settings blocks contributed by plugins holding `ui.settings`.
    pub fn settings_sections(&self) -> Vec<SettingsSection> {
        let mut sections = Vec::new();
        for plugin in &self.plugins {
            if plugin
                .manifest()
                .has(crate::protocol::plugin::Capability::UiSettings)
            {
                sections.extend(plugin.settings_sections());
            }
        }
        sections
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::protocol::plugin::Capability;

    struct Fake {
        manifest: PluginManifest,
        seen: Arc<Mutex<Vec<PluginId>>>,
    }

    impl Fake {
        fn new(id: PluginId, seen: Arc<Mutex<Vec<PluginId>>>) -> Self {
            Self {
                manifest: PluginManifest::new(id, format!("fake-{id}")),
                seen,
            }
        }
    }

    impl Plugin for Fake {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }

        fn on_server_event(&mut self, event: &ServerEvent) -> Vec<Command> {
            self.seen.lock().unwrap().push(event.plugin_id);
            vec![Command::Notify {
                text: format!("got {}", event.payload.len()),
            }]
        }

        fn settings_sections(&self) -> Vec<SettingsSection> {
            vec![SettingsSection {
                title: self.manifest.name.clone(),
                rows: vec![SettingsRow::Text("hello".to_string())],
            }]
        }
    }

    fn event(plugin_id: PluginId) -> ServerEvent {
        ServerEvent {
            server_index: 0,
            plugin_id,
            payload: b"abc".to_vec(),
        }
    }

    #[test]
    fn rejects_duplicate_ids_and_wrong_api() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        assert!(
            PluginHost::new(vec![
                Box::new(Fake::new(1, Arc::clone(&seen))),
                Box::new(Fake::new(1, Arc::clone(&seen))),
            ])
            .is_err()
        );

        struct WrongApi(PluginManifest);
        impl Plugin for WrongApi {
            fn manifest(&self) -> &PluginManifest {
                &self.0
            }
        }
        let mut manifest = PluginManifest::new(2, "wrong-api");
        manifest.api = 99;
        assert!(PluginHost::new(vec![Box::new(WrongApi(manifest))]).is_err());
    }

    #[test]
    fn routes_events_by_plugin_id() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut host = PluginHost::new(vec![Box::new(Fake::new(1, Arc::clone(&seen)))]).unwrap();

        assert_eq!(host.ids(), vec![1]);
        assert!(host.has(1));
        assert!(!host.has(2));

        let commands = host.on_server_event(&event(1));
        assert_eq!(
            commands,
            vec![Command::Notify {
                text: "got 3".into()
            }]
        );
        assert_eq!(*seen.lock().unwrap(), vec![1]);

        assert!(host.on_server_event(&event(2)).is_empty());
        assert_eq!(*seen.lock().unwrap(), vec![1]);
    }

    #[test]
    fn settings_require_the_ui_capability() {
        struct Plain {
            manifest: PluginManifest,
        }
        impl Plugin for Plain {
            fn manifest(&self) -> &PluginManifest {
                &self.manifest
            }
            fn settings_sections(&self) -> Vec<SettingsSection> {
                vec![SettingsSection {
                    title: "plain".to_string(),
                    rows: Vec::new(),
                }]
            }
        }

        let host = PluginHost::new(vec![Box::new(Plain {
            manifest: PluginManifest::new(3, "plain"),
        })])
        .unwrap();
        assert!(host.settings_sections().is_empty());

        let host = PluginHost::new(vec![Box::new(Plain {
            manifest: PluginManifest::new(3, "plain").capability(Capability::UiSettings),
        })])
        .unwrap();
        assert_eq!(host.settings_sections().len(), 1);
    }
}
