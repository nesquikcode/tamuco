//! Client-side dynamic plugin loader.
//!
//! Wraps every native module into the [`Plugin`] trait and keeps the library
//! loaded for the lifetime of the wrapper. A directory that is missing, empty
//! or contains a broken library is reported and skipped; the host still starts.

use std::path::Path;

use uuid::Uuid;

use tamuco_plugin_sdk::{
    Command as SdkCommand, PluginUuid, ServerEvent as SdkServerEvent,
    SettingsRow as SdkSettingsRow, SettingsSection as SdkSettingsSection, op,
};

use crate::logging::logger::Logger;
use crate::protocol::plugin::{Capability, PluginManifest};

use super::{Command, Plugin, PluginHost, ServerEvent, SettingsRow, SettingsSection};

/// One native module adapted to [`Plugin`].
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

    /// Whether the manifest grants the capability needed to apply a command.
    fn allows(&self, command: &Command) -> bool {
        match command {
            Command::SendText { .. } => self.manifest.has(Capability::MessagesWrite),
            Command::SetComposerText { .. } => self.manifest.has(Capability::UiComposer),
            _ => true,
        }
    }

    /// Drops commands the plugin did not declare a capability for. The host is
    /// authoritative even if a plugin returns them anyway.
    fn filter_commands(&self, commands: Vec<Command>) -> Vec<Command> {
        commands
            .into_iter()
            .filter(|command| self.allows(command))
            .collect()
    }
}

impl Plugin for LoadedPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn on_startup(&mut self) -> Vec<Command> {
        let commands = self
            .native
            .call::<(), Vec<SdkCommand>>(op::STARTUP, &())
            .unwrap_or_default();
        self.filter_commands(commands.into_iter().map(convert_command).collect())
    }

    fn on_shutdown(&mut self) {
        let _ = self.native.call::<(), ()>(op::SHUTDOWN, &());
    }

    fn on_server_event(&mut self, event: &ServerEvent) -> Vec<Command> {
        let event = SdkServerEvent {
            server_index: event.server_index as u64,
            plugin_id: event.plugin_id,
            payload: event.payload.clone(),
        };
        let commands = self
            .native
            .call::<SdkServerEvent, Vec<SdkCommand>>(op::SERVER_EVENT, &event)
            .unwrap_or_default();
        self.filter_commands(commands.into_iter().map(convert_command).collect())
    }

    fn settings_sections(&self) -> Vec<SettingsSection> {
        if !self.manifest.has(Capability::UiSettings) {
            return Vec::new();
        }
        let sections = self
            .native
            .call::<(), Vec<SdkSettingsSection>>(op::SETTINGS, &())
            .unwrap_or_default();
        let mut sections: Vec<SettingsSection> =
            sections.into_iter().map(convert_section).collect();
        for section in &mut sections {
            section.rows.retain(|row| match row {
                SettingsRow::Button { command, .. } => self.allows(command),
                SettingsRow::Text(_) => true,
            });
        }
        sections
    }
}

/// Scans `directory`, loads every native plugin it understands and returns
/// wrappers ready for [`PluginHost::new`].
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

/// Like [`load_plugins`], but returns a validated host. A validation failure
/// (duplicate id, wrong API) is logged and yields an empty host so the client
/// still starts.
pub fn load_host(directory: &Path, log: &Logger) -> PluginHost {
    match PluginHost::new(load_plugins(directory, log)) {
        Ok(host) => host,
        Err(error) => {
            log.error(&format!("failed to build plugin host: {error}"));
            PluginHost::empty()
        }
    }
}

/// Loads the host described by the `plugins` section of the client config.
/// A disabled section returns an empty host without touching the filesystem.
pub fn load_from_config(config: &crate::client::config::PluginsConfig, log: &Logger) -> PluginHost {
    if !config.enabled {
        return PluginHost::empty();
    }
    load_host(&config.directory, log)
}

fn convert_uuid(uuid: PluginUuid) -> Uuid {
    Uuid::from_bytes(uuid.0)
}

fn convert_command(command: SdkCommand) -> Command {
    match command {
        SdkCommand::SendText { chat, text } => Command::SendText {
            chat: convert_uuid(chat),
            text,
        },
        SdkCommand::SetComposerText { chat, text } => Command::SetComposerText {
            chat: convert_uuid(chat),
            text,
        },
        SdkCommand::Notify { text } => Command::Notify { text },
        SdkCommand::OpenChat { chat } => Command::OpenChat {
            chat: convert_uuid(chat),
        },
        SdkCommand::RefreshChats => Command::RefreshChats,
    }
}

fn convert_row(row: SdkSettingsRow) -> SettingsRow {
    match row {
        SdkSettingsRow::Text(text) => SettingsRow::Text(text),
        SdkSettingsRow::Button { label, command } => SettingsRow::Button {
            label,
            command: convert_command(command),
        },
    }
}

fn convert_section(section: SdkSettingsSection) -> SettingsSection {
    SettingsSection {
        title: section.title,
        rows: section.rows.into_iter().map(convert_row).collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::ptr;

    use serde::Serialize;
    use tamuco_plugin_sdk::{
        ABI_VERSION, Handle, Manifest as SdkManifest, PluginVTable, SettingsRow as SdkSettingsRow,
        SettingsSection as SdkSettingsSection, op,
    };

    use super::*;

    #[derive(Default)]
    struct Shim {
        capabilities: Vec<String>,
    }

    impl Shim {
        fn with_capabilities(capabilities: &[&str]) -> Self {
            Self {
                capabilities: capabilities.iter().map(|name| name.to_string()).collect(),
            }
        }

        fn manifest(&self) -> SdkManifest {
            SdkManifest {
                id: 10,
                name: "native-shim".to_string(),
                api: ABI_VERSION,
                required: false,
                capabilities: self.capabilities.clone(),
            }
        }
    }

    fn write<T: Serialize + ?Sized>(value: &T, output: *mut u8, output_cap: usize) -> isize {
        let bytes = postcard::to_allocvec(value).unwrap();
        if bytes.len() > output_cap {
            return bytes.len() as isize;
        }
        if !bytes.is_empty() {
            if output.is_null() {
                return -3;
            }
            unsafe {
                ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len());
            }
        }
        bytes.len() as isize
    }

    unsafe extern "C" fn shim_create() -> Handle {
        Box::into_raw(Box::new(Shim::default())) as Handle
    }

    unsafe extern "C" fn shim_destroy(handle: Handle) {
        if !handle.is_null() {
            drop(unsafe { Box::from_raw(handle as *mut Shim) });
        }
    }

    unsafe extern "C" fn shim_call(
        handle: Handle,
        operation: u32,
        input: *const u8,
        input_len: usize,
        output: *mut u8,
        output_cap: usize,
    ) -> isize {
        if handle.is_null() {
            return -6;
        }
        let shim = unsafe { &mut *(handle as *mut Shim) };
        let input: &[u8] = if input_len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(input, input_len) }
        };
        match operation {
            op::MANIFEST => write(&shim.manifest(), output, output_cap),
            op::STARTUP => write::<Vec<SdkCommand>>(&Vec::new(), output, output_cap),
            op::SHUTDOWN => write(&(), output, output_cap),
            op::SERVER_EVENT => {
                let event = postcard::from_bytes::<SdkServerEvent>(input).unwrap();
                let commands = vec![
                    SdkCommand::Notify {
                        text: format!("shim {}", event.payload.len()),
                    },
                    SdkCommand::SendText {
                        chat: PluginUuid::NIL,
                        text: "send".to_string(),
                    },
                    SdkCommand::SetComposerText {
                        chat: PluginUuid::NIL,
                        text: "draft".to_string(),
                    },
                ];
                write(&commands, output, output_cap)
            }
            op::SETTINGS => {
                let sections = vec![SdkSettingsSection {
                    title: "shim".to_string(),
                    rows: vec![
                        SdkSettingsRow::Text("row".to_string()),
                        SdkSettingsRow::Button {
                            label: "send".to_string(),
                            command: SdkCommand::SendText {
                                chat: PluginUuid::NIL,
                                text: "send".to_string(),
                            },
                        },
                    ],
                }];
                write(&sections, output, output_cap)
            }
            _ => -1,
        }
    }

    static SHIM_TABLE: PluginVTable = PluginVTable {
        abi_version: ABI_VERSION,
        _reserved: 0,
        size: std::mem::size_of::<PluginVTable>() as u32,
        create: shim_create,
        destroy: shim_destroy,
        call: shim_call,
    };

    fn native_with(shim: Shim) -> crate::plugin_loader::NativePlugin {
        let handle = Box::into_raw(Box::new(shim)) as *mut c_void;
        crate::plugin_loader::NativePlugin::from_parts(SHIM_TABLE, handle, None)
    }

    fn event() -> ServerEvent {
        ServerEvent {
            server_index: 0,
            plugin_id: 10,
            payload: b"abc".to_vec(),
        }
    }

    #[test]
    fn native_shim_maps_commands_and_settings() {
        let plugin = LoadedPlugin::new(native_with(Shim::with_capabilities(&[
            "messages.write",
            "ui.composer",
            "ui.settings",
        ])))
        .unwrap();
        let mut host = PluginHost::new(vec![Box::new(plugin)]).unwrap();

        assert_eq!(host.ids(), vec![10]);
        let commands = host.on_server_event(&event());
        assert_eq!(
            commands,
            vec![
                Command::Notify {
                    text: "shim 3".to_string()
                },
                Command::SendText {
                    chat: Uuid::nil(),
                    text: "send".to_string()
                },
                Command::SetComposerText {
                    chat: Uuid::nil(),
                    text: "draft".to_string()
                },
            ]
        );

        let sections = host.settings_sections();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].title, "shim");
        assert_eq!(
            sections[0].rows,
            vec![
                SettingsRow::Text("row".to_string()),
                SettingsRow::Button {
                    label: "send".to_string(),
                    command: Command::SendText {
                        chat: Uuid::nil(),
                        text: "send".to_string()
                    }
                }
            ]
        );
    }

    #[test]
    fn missing_capabilities_block_send_and_composer_commands() {
        let plugin =
            LoadedPlugin::new(native_with(Shim::with_capabilities(&["ui.settings"]))).unwrap();
        let mut host = PluginHost::new(vec![Box::new(plugin)]).unwrap();

        let commands = host.on_server_event(&event());
        assert_eq!(
            commands,
            vec![Command::Notify {
                text: "shim 3".to_string()
            }]
        );

        let sections = host.settings_sections();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].rows, vec![SettingsRow::Text("row".to_string())]);
    }

    #[test]
    fn loader_rejects_unknown_capability() {
        let mut shim = Shim::with_capabilities(&["messages.read"]);
        shim.capabilities.push("does.not.exist".to_string());
        let error = match LoadedPlugin::new(native_with(shim)) {
            Ok(_) => panic!("unknown capability must be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("unknown plugin capability"), "{error}");
    }

    #[test]
    fn disabled_config_returns_an_empty_host() {
        let log = Logger::new("plugin-test", crate::logging::logger::LogLevel::CRIT);
        let config = crate::client::config::PluginsConfig::default();
        assert!(load_from_config(&config, &log).is_empty());
    }

    #[test]
    fn missing_directory_and_broken_library_do_not_abort() {
        let log = Logger::new("plugin-test", crate::logging::logger::LogLevel::CRIT);
        let missing = std::env::temp_dir().join("tamuco-plugin-loader-missing");
        assert!(load_plugins(&missing, &log).is_empty());

        let directory =
            std::env::temp_dir().join(format!("tamuco-plugin-loader-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let broken = directory.join(format!("broken.{}", std::env::consts::DLL_EXTENSION));
        std::fs::write(&broken, b"not a library").unwrap();
        assert!(load_plugins(&directory, &log).is_empty());
        let _ = std::fs::remove_dir_all(&directory);
    }
}
